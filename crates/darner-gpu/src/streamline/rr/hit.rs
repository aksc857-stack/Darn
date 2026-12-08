use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G8X24_TYPELESS, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::host::{HostList, transition};
use crate::resource::{self, Held};

struct Route {
    resources: [usize; 2],
    serials: [u64; 2],
    depth_serial: u64,
    render: [u32; 2],
    views: VecDeque<(u64, super::View)>,
    stamp: ID3D12Resource,
    trace: Option<(usize, u64)>,
}

pub(super) struct Matched {
    pub resources: [Held; 2],
    pub view: Option<super::View>,
    pub stamp: [ID3D12Resource; 2],
    pub trace: Option<(Held, u64)>,
}

static ROUTES: Mutex<VecDeque<Route>> = Mutex::new(VecDeque::new());
static CLOCK: OnceLock<Option<ID3D12Resource>> = OnceLock::new();

#[cfg(feature = "diagnostics")]
pub(super) fn clock() -> Option<&'static ID3D12Resource> {
    CLOCK.get_or_init(|| buffer(&crate::host::host()?.device, false)).as_ref()
}

pub(crate) fn requested() -> bool {
    super::asked() && crate::toggled!("DARNER_RR_HIT")
}

/// `DARNER_RR_HIT_DISTANCE=1`: RR takes the hit distance itself in place of the specular
/// motion vectors made from it.
pub(crate) fn distance_tagged() -> bool {
    crate::asked_for!("DARNER_RR_HIT_DISTANCE")
}

pub(crate) fn filled_requested() -> bool {
    static FILLED: OnceLock<bool> = OnceLock::new();
    *FILLED.get_or_init(|| {
        filled_enabled(
            darner_shader::emit::rr_full_grid(),
            std::env::var("DARNER_RR_FILLED_HIT").as_deref().ok(),
            darner_shader::emit::hw_sample_setting().is_some_and(|samples| samples.quarters < 4),
        )
    })
}

fn filled_enabled(full_grid: bool, setting: Option<&str>, sparse: bool) -> bool {
    full_grid && match setting {
        Some("0") => false,
        Some("1") => true,
        _ => sparse,
    }
}

pub(super) fn buffer(device: &ID3D12Device, trace_stamp: bool) -> Option<ID3D12Resource> {
    let mut buffer = None;
    // SAFETY: committed buffer with a complete descriptor.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: if trace_stamp { 24 } else { 16 },
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut buffer,
        ).ok()?;
    }
    buffer
}

pub(super) fn write(list: &ID3D12GraphicsCommandList2, target: &ID3D12Resource, offset: u64, values: &[u32]) {
    debug_assert!((offset as usize + values.len() * 4) <= 24 && values.len() <= 4);
    // SAFETY: the caller records on an open list and transitions the live buffer to COPY_DEST.
    unsafe {
        let at = target.GetGPUVirtualAddress() + offset;
        let mut words = [D3D12_WRITEBUFFERIMMEDIATE_PARAMETER::default(); 4];
        for (i, &value) in values.iter().enumerate() {
            words[i] = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at + 4 * i as u64, Value: value };
        }
        list.WriteBufferImmediate(values.len() as u32, words.as_ptr(), None);
    }
}

pub(crate) fn present(list: &HostList, frame: u64) {
    let Some(Some(clock)) = CLOCK.get() else { return };
    let Ok(list2) = list.list.cast::<ID3D12GraphicsCommandList2>() else { return };
    let common = D3D12_RESOURCE_STATE_COMMON;
    let dest = D3D12_RESOURCE_STATE_COPY_DEST;
    // SAFETY: the present list follows the title's submitted lists. The clock rests in COMMON.
    unsafe { crate::barstat::rb(&list.list, &[transition(clock, common, dest)]) };
    write(&list2, clock, 0, &[frame as u32]);
    // SAFETY: the clock returns to COMMON before another list uses it.
    unsafe { crate::barstat::rb(&list.list, &[transition(clock, dest, common)]) };
    list.keep(clock);
}

pub(super) fn mark(list: &ID3D12GraphicsCommandList, stamp: &ID3D12Resource, clock: &ID3D12Resource, jitter: [f32; 2], trace_serial: Option<u64>) -> bool {
    let Ok(list2) = list.cast::<ID3D12GraphicsCommandList2>() else { return false };
    let common = D3D12_RESOURCE_STATE_COMMON;
    let dest = D3D12_RESOURCE_STATE_COPY_DEST;
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    // SAFETY: the draw precedes the copies. All lists leave both buffers in COMMON.
    unsafe {
        crate::barstat::rb(list, &[transition(stamp, common, dest), transition(clock, common, source)]);
        list.CopyBufferRegion(stamp, 0, clock, 0, 4);
        write(&list2, stamp, 4, &[1, jitter[0].to_bits(), jitter[1].to_bits()]);
        if let Some(serial) = trace_serial {
            write(&list2, stamp, 16, &[serial as u32, (serial >> 32) as u32]);
        }
        crate::barstat::rb(list, &[transition(stamp, dest, common), transition(clock, source, common)]);
    }
    true
}

pub(crate) fn note(list: &HostList, distance: usize, owners: usize, depth: usize, trace: Option<usize>, viewport: Option<[f32; 2]>, constants: &[u8; 480]) {
    let resources = [distance, owners];
    let [Some(distance), Some(owners), Some(depth)] = [distance, owners, depth].map(|p| resource::made_copy(p as crate::object::This)) else {
        return;
    };
    let render = if let Some(viewport) = viewport {
        viewport.map(|extent| extent.round() as u32)
    } else {
        // SAFETY: the title's bound textures have live host copies.
        let [distance, owners, depth] = [&distance, &owners, &depth].map(|resource| unsafe { resource.texture.GetDesc() });
        let valid = [
            (distance, DXGI_FORMAT_R16G16_FLOAT), (owners, DXGI_FORMAT_R32_UINT), (depth, DXGI_FORMAT_R32G8X24_TYPELESS),
        ].into_iter().all(|(desc, format)| desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
            && desc.Format == format && desc.SampleDesc.Count == 1 && desc.DepthOrArraySize == 1);
        let Ok(width) = u32::try_from(depth.Width) else { return };
        let render = [width, depth.Height];
        let Ok(width) = u32::try_from(distance.Width) else { return };
        let grid = [width, distance.Height];
        if !valid || owners.Width != distance.Width || owners.Height != distance.Height
            || (grid != render && grid != render.map(|pixels| pixels.div_ceil(2)))
        {
            return;
        }
        render
    };
    let Some(view) = super::View::of_constants(constants) else { return };
    let Some(device) = crate::host::host().map(|host| &host.device) else { return };
    let Some(clock) = CLOCK.get_or_init(|| buffer(device, false)) else { return };
    let frame = crate::queue::presented() + 1;
    let serials = [distance.serial, owners.serial];
    let trace_stamp = filled_requested() && {
        // SAFETY: the title's bound distance texture has a live host copy.
        let desc = unsafe { distance.texture.GetDesc() };
        desc.Width == u64::from(render[0]) && desc.Height == render[1]
    };
    let trace = trace.filter(|_| trace_stamp).and_then(|resource| {
        let copy = resource::made_copy(resource as crate::object::This)?;
        // SAFETY: the title's bound texture has a live host copy.
        let desc = unsafe { copy.texture.GetDesc() };
        (desc.Format == DXGI_FORMAT_R11G11B10_FLOAT && desc.Width == u64::from(render[0])
            && desc.Height == render[1] && desc.SampleDesc.Count == 1 && desc.DepthOrArraySize == 1
            && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D).then_some((resource, copy.serial))
    });
    let stamp = {
        let mut routes = ROUTES.lock().unwrap_or_else(|e| e.into_inner());
        routes.retain(|route| !route.views.back().is_some_and(|(last, _)| frame.saturating_sub(*last) > 8));
        let i = match routes.iter().position(|route| route.serials == serials && route.depth_serial == depth.serial && route.render == render) {
            Some(i) => i,
            None => {
                if routes.len() == 16 {
                    return;
                }
                let Some(stamp) = buffer(device, trace_stamp) else { return };
                routes.push_back(Route { resources, serials, depth_serial: depth.serial, render, views: VecDeque::new(), stamp, trace });
                routes.len() - 1
            }
        };
        let route = &mut routes[i];
        route.trace = trace;
        if route.views.back() != Some(&(frame, view)) {
            if route.views.len() == 8 {
                route.views.pop_front();
            }
            route.views.push_back((frame, view));
        }
        route.stamp.clone()
    };
    let jitter = [0, 1].map(|axis| view.jitter[axis] * render[axis] as f32 * [-0.5, 0.5][axis]);
    let trace_serial = trace_stamp.then_some(trace.map_or(0, |(_, serial)| serial));
    if mark(&list.list, &stamp, clock, jitter, trace_serial) {
        list.keep(&stamp);
        list.keep(clock);
        tracing::trace!(frame, list = list as *const HostList as usize, ?serials, depth = depth.serial, ?jitter, "RR hit tile read");
        once!(info, "Ray Reconstruction: opaque reflection tile inputs recorded");
    }
}

pub(super) fn take(host: &HostList, frame: u64, depth: usize, jitter: [f32; 2], render: [u32; 2]) -> Option<Matched> {
    let clock = CLOCK.get()?.as_ref()?;
    let depth = resource::made_copy(depth as crate::object::This)?;
    let routes = ROUTES.lock().unwrap_or_else(|e| e.into_inner());
    let mut matching = routes.iter().filter(|route| route.depth_serial == depth.serial && route.render == render);
    let route = matching.next()?;
    if matching.next().is_some() {
        tracing::debug!(frame, depth = depth.serial, ?render, "Ray Reconstruction: several reflection tile bindings match the depth");
        return None;
    }
    let view = route.views.iter().rev().find(|(seen, view)| {
        (frame.saturating_sub(1)..=frame).contains(seen)
            && (0..2).all(|axis| {
                let pixels = view.jitter[axis] * render[axis] as f32 * [-0.5, 0.5][axis];
                (pixels - jitter[axis]).abs() < 0.015
            })
    }).map(|(_, view)| *view);
    let [Some(distance), Some(owners)] = route.resources.map(resource::held_texture) else { return None };
    let [Some(distance_copy), Some(owners_copy)] = [distance.get(), owners.get()].map(resource::made_copy) else { return None };
    if route.serials != [distance_copy.serial, owners_copy.serial] {
        return None;
    }
    tracing::trace!(frame, list = host as *const HostList as usize, serials = ?route.serials, depth = depth.serial, ?jitter, view_matched = view.is_some(), "RR hit tile bound");
    let trace = route.trace.and_then(|(resource, serial)| {
        let texture = resource::held_texture(resource)?;
        let copy = resource::made_copy(texture.get() as crate::object::This)?;
        (copy.serial == serial).then_some((texture, serial))
    });
    Some(Matched { resources: [distance, owners], view, stamp: [route.stamp.clone(), clock.clone()], trace })
}

#[cfg(test)]
#[test]
fn copied_hits_default_to_full_grid_sparse_sampling() {
    assert!(filled_enabled(true, None, true));
    assert!(!filled_enabled(true, None, false));
    assert!(!filled_enabled(false, None, true));
    assert!(filled_enabled(true, Some("1"), false));
    assert!(!filled_enabled(true, Some("0"), true));
    assert!(!filled_enabled(false, Some("1"), true));
}
