//! Always-on 16x9 GPU Temporal Stability Probe + zero-stutter 160x90 thumbnail capture.
//!
//! Hooks directly into `screen.rs::State::show` on the real pre-HUD, post-tonemap / post-DLSS-RR
//! picture so it runs **100% identically in vanilla Stock and every RTXPT v2 mode** on every single
//! presented frame (~0.04 ms GPU, 0 GPU stalls via async fence-polled 8-slot readback ring).
//!
//! Outputs:
//! - Live `[STABILITY]` / `WARN [STABILITY ALERT - FLICKER]` summary every 60 frames in every run
//!   (including interactive `play-v2-scene.ps1`).
//! - Per-frame JSONL (`DARNER_STABILITY_LOG=<path>`) containing exact 16x9 RGB tiles (for exact
//!   frame-by-frame diff against Stock), 2nd-derivative flicker (`flicker`, `tile_p95`, `worst_tile`),
//!   3-frame sign-flip strobe (`strobe_pct`), 32-frame detrended pumping (`pump_p95`), dropouts,
//!   and synchronized pipeline attribution (`mode`, `pre_exp`, `title_exp`, `tlas_instances`, `dlss_reset`).
//! - Optional zero-stutter raw 160x90 RGB frames (`DARNER_STABILITY_THUMBS=<path>`, 43.2 KiB/frame)
//!   packed into 10x10 (100-frame) 1600x900 PNG contact sheets by `scripts/gate.ps1`.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const TILES_DXIL: &[u8] = include_bytes!("../../../shaders/stability_probe_tiles.dxil");
const THUMB_DXIL: &[u8] = include_bytes!("../../../shaders/stability_probe_thumb.dxil");

const RING_SLOTS: usize = 8;
pub(crate) const GRID_W: usize = 16;
pub(crate) const GRID_H: usize = 9;
pub(crate) const TILE_COUNT: usize = GRID_W * GRID_H; // 144
const TILES_SLOT_BYTES: usize = TILE_COUNT * 16; // 2,304 B (multiple of 256)
pub(crate) const THUMB_W: usize = 160;
pub(crate) const THUMB_H: usize = 90;
const THUMB_SLOT_BYTES: usize = THUMB_W * THUMB_H * 4; // 57,600 B (multiple of 256)
const PUMP_WINDOW: usize = 32;
const ALERT_WINDOW: usize = 60;

const _: () = assert!(TILES_SLOT_BYTES.is_multiple_of(256));
const _: () = assert!(THUMB_SLOT_BYTES.is_multiple_of(256));

// --- Synchronized per-frame pipeline telemetry (updated by `execute.rs`, consumed at `present`) ---

static TEL_PRE_EXP_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static TEL_TITLE_EXP_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static TEL_TLAS_INSTANCES: AtomicU32 = AtomicU32::new(0);
static TEL_DLSS_RESET_LATCH: AtomicBool = AtomicBool::new(false);
static TEL_3D_GRACE: AtomicU32 = AtomicU32::new(0);

/// Called from `dlss.rs` on every 3D gameplay upscale frame (both Stock and RTXPT v2!) so the
/// stability probe knows exact frame 1 of live 3D rendering and never wastes thumbnails on the
/// 2D loading screen. Uses a 3-frame grace counter so a 1-frame async present race never drops
/// a live gameplay thumbnail while multi-second loading screens cleanly drop to 0.
pub(crate) fn note_3d_active() {
    TEL_3D_GRACE.store(3, Ordering::Release);
}

pub(crate) fn note_pipeline_frame(pre_exp: f32, title_exp: f32, tlas_instances: u32, dlss_reset: bool) {
    TEL_PRE_EXP_BITS.store(pre_exp.to_bits(), Ordering::Relaxed);
    TEL_TITLE_EXP_BITS.store(title_exp.to_bits(), Ordering::Relaxed);
    TEL_TLAS_INSTANCES.store(tlas_instances, Ordering::Relaxed);
    if dlss_reset {
        TEL_DLSS_RESET_LATCH.store(true, Ordering::Release);
    }
}

#[derive(Clone, Copy, Default)]
struct FrameTelemetry {
    mode: &'static str,
    pre_exp: f32,
    title_exp: f32,
    tlas_instances: u32,
    omm_baked: u64,
    dlss_reset: bool,
    active_3d: bool,
}

fn capture_telemetry() -> FrameTelemetry {
    let mode = super::active_profile_name();
    let v2_on = super::is_enabled();
    FrameTelemetry {
        mode,
        pre_exp: if v2_on { f32::from_bits(TEL_PRE_EXP_BITS.load(Ordering::Relaxed)) } else { 1.0 },
        title_exp: if v2_on { f32::from_bits(TEL_TITLE_EXP_BITS.load(Ordering::Relaxed)) } else { 1.0 },
        tlas_instances: if v2_on { TEL_TLAS_INSTANCES.load(Ordering::Relaxed) } else { 0 },
        omm_baked: if v2_on { super::omm_baker::baked_count() } else { 0 },
        dlss_reset: TEL_DLSS_RESET_LATCH.swap(false, Ordering::AcqRel),
        active_3d: TEL_3D_GRACE
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| Some(v.saturating_sub(1)))
            .unwrap_or(0)
            > 0,
    }
}

#[derive(Clone, Copy)]
struct SlotMeta {
    pending: bool,
    fence_val: u64,
    frame_no: u64,
    has_thumb: bool,
    tel: FrameTelemetry,
}

impl Default for SlotMeta {
    fn default() -> Self {
        Self {
            pending: false,
            fence_val: 0,
            frame_no: 0,
            has_thumb: false,
            tel: FrameTelemetry::default(),
        }
    }
}

/// Per-frame stability metrics computed purely from the real 16x9 pre-HUD present tiles.
#[derive(Clone, Copy, Debug, Default)]
pub struct StabilityMetrics {
    pub luma: f32,
    pub d_luma: f32,
    pub hf2_frame: f32,
    pub flicker: f32,
    pub tile_p95: f32,
    pub worst_tile: f32,
    pub worst_gx: u8,
    pub worst_gy: u8,
    pub strobe_pct: f32,
    pub pump_p95: f32,
    pub dropout: bool,
}

struct Analyzer {
    prev1: Option<[[f32; 4]; TILE_COUNT]>,
    prev2: Option<[[f32; 4]; TILE_COUNT]>,
    history_luma: VecDeque<[f32; TILE_COUNT]>,
    // Rolling 60-frame live-alert accumulator
    win_frames: usize,
    win_mode: &'static str,
    win_luma_sum: f64,
    win_flicker_sum: f64,
    win_p95_sum: f64,
    win_strobe_sum: f64,
    win_pump_sum: f64,
    win_worst_tile: f32,
    win_worst_pos: (u8, u8),
    win_dropouts: u32,
    win_dlss_resets: u32,
    win_pre_exp_min: f32,
    win_pre_exp_max: f32,
    jsonl: Option<BufWriter<File>>,
    thumbs: Option<BufWriter<File>>,
    thumb_written: u64,
    thumb_limit: u64,
}

impl Analyzer {
    fn new() -> Self {
        let jsonl = std::env::var("DARNER_STABILITY_LOG")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .and_then(|p| {
                if let Some(parent) = std::path::Path::new(&p).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                File::create(&p).ok().map(BufWriter::new)
            });
        let thumbs = std::env::var("DARNER_STABILITY_THUMBS")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .and_then(|p| {
                if let Some(parent) = std::path::Path::new(&p).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                File::create(&p).ok().map(BufWriter::new)
            });
        let thumb_limit = std::env::var("DARNER_STABILITY_THUMB_MAX")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(600);
        Self {
            prev1: None,
            prev2: None,
            history_luma: VecDeque::with_capacity(PUMP_WINDOW + 1),
            win_frames: 0,
            win_mode: "stock",
            win_luma_sum: 0.0,
            win_flicker_sum: 0.0,
            win_p95_sum: 0.0,
            win_strobe_sum: 0.0,
            win_pump_sum: 0.0,
            win_worst_tile: 0.0,
            win_worst_pos: (0, 0),
            win_dropouts: 0,
            win_dlss_resets: 0,
            win_pre_exp_min: f32::MAX,
            win_pre_exp_max: 0.0,
            jsonl,
            thumbs,
            thumb_written: 0,
            thumb_limit,
        }
    }

    fn wants_thumb(&self) -> bool {
        self.thumbs.is_some()
            && self.thumb_written < self.thumb_limit
            && TEL_3D_GRACE.load(Ordering::Acquire) > 0
    }

    fn push_frame(&mut self, frame_no: u64, tiles: &[[f32; 4]; TILE_COUNT], tel: FrameTelemetry, thumb_rgba: Option<&[u32]>) {
        // Compute current metrics
        let m = compute_metrics(tiles, self.prev1.as_ref(), self.prev2.as_ref(), &self.history_luma);

        // Update history
        self.prev2 = self.prev1;
        self.prev1 = Some(*tiles);
        let mut lumas = [0.0f32; TILE_COUNT];
        for (i, t) in tiles.iter().enumerate() {
            lumas[i] = t[3];
        }
        if self.history_luma.len() >= PUMP_WINDOW {
            self.history_luma.pop_front();
        }
        self.history_luma.push_back(lumas);

        // Optional raw RGB thumbnail append (43.2 KiB/frame, 0 GPU stall)
        let mut thumb_idx: Option<u64> = None;
        if let (Some(w), Some(rgba)) = (self.thumbs.as_mut(), thumb_rgba)
            && self.thumb_written < self.thumb_limit
            && rgba.len() == THUMB_W * THUMB_H
        {
            let mut rgb = Vec::with_capacity(THUMB_W * THUMB_H * 3);
            for &p in rgba {
                rgb.push((p & 0xFF) as u8);
                rgb.push(((p >> 8) & 0xFF) as u8);
                rgb.push(((p >> 16) & 0xFF) as u8);
            }
            if w.write_all(&rgb).is_ok() {
                thumb_idx = Some(self.thumb_written);
                self.thumb_written += 1;
            }
        }

        // Per-frame JSONL record (exact 144x3 RGB tiles for frame-by-frame Stock diff!)
        if let Some(w) = self.jsonl.as_mut() {
            let _ = write!(
                w,
                "{{\"frame\":{},\"mode\":\"{}\",\"active3d\":{},\"luma\":{:.2},\"d_luma\":{:.2},\"hf2_frame\":{:.2},\"flicker\":{:.2},\"tile_p95\":{:.2},\"worst_tile\":{:.2},\"worst_xy\":[{},{}],\"strobe_pct\":{:.1},\"pump_p95\":{:.2},\"dropout\":{},\"pre_exp\":{:.4},\"title_exp\":{:.4},\"tlas\":{},\"omm\":{},\"dlss_reset\":{},\"thumb\":{},\"tiles\":[",
                frame_no,
                tel.mode,
                if tel.active_3d { 1 } else { 0 },
                m.luma,
                m.d_luma,
                m.hf2_frame,
                m.flicker,
                m.tile_p95,
                m.worst_tile,
                m.worst_gx,
                m.worst_gy,
                m.strobe_pct,
                m.pump_p95,
                if m.dropout { 1 } else { 0 },
                tel.pre_exp,
                tel.title_exp,
                tel.tlas_instances,
                tel.omm_baked,
                if tel.dlss_reset { 1 } else { 0 },
                thumb_idx.map_or(-1i64, |v| v as i64),
            );
            for (i, t) in tiles.iter().enumerate() {
                let r = t[0].clamp(0.0, 255.0).round() as u8;
                let g = t[1].clamp(0.0, 255.0).round() as u8;
                let b = t[2].clamp(0.0, 255.0).round() as u8;
                if i > 0 {
                    let _ = w.write_all(b",");
                }
                let _ = write!(w, "{r},{g},{b}");
            }
            let _ = w.write_all(b"]}\n");
            if frame_no.is_multiple_of(30) {
                let _ = w.flush();
            }
        }

        // Rolling 60-frame live alert window (always active, even in `play-v2-scene.ps1`!)
        if self.win_frames > 0 && self.win_mode != tel.mode {
            self.flush_alert_window(frame_no);
        }
        self.win_mode = tel.mode;
        self.win_frames += 1;
        self.win_luma_sum += f64::from(m.luma);
        self.win_flicker_sum += f64::from(m.flicker);
        self.win_p95_sum += f64::from(m.tile_p95);
        self.win_strobe_sum += f64::from(m.strobe_pct);
        self.win_pump_sum += f64::from(m.pump_p95);
        if m.worst_tile > self.win_worst_tile {
            self.win_worst_tile = m.worst_tile;
            self.win_worst_pos = (m.worst_gx, m.worst_gy);
        }
        if m.dropout {
            self.win_dropouts += 1;
        }
        if tel.dlss_reset {
            self.win_dlss_resets += 1;
        }
        if tel.pre_exp > 0.0 && tel.pre_exp.is_finite() {
            self.win_pre_exp_min = self.win_pre_exp_min.min(tel.pre_exp);
            self.win_pre_exp_max = self.win_pre_exp_max.max(tel.pre_exp);
        }
        if self.win_frames >= ALERT_WINDOW {
            self.flush_alert_window(frame_no);
        }
    }

    fn flush_alert_window(&mut self, frame_no: u64) {
        if self.win_frames == 0 {
            return;
        }
        let n = self.win_frames as f64;
        let avg_luma = self.win_luma_sum / n;
        let avg_flk = self.win_flicker_sum / n;
        let avg_p95 = self.win_p95_sum / n;
        let avg_strobe = self.win_strobe_sum / n;
        let avg_pump = self.win_pump_sum / n;
        let exp_ratio = if self.win_pre_exp_min < f32::MAX && self.win_pre_exp_min > 1e-6 {
            self.win_pre_exp_max / self.win_pre_exp_min
        } else {
            1.0
        };
        // Skip pure black loading screens (`avg_luma < 1.5`).
        if avg_luma >= 1.5 {
            let alert = avg_flk > 1.8 || avg_p95 > 4.0 || avg_strobe > 8.0 || self.win_dropouts > 0;
            if alert {
                tracing::warn!(
                    frame = frame_no,
                    mode = self.win_mode,
                    luma = format_args!("{avg_luma:.1}"),
                    flicker = format_args!("{avg_flk:.2}"),
                    tile_p95 = format_args!("{avg_p95:.2}"),
                    worst_tile = format_args!("{:.1}@({},{})", self.win_worst_tile, self.win_worst_pos.0, self.win_worst_pos.1),
                    strobe_pct = format_args!("{avg_strobe:.1}%"),
                    pump_p95 = format_args!("{avg_pump:.2}"),
                    dropouts = self.win_dropouts,
                    dlss_resets = self.win_dlss_resets,
                    pre_exp_span = format_args!("{exp_ratio:.2}x"),
                    "[STABILITY ALERT - FLICKER]"
                );
            } else {
                tracing::info!(
                    frame = frame_no,
                    mode = self.win_mode,
                    luma = format_args!("{avg_luma:.1}"),
                    flicker = format_args!("{avg_flk:.2}"),
                    tile_p95 = format_args!("{avg_p95:.2}"),
                    strobe_pct = format_args!("{avg_strobe:.1}%"),
                    pump_p95 = format_args!("{avg_pump:.2}"),
                    dropouts = self.win_dropouts,
                    "[STABILITY]"
                );
            }
        }
        self.win_frames = 0;
        self.win_luma_sum = 0.0;
        self.win_flicker_sum = 0.0;
        self.win_p95_sum = 0.0;
        self.win_strobe_sum = 0.0;
        self.win_pump_sum = 0.0;
        self.win_worst_tile = 0.0;
        self.win_worst_pos = (0, 0);
        self.win_dropouts = 0;
        self.win_dlss_resets = 0;
        self.win_pre_exp_min = f32::MAX;
        self.win_pre_exp_max = 0.0;
    }
}

pub(crate) fn compute_metrics(
    cur: &[[f32; 4]; TILE_COUNT],
    prev1: Option<&[[f32; 4]; TILE_COUNT]>,
    prev2: Option<&[[f32; 4]; TILE_COUNT]>,
    history_luma: &VecDeque<[f32; TILE_COUNT]>,
) -> StabilityMetrics {
    let mut luma_sum = 0.0f32;
    for t in cur {
        luma_sum += t[3];
    }
    let luma = luma_sum / (TILE_COUNT as f32);

    let Some(p1) = prev1 else {
        return StabilityMetrics { luma, ..Default::default() };
    };
    let mut p1_luma_sum = 0.0f32;
    for t in p1 {
        p1_luma_sum += t[3];
    }
    let p1_luma = p1_luma_sum / (TILE_COUNT as f32);
    let d_luma = (luma - p1_luma).abs();

    let Some(p2) = prev2 else {
        return StabilityMetrics { luma, d_luma, ..Default::default() };
    };
    let mut p2_luma_sum = 0.0f32;
    for t in p2 {
        p2_luma_sum += t[3];
    }
    let p2_luma = p2_luma_sum / (TILE_COUNT as f32);
    // 2nd derivative of whole-frame luma: 0 on linear fade/pan, spikes on 1-frame flicker.
    let hf2_frame = (luma - 2.0 * p1_luma + p2_luma).abs();

    let mut tile_hf = [0.0f32; TILE_COUNT];
    let mut hf_sum = 0.0f32;
    let mut worst_tile = 0.0f32;
    let mut worst_idx = 0usize;
    let mut strobes = 0usize;

    for i in 0..TILE_COUNT {
        let mut max_hf = 0.0f32;
        let mut flipped = false;
        // Check R, G, B separately so pure color disco is caught just as hard as luma disco.
        for c in 0..3 {
            let d1 = cur[i][c] - p1[i][c];
            let d0 = p1[i][c] - p2[i][c];
            let hf = (d1 - d0).abs();
            if hf > max_hf {
                max_hf = hf;
            }
            if d1 * d0 < 0.0 && d1.abs().min(d0.abs()) >= 2.0 {
                flipped = true;
            }
        }
        tile_hf[i] = max_hf;
        hf_sum += max_hf;
        if max_hf > worst_tile {
            worst_tile = max_hf;
            worst_idx = i;
        }
        if flipped {
            strobes += 1;
        }
    }

    let flicker = hf_sum / (TILE_COUNT as f32);
    tile_hf.sort_unstable_by(|a, b| a.total_cmp(b));
    let tile_p95 = tile_hf[(TILE_COUNT * 95) / 100];
    let strobe_pct = (100.0 * strobes as f32) / (TILE_COUNT as f32);

    // Rolling detrended std across `history_luma` (catches 1..7 Hz exposure/light pumping even during pans).
    let pump_p95 = if history_luma.len() >= 8 {
        let n = history_luma.len() as f32;
        let mut tile_std = [0.0f32; TILE_COUNT];
        for (i, out_std) in tile_std.iter_mut().enumerate() {
            let first = history_luma.front().unwrap()[i];
            let last = cur[i][3];
            let slope = (last - first) / n;
            let mut var = 0.0f32;
            for (k, h) in history_luma.iter().enumerate() {
                let trend = first + slope * (k as f32);
                let r = h[i] - trend;
                var += r * r;
            }
            *out_std = (var / n).sqrt();
        }
        tile_std.sort_unstable_by(|a, b| a.total_cmp(b));
        tile_std[(TILE_COUNT * 95) / 100]
    } else {
        0.0
    };

    let dropout = hf2_frame >= 6.0 || tile_p95 >= 15.0;
    StabilityMetrics {
        luma,
        d_luma,
        hf2_frame,
        flicker,
        tile_p95,
        worst_tile,
        worst_gx: (worst_idx % GRID_W) as u8,
        worst_gy: (worst_idx / GRID_W) as u8,
        strobe_pct,
        pump_p95,
        dropout,
    }
}

// --- D3D12 GPU Probe Resources ---

struct ProbeGpu {
    root_sig: ID3D12RootSignature,
    pso_tiles: ID3D12PipelineState,
    pso_thumb: ID3D12PipelineState,
    srv_heap: ID3D12DescriptorHeap,
    srv_inc: u32,
    tiles_uav: ID3D12Resource,
    tiles_rb: ID3D12Resource,
    tiles_rb_ptr: usize,
    thumb_uav: ID3D12Resource,
    thumb_rb: Option<ID3D12Resource>,
    thumb_rb_ptr: usize,
    slots: [SlotMeta; RING_SLOTS],
    cursor: usize,
    analyzer: Analyzer,
}

// SAFETY: D3D12 COM objects and mapped readback pointers are synchronized behind `PROBE` mutex.
unsafe impl Send for ProbeGpu {}

static PROBE: OnceLock<Mutex<Option<ProbeGpu>>> = OnceLock::new();

fn create_uav_buf(device: &ID3D12Device, bytes: u64, name: &str) -> Result<ID3D12Resource, String> {
    let dev10: ID3D12Device10 = device.cast().map_err(|e| format!("{name}: ID3D12Device10: {e}"))?;
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(256).next_multiple_of(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: valid device10 and Enhanced-Barrier UAV buffer desc.
    unsafe {
        dev10
            .CreateCommittedResource3(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_BARRIER_LAYOUT_UNDEFINED,
                None,
                None,
                None,
                &mut out,
            )
            .map_err(|e| format!("{name}: CreateCommittedResource3: {e}"))?;
    }
    let res = out.ok_or_else(|| format!("{name}: returned null"))?;
    super::bridge::set_res_name(&res, || name.to_owned());
    Ok(res)
}

fn create_rb_buf(device: &ID3D12Device, bytes: u64, name: &str) -> Result<(ID3D12Resource, usize), String> {
    let aligned = bytes.max(256).next_multiple_of(256);
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: aligned,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: valid readback buffer creation and persistent map.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut out,
            )
            .map_err(|e| format!("{name}: CreateCommittedResource: {e}"))?;
    }
    let res = out.ok_or_else(|| format!("{name}: returned null"))?;
    super::bridge::set_res_name(&res, || name.to_owned());
    let mut ptr = std::ptr::null_mut();
    // SAFETY: readback buffer lives as long as `ProbeGpu`.
    unsafe {
        res.Map(0, None, Some(&mut ptr))
            .map_err(|e| format!("{name}: Map: {e}"))?;
    }
    Ok((res, ptr as usize))
}

fn init_probe(device: &ID3D12Device) -> Result<ProbeGpu, String> {
    let srv_range = [D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let params = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: srv_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 1,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let rs_desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    let mut blob = None;
    let mut err = None;
    // SAFETY: valid versioned root signature description.
    unsafe {
        D3D12SerializeVersionedRootSignature(&rs_desc, &mut blob, Some(&mut err))
            .map_err(|e| format!("stability_probe root sig serialize: {e}"))?;
    }
    let blob = blob.ok_or_else(|| "stability_probe root sig blob null".to_owned())?;
    // SAFETY: valid serialized root signature bytes.
    let root_sig: ID3D12RootSignature = unsafe {
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device
            .CreateRootSignature(0, bytes)
            .map_err(|e| format!("stability_probe CreateRootSignature: {e}"))?
    };

    let make_pso = |dxil: &[u8], name: &str| -> Result<ID3D12PipelineState, String> {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: non-owning COM pointer valid for the call.
            pRootSignature: unsafe { std::mem::transmute_copy(&root_sig) },
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: dxil.as_ptr().cast(),
                BytecodeLength: dxil.len(),
            },
            ..Default::default()
        };
        // SAFETY: valid compute pipeline description.
        let pso: ID3D12PipelineState = unsafe {
            device
                .CreateComputePipelineState(&desc)
                .map_err(|e| format!("{name} PSO: {e}"))?
        };
        super::bridge::set_pso_name(&pso, || name.to_owned());
        Ok(pso)
    };
    let pso_tiles = make_pso(TILES_DXIL, "rtxpt_v2.stability.tiles")?;
    let pso_thumb = make_pso(THUMB_DXIL, "rtxpt_v2.stability.thumb")?;

    let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: RING_SLOTS as u32,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    // SAFETY: valid descriptor heap creation.
    let srv_heap: ID3D12DescriptorHeap = unsafe {
        device
            .CreateDescriptorHeap(&heap_desc)
            .map_err(|e| format!("stability_probe SRV heap: {e}"))?
    };
    // SAFETY: valid device query.
    let srv_inc = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };

    let analyzer = Analyzer::new();
    let tiles_bytes = (RING_SLOTS * TILES_SLOT_BYTES) as u64;
    let tiles_uav = create_uav_buf(device, tiles_bytes, "rtxpt_v2.stability.tiles_uav")?;
    let (tiles_rb, tiles_rb_ptr) = create_rb_buf(device, tiles_bytes, "rtxpt_v2.stability.tiles_rb")?;

    let want_thumbs = analyzer.thumbs.is_some();
    let thumb_bytes = if want_thumbs { (RING_SLOTS * THUMB_SLOT_BYTES) as u64 } else { 256 };
    let thumb_uav = create_uav_buf(device, thumb_bytes, "rtxpt_v2.stability.thumb_uav")?;
    let (thumb_rb, thumb_rb_ptr) = if want_thumbs {
        let (r, p) = create_rb_buf(device, thumb_bytes, "rtxpt_v2.stability.thumb_rb")?;
        (Some(r), p)
    } else {
        (None, 0)
    };

    Ok(ProbeGpu {
        root_sig,
        pso_tiles,
        pso_thumb,
        srv_heap,
        srv_inc,
        tiles_uav,
        tiles_rb,
        tiles_rb_ptr,
        thumb_uav,
        thumb_rb,
        thumb_rb_ptr,
        slots: [SlotMeta::default(); RING_SLOTS],
        cursor: 0,
        analyzer,
    })
}

/// Polls completed async readback slots (fence-gated, 0 GPU stall) and records the current frame's
/// 16x9 tile stability probe (+ optional 160x90 thumbnail) directly on `picture` (pre-HUD output).
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_present_picture(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    picture: &ID3D12Resource,
    format: DXGI_FORMAT,
    size: [u32; 2],
    frame_no: u64,
    done_fence: u64,
    next_fence: u64,
    keeps: &mut Vec<Box<dyn std::any::Any + Send>>,
) {
    if size[0] < 64 || size[1] < 64 {
        return;
    }
    let cell = PROBE.get_or_init(|| match init_probe(device) {
        Ok(p) => Mutex::new(Some(p)),
        Err(e) => {
            tracing::warn!(error = %e, "RTXPT v2 stability probe init failed; disabled");
            Mutex::new(None)
        }
    });
    let Ok(mut guard) = cell.try_lock() else { return };
    let Some(p) = guard.as_mut() else { return };

    // 1. Drain completed async readback slots in exact frame order (zero GPU stall).
    let mut ready: Vec<(u64, usize)> = p
        .slots
        .iter()
        .enumerate()
        .filter_map(|(i, s)| (s.pending && s.fence_val <= done_fence).then_some((s.frame_no, i)))
        .collect();
    ready.sort_unstable_by_key(|&(f, _)| f);
    for (_, idx) in ready {
        let meta = p.slots[idx];
        p.slots[idx].pending = false;
        let mut tiles = [[0.0f32; 4]; TILE_COUNT];
        // SAFETY: `fence_val <= done_fence` proves GPU copy into `tiles_rb[idx]` has completed.
        unsafe {
            let src = (p.tiles_rb_ptr as *const u8).add(idx * TILES_SLOT_BYTES);
            std::ptr::copy_nonoverlapping(src, tiles.as_mut_ptr().cast::<u8>(), TILES_SLOT_BYTES);
        }
        let thumb_slice = if meta.has_thumb && p.thumb_rb_ptr != 0 {
            // SAFETY: `fence_val <= done_fence` proves GPU copy into `thumb_rb[idx]` has completed.
            Some(unsafe {
                std::slice::from_raw_parts(
                    ((p.thumb_rb_ptr as *const u8).add(idx * THUMB_SLOT_BYTES)).cast::<u32>(),
                    THUMB_W * THUMB_H,
                )
            })
        } else {
            None
        };
        p.analyzer.push_frame(meta.frame_no, &tiles, meta.tel, thumb_slice);
    }

    // 2. Pick next free slot (skip only if all 8 slots are somehow still in flight).
    let slot = p.cursor % RING_SLOTS;
    if p.slots[slot].pending {
        return;
    }
    p.cursor = p.cursor.wrapping_add(1);

    let srv_fmt = match format {
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        f => f,
    };
    let is_linear_hdr = u32::from(srv_fmt == DXGI_FORMAT_R16G16B16A16_FLOAT);
    let do_thumb = p.thumb_rb.is_some() && p.analyzer.wants_thumb();

    let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: srv_fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    };

    let tiles_off = (slot * TILES_SLOT_BYTES) as u64;
    let thumb_off = (slot * THUMB_SLOT_BYTES) as u64;
    let consts = [size[0], size[1], is_linear_hdr, u32::from(do_thumb)];

    // SAFETY: `list` is open; `picture`, `tiles_uav`, `tiles_rb`, `thumb_uav`, `thumb_rb` live through execution.
    unsafe {
        let mut cpu = p.srv_heap.GetCPUDescriptorHandleForHeapStart();
        cpu.ptr += (slot as usize) * (p.srv_inc as usize);
        device.CreateShaderResourceView(picture, Some(&srv_desc), cpu);

        let mut gpu = p.srv_heap.GetGPUDescriptorHandleForHeapStart();
        gpu.ptr += (slot as u64) * u64::from(p.srv_inc);

        list.SetDescriptorHeaps(&[Some(p.srv_heap.clone())]);
        list.SetComputeRootSignature(&p.root_sig);
        list.SetComputeRoot32BitConstants(0, 4, consts.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, gpu);
        list.SetComputeRootUnorderedAccessView(2, p.tiles_uav.GetGPUVirtualAddress() + tiles_off);
        list.SetComputeRootUnorderedAccessView(
            3,
            p.thumb_uav.GetGPUVirtualAddress() + if do_thumb { thumb_off } else { 0 },
        );

        list.SetPipelineState(&p.pso_tiles);
        list.Dispatch(GRID_W as u32, GRID_H as u32, 1);

        if do_thumb {
            list.SetPipelineState(&p.pso_thumb);
            list.Dispatch((THUMB_W as u32).div_ceil(8), (THUMB_H as u32).div_ceil(8), 1);
        }

        // Sync compute UAV writes -> CopyBufferRegion into async readback ring.
        // D3D12 Enhanced Barriers require Offset = 0 and Size = u64::MAX for buffer barriers.
        let b_tiles = D3D12_BUFFER_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            SyncAfter: D3D12_BARRIER_SYNC_COPY,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
            pResource: std::mem::transmute_copy(&p.tiles_uav),
            Offset: 0,
            Size: u64::MAX,
        };
        if do_thumb {
            let b_thumb = D3D12_BUFFER_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                SyncAfter: D3D12_BARRIER_SYNC_COPY,
                AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                pResource: std::mem::transmute_copy(&p.thumb_uav),
                Offset: 0,
                Size: u64::MAX,
            };
            let arr = [b_tiles, b_thumb];
            let grp = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 2,
                Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: arr.as_ptr() },
            };
            list.Barrier(&[grp]);
        } else {
            let grp = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &b_tiles },
            };
            list.Barrier(&[grp]);
        }

        list.CopyBufferRegion(&p.tiles_rb, tiles_off, &p.tiles_uav, tiles_off, TILES_SLOT_BYTES as u64);
        if do_thumb && let Some(ref trb) = p.thumb_rb {
            list.CopyBufferRegion(trb, thumb_off, &p.thumb_uav, thumb_off, THUMB_SLOT_BYTES as u64);
        }

        // Transition slot back to UAV for next frame.
        let back_tiles = D3D12_BUFFER_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COPY,
            SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            AccessBefore: D3D12_BARRIER_ACCESS_COPY_SOURCE,
            AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            pResource: std::mem::transmute_copy(&p.tiles_uav),
            Offset: 0,
            Size: u64::MAX,
        };
        if do_thumb {
            let back_thumb = D3D12_BUFFER_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COPY,
                SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                AccessBefore: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                pResource: std::mem::transmute_copy(&p.thumb_uav),
                Offset: 0,
                Size: u64::MAX,
            };
            let arr = [back_tiles, back_thumb];
            let grp_back = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 2,
                Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: arr.as_ptr() },
            };
            list.Barrier(&[grp_back]);
        } else {
            let grp_back = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &back_tiles },
            };
            list.Barrier(&[grp_back]);
        }
    }

    keeps.push(Box::new(p.tiles_uav.clone()));
    keeps.push(Box::new(p.tiles_rb.clone()));
    if do_thumb {
        keeps.push(Box::new(p.thumb_uav.clone()));
        if let Some(ref trb) = p.thumb_rb {
            keeps.push(Box::new(trb.clone()));
        }
    }

    p.slots[slot] = SlotMeta {
        pending: true,
        fence_val: next_fence,
        frame_no,
        has_thumb: do_thumb,
        tel: capture_telemetry(),
    };
}

/// Flushes buffered `stability.jsonl` / `thumbs.rgb` outputs cleanly on process exit.
pub(crate) fn flush_on_exit() {
    let Some(cell) = PROBE.get() else { return };
    if let Ok(mut guard) = cell.lock()
        && let Some(p) = guard.as_mut()
    {
        if let Some(w) = p.analyzer.jsonl.as_mut() {
            let _ = w.flush();
        }
        if let Some(w) = p.analyzer.thumbs.as_mut() {
            let _ = w.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_linear_pan_has_zero_hf2_and_zero_strobe() {
        let mut t0 = [[10.0f32; 4]; TILE_COUNT];
        let mut t1 = [[20.0f32; 4]; TILE_COUNT];
        let mut t2 = [[30.0f32; 4]; TILE_COUNT];
        for i in 0..TILE_COUNT {
            t0[i][3] = 10.0;
            t1[i][3] = 20.0;
            t2[i][3] = 30.0;
        }
        let m = compute_metrics(&t2, Some(&t1), Some(&t0), &VecDeque::new());
        assert!(m.hf2_frame < 1e-4, "linear brightness ramp must have ~0 hf2_frame, got {}", m.hf2_frame);
        assert!(m.flicker < 1e-4, "linear brightness ramp must have ~0 tile flicker, got {}", m.flicker);
        assert_eq!(m.strobe_pct, 0.0);
        assert!(!m.dropout);
    }

    #[test]
    fn alternating_disco_triggers_high_hf2_and_strobe() {
        let t0 = [[20.0f32; 4]; TILE_COUNT];
        let t1 = [[80.0f32; 4]; TILE_COUNT];
        let t2 = [[20.0f32; 4]; TILE_COUNT];
        let m = compute_metrics(&t2, Some(&t1), Some(&t0), &VecDeque::new());
        assert!((m.hf2_frame - 120.0).abs() < 1e-3);
        assert!((m.flicker - 120.0).abs() < 1e-3);
        assert!((m.strobe_pct - 100.0).abs() < 1e-3);
        assert!(m.dropout);
    }

    #[test]
    fn localized_single_lamp_strobe_caught_by_worst_tile() {
        let t0 = [[30.0f32; 4]; TILE_COUNT];
        let mut t1 = [[30.0f32; 4]; TILE_COUNT];
        let t2 = [[30.0f32; 4]; TILE_COUNT];
        // One single tile (7, 4) flashes bright green by +40 luma
        let idx = 4 * GRID_W + 7;
        t1[idx] = [30.0, 90.0, 30.0, 65.0];
        let m = compute_metrics(&t2, Some(&t1), Some(&t0), &VecDeque::new());
        assert!((m.worst_tile - 120.0).abs() < 1e-3);
        assert_eq!((m.worst_gx, m.worst_gy), (7, 4));
        assert!(m.strobe_pct > 0.5);
    }
}
