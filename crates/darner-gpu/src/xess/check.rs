//! `darner upscaler-check --xess`: XeSS-SR on an original, deterministic
//! fixture, without the title, as `--validate` checks DLSS
//! (`docs/upscaler-validation.md`). Every input is written; for each quality
//! setting XeSS offers at the output size, the upscaling runs `iterations`
//! times on the host device, then the whole output is read back: every RGB
//! value finite and in range, the means of the outer quarters matching the
//! two input colours. `DARNER_CHECK_SKIP_EVALUATE=1` skips the execution
//! (the untouched NaN output must then fail).

use super::*;
use crate::streamline::probe::inspect;
use crate::streamline::probe::io::{readback, upload};
use std::time::Instant;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const COPY_DEST: u32 = 0x400;

fn err(e: windows::core::Error) -> String {
    e.to_string()
}

/// The check, its report lines; an error for any failure.
pub fn check(output: [u32; 2], iterations: u32) -> Result<Vec<String>, String> {
    if output.iter().any(|&n| n == 0 || n > 7680) || !(4..=48).contains(&iterations) {
        return Err("the XeSS check needs nonzero sizes up to 7680 and 4..48 iterations".into());
    }
    let mut asked = Asked::from_env();
    asked.xess = true;
    if !init(&asked) {
        return Err(format!("libxess.dll did not load from {:?} (see the log; DARNER_XESS_DIR names its folder)", asked.dirs));
    }
    let lib = LIB.get().ok_or("XeSS is not loaded")?;
    let host = crate::host::host().ok_or("no host device")?;
    let d = &host.device;
    let model = crate::streamline::device_shader_model(d);
    if model.is_some_and(|m| m < (6, 4)) {
        return Err(format!("the card runs shader model {model:?}; XeSS needs 6.4"));
    }
    let began = Instant::now();
    let mut context = Context::new(d, 1)?;
    let made_ms = began.elapsed().as_secs_f64() * 1000.0;
    let v = lib.version;
    let mut lines = vec![format!(
        "XeSS {}.{}.{} on the host device (shader model {model:?}); context made in {made_ms:.1} ms",
        v.major, v.minor, v.patch
    )];
    let skip = std::env::var("DARNER_CHECK_SKIP_EVALUATE").is_ok_and(|v| v == "1");
    let mut passed = 0;
    for (quality, sizes) in context.sizes(output) {
        let name = abi::quality_name(quality);
        let Some([render, ..]) = sizes else {
            lines.push(format!("{name}: not offered for {output:?}"));
            continue;
        };
        lines.push(run(host, &mut context, quality, render, output, iterations, skip).map_err(|why| format!("{name}, render {render:?}: {why}"))?);
        passed += 1;
    }
    if passed == 0 {
        return Err(format!("XeSS offered no quality setting for {output:?}"));
    }
    // Every submission above was waited for: the context can go.
    drop(context);
    lines.push(format!("XeSS check PASS: {passed} quality settings at {output:?}"));
    Ok(lines)
}

fn run(
    host: &crate::host::Host,
    context: &mut Context,
    quality: u32,
    render: [u32; 2],
    output: [u32; 2],
    iterations: u32,
    skip: bool,
) -> Result<String, String> {
    let d = &host.device;
    let make = |size, format, flags| crate::streamline::texture(d, size, format, flags, COPY_DEST).map_err(err);
    let colour = make(render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE)?;
    let depth = make(render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE)?;
    let motion = make(render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)?;
    let exposure = make([1, 1], DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE)?;
    let out = make(output, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
    let list = host.new_list().map_err(err)?;
    // The same fixture as DLSS's: two constant halves, depth 0.5, no motion,
    // exposure 1, the output NaN until written.
    let uploads = vec![
        upload(d, &list.list, &colour, 8, INPUT_STATE, |x, _, pixel| {
            let values: [u16; 4] = if x < render[0] / 2 { [0x3000, 0x3400, 0x3800, 0x3c00] } else { [0x3a00, 0x3800, 0x3400, 0x3c00] };
            for (dst, value) in pixel.chunks_exact_mut(2).zip(values) {
                dst.copy_from_slice(&value.to_le_bytes());
            }
        })?,
        upload(d, &list.list, &depth, 4, INPUT_STATE, |_, _, p| p.copy_from_slice(&0.5f32.to_le_bytes()))?,
        upload(d, &list.list, &motion, 4, INPUT_STATE, |_, _, p| p.fill(0))?,
        upload(d, &list.list, &exposure, 4, INPUT_STATE, |_, _, p| p.copy_from_slice(&1.0f32.to_le_bytes()))?,
        upload(d, &list.list, &out, 8, OUTPUT_STATE, |_, _, p| {
            for c in p.chunks_exact_mut(2) {
                c.copy_from_slice(&0x7e00u16.to_le_bytes());
            }
        })?,
    ];
    list.close();
    host.execute_sync_internal(&list);
    drop(uploads);
    let flags = init_flags(plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED, true, false);
    let began = Instant::now();
    context.init(Config { output, quality, flags })?;
    let init_ms = began.elapsed().as_secs_f64() * 1000.0;
    context.set_scales([1.0, 1.0], 1.0)?;
    let params = abi::ExecuteParams {
        color: colour.as_raw(),
        velocity: motion.as_raw(),
        depth: depth.as_raw(),
        exposure_scale: exposure.as_raw(),
        output: out.as_raw(),
        reset_history: 1,
        input_width: render[0],
        input_height: render[1],
        ..Default::default()
    };
    let mut times = Vec::new();
    for _ in 0..iterations {
        let list = host.new_list().map_err(err)?;
        let start = Instant::now();
        if !skip {
            let code = context.execute(&list.list, &params);
            if !abi::ok(code) {
                list.close();
                host.execute_sync_internal(&list);
                return Err(format!("xessD3D12Execute: {} ({code})", abi::result_name(code)));
            }
        }
        list.close();
        host.execute_sync_internal(&list);
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        // SAFETY: a live device after a waited submission.
        unsafe { d.GetDeviceRemovedReason() }.map_err(err)?;
    }
    let pixels = readback(d, host, &out)?;
    let stats = inspect(&pixels, output)?;
    // The first runs build XeSS's pipelines: the median of the rest.
    let mut steady = times[3..].to_vec();
    steady.sort_by(f64::total_cmp);
    Ok(format!(
        "{}: render {render:?} -> {output:?}, init {init_ms:.1} ms, first {:.3} ms, synchronized host p50 {:.3} ms (CPU recording + submit + GPU wait); readback PASS: {stats}; blake3={}",
        abi::quality_name(quality),
        times[0],
        steady[steady.len() / 2],
        blake3::hash(&pixels)
    ))
}
