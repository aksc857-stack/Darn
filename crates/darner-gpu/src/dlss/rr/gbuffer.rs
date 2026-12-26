//! The title's render target bindings, seen at its `OMSetRenderTargets` (`draw::State::set_targets`
//! calls [`bound`]): Ray Reconstruction selects the latest matching G-buffer for the
//! upscale's depth texture.

use std::collections::BTreeMap;
use std::sync::Mutex;

use super::Map;

/// One slot of a binding: the title's texture (`This` as a number, 0 for a null view), the
/// view's format, the texture's own format, and its size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Slot {
    pub(super) resource: usize,
    pub(super) serial: u64,
    view_format: u32,
    format: u32,
    width: u64,
    height: u32,
}

/// The last binding of the G-buffer pass `DARNER_RR_GBUFFER` names.
#[derive(Clone, Debug)]
pub(crate) struct Bound {
    /// The frame it was recorded for (`queue::presented() + 1` then).
    pub frame: u64,
    /// The texture of each slot (0: a null view).
    pub(super) slots: Vec<Slot>,
    /// The size of its targets (all the same: [`fits`]).
    pub size: [u32; 2],
    /// The depth texture paired with this G-buffer pass.
    pub depth: usize,
}

static LATEST: Mutex<BTreeMap<u64, Bound>> = Mutex::new(BTreeMap::new());

/// The latest binding of the G-buffer pass for this depth texture.
pub(crate) fn latest(depth: usize) -> Option<Bound> {
    let serial = crate::resource::host_copy_made(depth as crate::object::This)?.serial;
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).get(&serial).cloned()
}

/// Returns the title resource pointer bound at G-buffer slot `slot` (0 if unset).
pub(crate) fn slot_resource(bound: &Bound, slot: usize) -> usize {
    bound.slots.get(slot).map_or(0, |s| s.resource)
}

/// Returns the latest G-buffer title depth resource pointer (`D32_FLOAT` `OMSetRenderTargets`
/// depth, NOT the sign-bit-encoded `*scene + 0x0F80` copy) paired specifically with `gbuf0`
/// (preventing full-res planar mirror G-buffer passes like bathroom mirrors in `ch1-sarc0010`
/// from colliding with the main camera's depth buffer at the same `[width, height]`).
pub(crate) fn latest_depth_title_for_gbuf0(
    gbuf0: usize,
    size: [u32; 2],
    fresh: u64,
) -> Option<usize> {
    if gbuf0 == 0 {
        return None;
    }
    let now = crate::queue::presented() + 1;
    let map = LATEST.lock().unwrap_or_else(|e| e.into_inner());
    let bound = map
        .values()
        .filter(|b| {
            b.size == size
                && b.depth != 0
                && b.slots.first().is_some_and(|s| s.resource == gbuf0)
                && (now.saturating_sub(fresh)..=now.saturating_add(2)).contains(&b.frame)
        })
        .max_by_key(|b| b.frame)?;
    Some(bound.depth)
}

/// Returns the latest G-buffer title depth resource pointer (`D32_FLOAT` `OMSetRenderTargets`
/// depth, NOT the sign-bit-encoded `*scene + 0x0F80` copy) matching `size` (within `fresh` frames).
pub(crate) fn latest_depth_title_for(size: [u32; 2], fresh: u64) -> Option<usize> {
    let now = crate::queue::presented() + 1;
    let map = LATEST.lock().unwrap_or_else(|e| e.into_inner());
    let bound = map
        .values()
        .filter(|b| {
            b.size == size
                && b.depth != 0
                && (now.saturating_sub(fresh)..=now.saturating_add(2)).contains(&b.frame)
        })
        .max_by_key(|b| b.frame)?;
    Some(bound.depth)
}

/// Returns the latest G-buffer depth texture matching `size` (within `fresh` frames).
pub(crate) fn latest_depth_for(
    size: [u32; 2],
    fresh: u64,
) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    let now = crate::queue::presented() + 1;
    let map = LATEST.lock().unwrap_or_else(|e| e.into_inner());
    let bound = map
        .values()
        .filter(|b| {
            b.size == size
                && b.depth != 0
                && (now.saturating_sub(fresh)..=now.saturating_add(2)).contains(&b.frame)
        })
        .max_by_key(|b| b.frame)?;
    Some(crate::resource::host_copy(bound.depth as crate::object::This)?.texture.clone())
}

/// `pass:<f0>/<f1>/...`: a binding's key, as `DARNER_RR_GBUFFER` takes it.
pub(crate) fn pass_key(formats: &[u32]) -> String {
    let formats: Vec<String> = formats.iter().map(|&f| if f == 0 { "_".to_owned() } else { f.to_string() }).collect();
    format!("pass:{}", formats.join("/"))
}

/// Whether Ray Reconstruction or RTXPT v2 watches G-buffer bindings (live-switchable).
fn watching() -> bool {
    super::asked() || crate::rtxpt_v2::is_armed()
}

/// The title binds render targets `handles` (in slot order) and depth `depth`.
pub(crate) fn bound(handles: &[u64], depth: u64) {
    if !watching() || depth == 0 {
        return;
    }
    let map = super::map();
    let n = handles.len();
    if n != map.pass.len() || n > 8 {
        return;
    }
    let mut slots_buf = [Slot::default(); 8];
    for (dst, &h) in slots_buf[..n].iter_mut().zip(handles.iter()) {
        *dst = slot_of(h);
    }
    let slots_slice = &slots_buf[..n];
    if !matches(map, slots_slice) {
        return;
    }
    let frame = crate::queue::presented() + 1;
    let Some(depth) = crate::descriptor::dsv_record(depth).map(|r| describe(r.resource, r.depth_desc().map_or(0, |d| d.Format.0 as u32))) else {
        return;
    };
    if let Ok(width) = u32::try_from(depth.width)
        && fits(slots_slice, Some(depth), [width, depth.height])
    {
        let mut latest = LATEST.lock().unwrap_or_else(|e| e.into_inner());
        latest.retain(|_, binding| frame.saturating_sub(binding.frame) <= super::FRESH_FRAMES);
        if latest.get(&depth.serial).is_none_or(|binding| binding.frame <= frame) {
            latest.insert(
                depth.serial,
                Bound { frame, slots: slots_slice.to_vec(), size: [width, depth.height], depth: depth.resource },
            );
        }
    }
}

/// Whether `slots` is the pass `map` names: as many slots, of the same view formats.
fn matches(map: &Map, slots: &[Slot]) -> bool {
    map.pass.len() == slots.len() && map.pass.iter().zip(slots).all(|(&f, s)| f == s.view_format)
}

/// The G-buffer's depth and colour targets use the same size.
fn fits(slots: &[Slot], depth: Option<Slot>, render: [u32; 2]) -> bool {
    let sized = |s: &Slot| s.width == u64::from(render[0]) && s.height == render[1];
    depth.is_some_and(|d| d.serial != 0 && sized(&d))
        && slots.iter().filter(|s| s.view_format != 0).all(sized)
}

fn slot_of(handle: u64) -> Slot {
    let Some(record) = crate::descriptor::rtv_record(handle) else {
        return Slot { resource: 0, serial: 0, view_format: 0, format: 0, width: 0, height: 0 };
    };
    let view_format = record.desc().map_or(0, |d| d.Format.0 as u32);
    describe(record.resource, view_format)
}

fn describe(resource: crate::object::This, view_format: u32) -> Slot {
    match crate::resource::host_copy(resource) {
        Some(texture) => {
            // SAFETY: a live texture.
            let d = unsafe { texture.texture.GetDesc() };
            let format = d.Format.0 as u32;
            Slot {
                resource: resource as usize,
                serial: texture.serial,
                view_format: if view_format == 0 { format } else { view_format },
                format,
                width: d.Width,
                height: d.Height,
            }
        }
        None => Slot { resource: resource as usize, serial: 0, view_format: 0, format: 0, width: 0, height: 0 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(resource: usize, format: u32, width: u64, height: u32) -> Slot {
        Slot { resource, serial: resource as u64, view_format: format, format, width, height }
    }

    #[test]
    fn a_pass_key_is_what_the_map_takes() {
        assert_eq!(pass_key(&[28, 0, 10]), "pass:28/_/10");
        let map = Map::parse(&format!("{},albedo:0,specular:0,normals:2,roughness:2a", pass_key(&[28, 0, 10]))).unwrap();
        assert!(matches(&map, &[slot(1, 28, 8, 8), slot(0, 0, 0, 0), slot(3, 10, 8, 8)]));
        assert!(!matches(&map, &[slot(1, 28, 8, 8), slot(3, 10, 8, 8)]));
        assert!(!matches(&map, &[slot(1, 87, 8, 8), slot(0, 0, 0, 0), slot(3, 10, 8, 8)]));
    }

    /// Only the pass at the render size, with its depth of that size, is the G-buffer: the same
    /// formats at 1024x1024 (a reflection view) are not.
    #[test]
    fn only_the_pass_at_the_render_size_counts() {
        let render = [1706, 960];
        let gbuffer = [slot(1, 29, 1706, 960), slot(0, 0, 0, 0), slot(2, 28, 1706, 960)];
        let depth = Some(slot(3, 19, 1706, 960));
        assert!(fits(&gbuffer, depth, render));
        let mirror = [slot(1, 29, 1024, 1024), slot(0, 0, 0, 0), slot(2, 28, 1024, 1024)];
        assert!(!fits(&mirror, Some(slot(3, 19, 1024, 1024)), render));
        assert!(!fits(&gbuffer, None, render), "no depth");
        assert!(!fits(&gbuffer, Some(slot(3, 19, 1024, 1024)), render), "depth of another size");
        assert!(!fits(&gbuffer, depth, [2560, 1440]), "not the render size");
    }
}
