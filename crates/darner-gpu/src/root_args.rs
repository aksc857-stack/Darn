//! `DARNER_ROOT_ARG_SKIP` (on by default; `=0` disables): graphics and compute
//! root arguments, vertex buffer views, and index buffer views that the host
//! list already holds are not set again.
//!
//! Every draw, mesh dispatch, and compute dispatch of the title sets all of
//! its pipeline's root arguments on the host list ([`crate::draw::State::bind`])
//! and graphics IA buffer views ([`crate::draw::State::prepare_for`]): the
//! user-data constants (up to 64 dwords), each root view, and IA buffer views,
//! whether or not they changed since the draw before (a G-buffer pass: some
//! 2,250 draws of one pixel program a frame, in runs of a few dozen per
//! pipeline). D3D12 keeps root arguments across draws/dispatches and across
//! `SetPipelineState`; only `SetGraphicsRootSignature` /
//! `SetComputeRootSignature` (and a new recording) leaves that side's root
//! arguments undefined, while vertex/index buffers persist across
//! `SetGraphicsRootSignature` and `SetPipelineState`. Leaving redundant binds
//! out changes nothing the card does and avoids repeated driver state copies.
//!
//! What the host list holds is tracked inline per [`crate::draw::State`] with
//! zero heap allocations in the common case, and invalidated at every host
//! boundary (`clear_side(compute)` at `SetGraphicsRootSignature` /
//! `SetComputeRootSignature` and internal compute passes; `clear_vb` at custom
//! VB binds; `clear_all` at new recordings, list switches, mesh rests, and
//! `State::replay`).
//!
//! A line every 600 frames counts the calls asked for and left out.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{D3D12_INDEX_BUFFER_VIEW, D3D12_VERTEX_BUFFER_VIEW};

const INLINE_CONSTS: usize = 4;
const MAX_INLINE_DWORDS: usize = 64;
const INLINE_VIEWS: usize = 32;
const MAX_VB_SLOTS: usize = 32;

/// Whether the switch is on (read once; on by default, `DARNER_ROOT_ARG_SKIP=0` disables).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DARNER_ROOT_ARG_SKIP").is_none_or(|v| v != "0");
        if on {
            tracing::info!("DARNER_ROOT_ARG_SKIP=1: redundant graphics/compute root args and VB/IB bindings are skipped");
        } else {
            tracing::info!("DARNER_ROOT_ARG_SKIP=0: root args and VB/IB caching disabled");
        }
        on
    })
}

/// The kind of a root argument (a parameter's type is fixed by its root
/// signature; kept with the value all the same).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Cbv,
    Srv,
    Uav,
    Table,
}

#[derive(Clone, Copy)]
struct ConstSlot {
    param: u32,
    len: u8,
    data: [u32; MAX_INLINE_DWORDS],
}

impl ConstSlot {
    const fn empty() -> Self {
        Self { param: 0, len: 0, data: [0; MAX_INLINE_DWORDS] }
    }
}

/// Inline root-argument cache for one pipeline side (`graphics` or `compute`).
struct Side {
    /// Inline root constants by parameter: the dwords set from offset 0.
    const_slots: [ConstSlot; INLINE_CONSTS],
    const_used: usize,
    /// Overflow storage when a root signature uses more than [`INLINE_CONSTS`]
    /// constant params or > [`MAX_INLINE_DWORDS`] dwords.
    overflow_consts: Vec<(u32, Vec<u32>)>,
    /// Inline root views and one-view tables keyed directly by `param < 32`.
    views: [(Kind, u64); INLINE_VIEWS],
    view_mask: u32,
    /// Overflow storage for `param >= 32`.
    overflow_views: Vec<(u32, Kind, u64)>,
}

impl Default for Side {
    fn default() -> Self {
        Self {
            const_slots: [const { ConstSlot::empty() }; INLINE_CONSTS],
            const_used: 0,
            overflow_consts: Vec::new(),
            views: [const { (Kind::Cbv, 0) }; INLINE_VIEWS],
            view_mask: 0,
            overflow_views: Vec::new(),
        }
    }
}

impl Side {
    fn clear(&mut self) {
        self.const_used = 0;
        self.view_mask = 0;
        self.overflow_consts.clear();
        self.overflow_views.clear();
    }

    /// Returns `true` if `values` must be set at `param` (cache updated).
    fn constants(&mut self, param: u32, values: &[u32]) -> bool {
        if values.len() <= MAX_INLINE_DWORDS {
            // Remove any prior overflow entry for `param` if it used to be > MAX_INLINE_DWORDS.
            if !self.overflow_consts.is_empty()
                && let Some(pos) = self.overflow_consts.iter().position(|(p, _)| *p == param)
            {
                let (_, prev) = self.overflow_consts.swap_remove(pos);
                let matched = prev.as_slice() == values;
                if self.const_used < INLINE_CONSTS {
                    let slot = &mut self.const_slots[self.const_used];
                    slot.param = param;
                    slot.len = values.len() as u8;
                    slot.data[..values.len()].copy_from_slice(values);
                    self.const_used += 1;
                } else {
                    self.overflow_consts.push((param, values.to_vec()));
                }
                return !matched;
            }
            for slot in &mut self.const_slots[..self.const_used] {
                if slot.param == param {
                    if &slot.data[..usize::from(slot.len)] == values {
                        return false;
                    }
                    slot.len = values.len() as u8;
                    slot.data[..values.len()].copy_from_slice(values);
                    return true;
                }
            }
            if self.const_used < INLINE_CONSTS {
                let slot = &mut self.const_slots[self.const_used];
                slot.param = param;
                slot.len = values.len() as u8;
                slot.data[..values.len()].copy_from_slice(values);
                self.const_used += 1;
                return true;
            }
        } else if let Some(pos) = self.const_slots[..self.const_used].iter().position(|s| s.param == param) {
            self.const_used -= 1;
            if pos != self.const_used {
                self.const_slots[pos] = self.const_slots[self.const_used];
            }
        }

        match self.overflow_consts.iter_mut().find(|(p, _)| *p == param) {
            Some((_, held)) if held.as_slice() == values => false,
            Some((_, held)) => {
                held.clear();
                held.extend_from_slice(values);
                true
            }
            None => {
                self.overflow_consts.push((param, values.to_vec()));
                true
            }
        }
    }

    /// Returns `true` if `value` of `kind` must be set at `param` (cache updated).
    fn view(&mut self, param: u32, kind: Kind, value: u64) -> bool {
        let idx = param as usize;
        if idx < INLINE_VIEWS {
            let bit = 1u32 << idx;
            if self.view_mask & bit != 0 && self.views[idx] == (kind, value) {
                return false;
            }
            self.views[idx] = (kind, value);
            self.view_mask |= bit;
            return true;
        }
        match self.overflow_views.iter_mut().find(|(p, ..)| *p == param) {
            Some((_, k, v)) if *k == kind && *v == value => false,
            Some(entry) => {
                *entry = (param, kind, value);
                true
            }
            None => {
                self.overflow_views.push((param, kind, value));
                true
            }
        }
    }
}

/// What one host list holds of the graphics/compute root arguments and IA
/// buffers set through here since they were last invalidated.
pub(crate) struct RootArgs {
    /// Per-side caches: index `0` = graphics, `1` = compute.
    sides: [Side; 2],
    /// Cached vertex buffer views `(BufferLocation, SizeInBytes, StrideInBytes)`.
    vb_slots: [(u64, u32, u32); MAX_VB_SLOTS],
    vb_valid: u32,
    /// Cached index buffer view `(BufferLocation, SizeInBytes, Format)`.
    ib: Option<(u64, u32, i32)>,
    /// Per-list uncontended counters flushed to [`COUNTS`] on clear/drop.
    local_counts: [u64; COUNT_LEN],
}

impl Default for RootArgs {
    fn default() -> Self {
        Self {
            sides: [Side::default(), Side::default()],
            vb_slots: [(0, 0, 0); MAX_VB_SLOTS],
            vb_valid: 0,
            ib: None,
            local_counts: [0; COUNT_LEN],
        }
    }
}

impl Drop for RootArgs {
    fn drop(&mut self) {
        self.flush_counts();
    }
}

impl RootArgs {
    fn flush_counts(&mut self) {
        for (dst, src) in COUNTS.iter().zip(&mut self.local_counts) {
            if *src != 0 {
                dst.fetch_add(*src, Relaxed);
                *src = 0;
            }
        }
    }

    /// Root arguments on `compute` side (`false` = graphics, `true` = compute)
    /// are undefined after `Set*RootSignature` or an internal compute pass;
    /// VB/IB bindings persist across root signature changes.
    pub(crate) fn clear_side(&mut self, compute: bool) {
        self.flush_counts();
        self.sides[usize::from(compute)].clear();
    }

    /// Invalidates cached vertex buffer bindings after an ad-hoc `IASetVertexBuffers`.
    pub(crate) fn clear_vb(&mut self) {
        self.vb_valid = 0;
    }

    /// Nothing is known any more (new list/recording, reset, replay, mesh rest).
    pub(crate) fn clear_all(&mut self) {
        self.flush_counts();
        self.sides[0].clear();
        self.sides[1].clear();
        self.vb_valid = 0;
        self.ib = None;
    }

    /// Whether `values` must be set at `param` on `compute` side (from offset 0);
    /// noted as held if so.
    pub(crate) fn constants(&mut self, compute: bool, param: u32, values: &[u32]) -> bool {
        self.local_counts[CONSTANTS_ASKED] += 1;
        let emit = self.sides[usize::from(compute)].constants(param, values);
        if !emit {
            self.local_counts[CONSTANTS_LEFT_OUT] += 1;
        }
        emit
    }

    /// Whether the view or table `value` of `kind` must be set at `param` on
    /// `compute` side; noted as held if so.
    pub(crate) fn view(&mut self, compute: bool, param: u32, kind: Kind, value: u64) -> bool {
        self.local_counts[VIEWS_ASKED] += 1;
        let emit = self.sides[usize::from(compute)].view(param, kind, value);
        if !emit {
            self.local_counts[VIEWS_LEFT_OUT] += 1;
        }
        emit
    }

    /// Whether `views` starting at slot 0 must be sent to `IASetVertexBuffers`.
    pub(crate) fn vertex_buffers(&mut self, views: &[D3D12_VERTEX_BUFFER_VIEW]) -> bool {
        self.local_counts[VB_ASKED] += 1;
        if views.len() > MAX_VB_SLOTS {
            self.vb_valid = 0;
            return true;
        }
        let mut changed = false;
        for (slot, v) in views.iter().enumerate() {
            let tuple = (v.BufferLocation, v.SizeInBytes, v.StrideInBytes);
            let bit = 1u32 << slot;
            if self.vb_valid & bit == 0 || self.vb_slots[slot] != tuple {
                changed = true;
                self.vb_slots[slot] = tuple;
                self.vb_valid |= bit;
            }
        }
        if !changed {
            self.local_counts[VB_LEFT_OUT] += 1;
        }
        changed
    }

    /// Whether `view` must be sent to `IASetIndexBuffer`.
    pub(crate) fn index_buffer(&mut self, view: &D3D12_INDEX_BUFFER_VIEW) -> bool {
        self.local_counts[IB_ASKED] += 1;
        let tuple = (view.BufferLocation, view.SizeInBytes, view.Format.0);
        if self.ib == Some(tuple) {
            self.local_counts[IB_LEFT_OUT] += 1;
            return false;
        }
        self.ib = Some(tuple);
        true
    }
}

const CONSTANTS_ASKED: usize = 0;
const CONSTANTS_LEFT_OUT: usize = 1;
const VIEWS_ASKED: usize = 2;
const VIEWS_LEFT_OUT: usize = 3;
const VB_ASKED: usize = 4;
const VB_LEFT_OUT: usize = 5;
const IB_ASKED: usize = 6;
const IB_LEFT_OUT: usize = 7;
const COUNT_LEN: usize = 8;
static COUNTS: [AtomicU64; COUNT_LEN] = [const { AtomicU64::new(0) }; COUNT_LEN];

/// The 600-frame line: called at each bind with the switch on.
pub(crate) fn report() {
    static FROM: AtomicU64 = AtomicU64::new(u64::MAX);
    let frame = crate::frame::current();
    let from = FROM.load(Relaxed);
    if from == u64::MAX {
        let _ = FROM.compare_exchange(u64::MAX, frame, Relaxed, Relaxed);
        return;
    }
    if frame < from + 600 || FROM.compare_exchange(from, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let frames = (frame - from) as f64;
    let [ca, cl, va, vl, vba, vbl, iba, ibl] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    tracing::info!(
        "root/IA state a frame over {frames:.0} frames (DARNER_ROOT_ARG_SKIP): constants set {:.0}/{:.0} ({:.0} skipped), \
         root views/tables set {:.0}/{:.0} ({:.0} skipped), VBs set {:.0}/{:.0} ({:.0} skipped), IBs set {:.0}/{:.0} ({:.0} skipped)",
        ca - cl,
        ca,
        cl,
        va - vl,
        va,
        vl,
        vba - vbl,
        vba,
        vbl,
        iba - ibl,
        iba,
        ibl
    );
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT};

    use super::*;

    fn vb(gpu: u64, size: u32, stride: u32) -> D3D12_VERTEX_BUFFER_VIEW {
        D3D12_VERTEX_BUFFER_VIEW { BufferLocation: gpu, SizeInBytes: size, StrideInBytes: stride }
    }

    fn ib(gpu: u64, size: u32, r32: bool) -> D3D12_INDEX_BUFFER_VIEW {
        D3D12_INDEX_BUFFER_VIEW {
            BufferLocation: gpu,
            SizeInBytes: size,
            Format: if r32 { DXGI_FORMAT_R32_UINT } else { DXGI_FORMAT_R16_UINT },
        }
    }

    #[test]
    fn an_argument_is_set_again_only_when_it_changed() {
        let mut held = RootArgs::default();
        assert!(held.constants(false, 0, &[1, 2, 3, 4]));
        assert!(!held.constants(false, 0, &[1, 2, 3, 4]));
        assert!(held.constants(false, 0, &[1, 2, 3, 5]));
        // A shorter set is another set (the dwords past it keep what they
        // held, but this one is not known to equal the one before).
        assert!(held.constants(false, 0, &[1, 2, 3]));
        assert!(!held.constants(false, 0, &[1, 2, 3]));
        // Another parameter has its own.
        assert!(held.constants(false, 1, &[1, 2, 3]));
        assert!(held.view(false, 2, Kind::Cbv, 0x1000));
        assert!(!held.view(false, 2, Kind::Cbv, 0x1000));
        assert!(held.view(false, 2, Kind::Cbv, 0x1100));
        assert!(held.view(false, 3, Kind::Srv, 0x1100));
        // The same value of another kind at a parameter is set.
        assert!(held.view(false, 3, Kind::Table, 0x1100));
        assert!(!held.view(false, 3, Kind::Table, 0x1100));
    }

    #[test]
    fn nothing_is_held_after_a_root_signature() {
        let mut held = RootArgs::default();
        assert!(held.constants(false, 0, &[7]));
        assert!(held.view(false, 1, Kind::Uav, 9));
        held.clear_side(false);
        assert!(held.constants(false, 0, &[7]));
        assert!(held.view(false, 1, Kind::Uav, 9));
    }

    /// A parameter a program uses for one of our views, and another program
    /// of the same root signature for the title's: the value set last is
    /// what is held, whichever set it.
    #[test]
    fn the_value_set_last_is_held_whoever_set_it() {
        let mut held = RootArgs::default();
        assert!(held.view(false, 4, Kind::Srv, 0xA000)); // the title's view
        assert!(held.view(false, 4, Kind::Srv, 0xB000)); // ours, same parameter
        assert!(held.view(false, 4, Kind::Srv, 0xA000)); // the title's again: set
    }

    #[test]
    fn overflow_params_and_large_constants_work_identically() {
        let mut held = RootArgs::default();
        for p in 0..=INLINE_CONSTS as u32 {
            assert!(held.constants(false, p, &[p, p + 1]));
            assert!(!held.constants(false, p, &[p, p + 1]));
        }
        let wide = vec![42u32; MAX_INLINE_DWORDS + 4];
        assert!(held.constants(false, 0, &wide));
        assert!(!held.constants(false, 0, &wide));
        assert!(held.constants(false, 0, &[1, 2]));
        assert!(!held.constants(false, 0, &[1, 2]));

        assert!(held.view(false, 35, Kind::Table, 0xDEAD_BEEF));
        assert!(!held.view(false, 35, Kind::Table, 0xDEAD_BEEF));
        assert!(held.view(false, 35, Kind::Table, 0xDEAD_C0DE));
    }

    #[test]
    fn vertex_buffers_deduplicates_exact_and_prefix_slots() {
        let mut held = RootArgs::default();
        let initial = [vb(0x1000, 64, 16), vb(0x2000, 128, 32), vb(0x3000, 256, 8)];
        assert!(held.vertex_buffers(&initial));
        assert!(!held.vertex_buffers(&initial));
        // Prefix reusing the exact same slot 0 and slot 1 is skipped.
        assert!(!held.vertex_buffers(&initial[..2]));

        // Changing slot 1 triggers re-emit, while slot 2 retains its cached view.
        let changed = [vb(0x1000, 64, 16), vb(0x2100, 128, 32)];
        assert!(held.vertex_buffers(&changed));
        assert!(!held.vertex_buffers(&[vb(0x1000, 64, 16), vb(0x2100, 128, 32), vb(0x3000, 256, 8)]));

        held.clear_vb();
        assert!(held.vertex_buffers(&initial));
    }

    #[test]
    fn index_buffer_deduplicates_and_survives_clear_roots() {
        let mut held = RootArgs::default();
        let view16 = ib(0x8000, 512, false);
        let view32 = ib(0x8000, 512, true);
        assert!(held.vertex_buffers(&[vb(0x1000, 64, 16)]));
        assert!(held.index_buffer(&view16));
        assert!(!held.index_buffer(&view16));
        assert!(held.index_buffer(&view32));
        assert!(!held.index_buffer(&view32));

        // Root signature change invalidates roots, NOT IA VB/IB bindings.
        held.clear_side(false);
        assert!(!held.vertex_buffers(&[vb(0x1000, 64, 16)]));
        assert!(!held.index_buffer(&view32));

        held.clear_all();
        assert!(held.vertex_buffers(&[vb(0x1000, 64, 16)]));
        assert!(held.index_buffer(&view32));
    }

    #[test]
    fn graphics_and_compute_sides_are_independent() {
        let mut held = RootArgs::default();
        assert!(held.constants(false, 0, &[1, 2]));
        assert!(held.view(false, 1, Kind::Srv, 0x1000));
        assert!(held.constants(true, 0, &[3, 4]));
        assert!(held.view(true, 1, Kind::Uav, 0x2000));
        assert!(held.vertex_buffers(&[vb(0x5000, 64, 16)]));
        assert!(held.index_buffer(&ib(0x6000, 128, true)));

        // Deduplicates on both sides independently.
        assert!(!held.constants(false, 0, &[1, 2]));
        assert!(!held.view(false, 1, Kind::Srv, 0x1000));
        assert!(!held.constants(true, 0, &[3, 4]));
        assert!(!held.view(true, 1, Kind::Uav, 0x2000));

        // Clearing compute (e.g. indirect clamp / SetComputeRootSignature)
        // preserves graphics roots and VB/IB.
        held.clear_side(true);
        assert!(!held.constants(false, 0, &[1, 2]));
        assert!(!held.view(false, 1, Kind::Srv, 0x1000));
        assert!(!held.vertex_buffers(&[vb(0x5000, 64, 16)]));
        assert!(!held.index_buffer(&ib(0x6000, 128, true)));
        assert!(held.constants(true, 0, &[3, 4]));
        assert!(held.view(true, 1, Kind::Uav, 0x2000));

        // Clearing graphics preserves compute roots and VB/IB.
        held.clear_side(false);
        assert!(!held.constants(true, 0, &[3, 4]));
        assert!(!held.view(true, 1, Kind::Uav, 0x2000));
        assert!(!held.vertex_buffers(&[vb(0x5000, 64, 16)]));
        assert!(!held.index_buffer(&ib(0x6000, 128, true)));
        assert!(held.constants(false, 0, &[1, 2]));
        assert!(held.view(false, 1, Kind::Srv, 0x1000));

        // Clearing all invalidates both sides plus VB and IB.
        held.clear_all();
        assert!(held.constants(false, 0, &[1, 2]));
        assert!(held.view(false, 1, Kind::Srv, 0x1000));
        assert!(held.constants(true, 0, &[3, 4]));
        assert!(held.view(true, 1, Kind::Uav, 0x2000));
        assert!(held.vertex_buffers(&[vb(0x5000, 64, 16)]));
        assert!(held.index_buffer(&ib(0x6000, 128, true)));
    }
}
