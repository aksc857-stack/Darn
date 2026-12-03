//! Count binding-layout changes before changing the user-data transport.
//! December 2026 Nsight traces showed frontend waits around small mesh draws,
//! but did not establish root signatures as their cause. This CPU-only census
//! observes the existing title-pipeline setters; it issues no GPU commands.
//! `DARNER_ROOT_PROFILE=1` samples 256 frames starting at
//! `DARNER_ROOT_PROFILE_FRAME` (default 0), then reports once. Normal launches
//! neither retain objects nor take the census mutex. At most 4096 root objects
//! and each kind of exact layout are retained; omissions are reported.
//!
//! A second, hypothetical key substitutes a root CBV only for each generated
//! user-data constant block. All parameter positions, visibility, other views,
//! ranges, flags and static samplers stay in the key. Equal hypothetical keys
//! identify transitions differing only in the user-data word count; they are
//! NOT evidence of GPU time saved or permission to use the changed layout.
//! Root constants generally provide faster access than CBVs on NVIDIA:
//! https://developer.nvidia.com/blog/advanced-api-performance-descriptors/
//! Reports count binding attempts, including ones that may later fail. Helper
//! pipelines outside draw::State::bind are not included; a reset observed there
//! remains a reset, never a supposedly avoidable signature change.

use super::host::root_layout_key;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use darner_shader::emit::USER_DATA_SPACE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

const LIMIT: usize = 4096;
const FRAMES: u64 = 256;

fn on() -> bool { crate::asked_for!("DARNER_ROOT_PROFILE") }
fn first() -> u64 {
    static FIRST: OnceLock<u64> = OnceLock::new();
    *FIRST.get_or_init(|| std::env::var("DARNER_ROOT_PROFILE_FRAME").ok()
        .and_then(|s| s.parse::<u64>().ok()).unwrap_or(0).min(u64::MAX - FRAMES))
}

/// Copies descriptions, never alters those used to create the real signature.
fn cbv_model(params: &[D3D12_ROOT_PARAMETER1]) -> Vec<D3D12_ROOT_PARAMETER1> {
    params.iter().map(|p| {
        let mut q = *p;
        if p.ParameterType == D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS {
            // SAFETY: the parameter tag selects Constants.
            let c = unsafe { p.Anonymous.Constants };
            if c.ShaderRegister == 0 && c.RegisterSpace == USER_DATA_SPACE {
                q.ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
                q.Anonymous = D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: c.ShaderRegister, RegisterSpace: c.RegisterSpace,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                } };
            }
        }
        q
    }).collect()
}

#[derive(Clone, Copy)]
struct Layout { exact: usize, model: usize }
struct Entry { layout: Layout, _root: ID3D12RootSignature, _device: ID3D12Device }
// SAFETY: retained D3D12 objects are free-threaded. Access to the census is
// serialised; retaining objects prevents raw pointer reuse during the sample.
unsafe impl Send for Entry {}

#[derive(Default)]
struct Counts {
    binds: u64, retained: u64, reset: u64, changed: u64, unknown: u64,
    same_layout: u64, count_only: u64,
    exact: HashSet<usize>, model: HashSet<usize>,
}
impl Counts {
    fn add(&mut self, before: usize, after: usize, old: Option<Layout>, new: Option<Layout>) {
        self.binds += 1;
        if let Some(new) = new { self.exact.insert(new.exact); self.model.insert(new.model); }
        if before == after { self.retained += 1; return; }
        if before == 0 { self.reset += 1; return; }
        self.changed += 1;
        match (old, new) {
            (Some(a), Some(b)) if a.exact == b.exact => self.same_layout += 1,
            (Some(a), Some(b)) if a.model == b.model => self.count_only += 1,
            (Some(_), Some(_)) => {},
            _ => self.unknown += 1,
        }
    }
}

#[derive(Default)]
struct Census {
    entries: HashMap<usize, Entry>,
    exact: HashMap<Box<[u32]>, usize>, model: HashMap<Box<[u32]>, usize>,
    omitted: u64, counts: [Counts; 3], reported: bool,
}
static CENSUS: OnceLock<Mutex<Census>> = OnceLock::new();
fn census() -> &'static Mutex<Census> { CENSUS.get_or_init(|| Mutex::new(Census::default())) }

fn intern(map: &mut HashMap<Box<[u32]>, usize>, key: Box<[u32]>) -> Option<usize> {
    if let Some(id) = map.get(&key) { return Some(*id); }
    if map.len() == LIMIT { return None; }
    let id = map.len();
    map.insert(key, id);
    Some(id)
}

pub(super) fn register(device: &ID3D12Device, root: &ID3D12RootSignature,
    params: &[D3D12_ROOT_PARAMETER1], samplers: &[D3D12_STATIC_SAMPLER_DESC], compute: bool) {
    if !on() { return; }
    let mut c = census().lock().unwrap_or_else(|e| e.into_inner());
    let raw = root.as_raw() as usize;
    if c.reported || c.entries.contains_key(&raw) { return; }
    if c.entries.len() == LIMIT || params.len() > 64 || samplers.len() > 256 {
        c.omitted += 1; return;
    }
    let flags = if compute { D3D12_ROOT_SIGNATURE_FLAG_NONE }
        else { D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT }
        | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED;
    let identity = device.as_raw() as usize as u64;
    let Some(exact) = root_layout_key(identity, flags, params, samplers) else { c.omitted += 1; return };
    let Some(model) = root_layout_key(identity, flags, &cbv_model(params), samplers) else { c.omitted += 1; return };
    let exact = intern(&mut c.exact, exact.into_boxed_slice());
    let model = intern(&mut c.model, model.into_boxed_slice());
    if let (Some(exact), Some(model)) = (exact, model) {
        c.entries.insert(raw, Entry { layout: Layout { exact, model }, _root: root.clone(), _device: device.clone() });
    } else { c.omitted += 1; }
}

pub(crate) fn bind(compute: bool, mesh: bool, before: usize, after: usize) {
    if !on() { return; }
    let frame = crate::frame::current();
    if !(first()..first() + FRAMES).contains(&frame) { return; }
    let mut c = census().lock().unwrap_or_else(|e| e.into_inner());
    let old = c.entries.get(&before).map(|e| e.layout);
    let new = c.entries.get(&after).map(|e| e.layout);
    let kind = if compute { 0 } else if mesh { 1 } else { 2 };
    c.counts[kind].add(before, after, old, new);
}

pub(crate) fn frame(frame: u64) {
    if !on() || frame < first() + FRAMES { return; }
    let rows = {
        let mut c = census().lock().unwrap_or_else(|e| e.into_inner());
        if c.reported { return; }
        c.reported = true;
        tracing::info!(first = first(), frames = FRAMES, objects = c.entries.len(),
            layouts = c.exact.len(), model_layouts = c.model.len(), omitted = c.omitted,
            "root binding census inventory (CPU observations; no GPU timing)");
        std::mem::take(&mut c.counts)
    };
    for (kind, n) in ["compute", "mesh", "vertex"].into_iter().zip(rows) {
        tracing::info!(kind, first = first(), frames = FRAMES, binds = n.binds,
            retained = n.retained, reset = n.reset, changed = n.changed, unknown = n.unknown,
            same_layout = n.same_layout, count_only = n.count_only,
            active_layouts = n.exact.len(), model_active_layouts = n.model.len(),
            "root binding census (title binding attempts; model is hypothetical)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn constant(n: u32, space: u32) -> D3D12_ROOT_PARAMETER1 {
        D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0, RegisterSpace: space, Num32BitValues: n,
            } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL }
    }
    fn key(params: &[D3D12_ROOT_PARAMETER1], samplers: &[D3D12_STATIC_SAMPLER_DESC]) -> Box<[u32]> {
        root_layout_key(42, D3D12_ROOT_SIGNATURE_FLAG_NONE, params, samplers).unwrap().into_boxed_slice()
    }
    #[test]
    fn model_merges_only_user_word_counts_and_preserves_other_layout_fields() {
        let a = [constant(4, USER_DATA_SPACE), constant(2, USER_DATA_SPACE + 1)];
        let mut b = [constant(12, USER_DATA_SPACE), constant(2, USER_DATA_SPACE + 1)];
        assert_ne!(key(&a, &[]), key(&b, &[]));
        assert_eq!(key(&cbv_model(&a), &[]), key(&cbv_model(&b), &[]));
        b[1] = constant(3, USER_DATA_SPACE + 1);
        assert_ne!(key(&cbv_model(&a), &[]), key(&cbv_model(&b), &[]));
        b = a;
        b[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_VERTEX;
        assert_ne!(key(&cbv_model(&a), &[]), key(&cbv_model(&b), &[]));
        let mut sampler = D3D12_STATIC_SAMPLER_DESC::default();
        let old = key(&cbv_model(&a), &[sampler]);
        sampler.MaxAnisotropy = 8;
        assert_ne!(old, key(&cbv_model(&a), &[sampler]));
        assert_eq!(key(&a, &[]), key(&[constant(4, USER_DATA_SPACE), constant(2, USER_DATA_SPACE + 1)], &[]));
    }
    #[test]
    fn counts_keep_resets_unknowns_and_existing_cache_hits_separate() {
        let a = Some(Layout { exact: 1, model: 7 });
        let b = Some(Layout { exact: 2, model: 7 });
        let mut c = Counts::default();
        c.add(0, 10, None, a); c.add(10, 10, a, a);
        c.add(10, 20, a, b); c.add(20, 30, b, b); c.add(30, 40, b, None);
        assert_eq!((c.binds, c.retained, c.reset, c.changed), (5, 1, 1, 3));
        assert_eq!((c.same_layout, c.count_only, c.unknown), (1, 1, 1));
        assert_eq!((c.exact.len(), c.model.len()), (2, 1));
    }
    #[test]
    fn census_layout_storage_is_bounded_without_losing_existing_ids() {
        let mut map = HashMap::new();
        for n in 0..LIMIT { assert_eq!(intern(&mut map, vec![n as u32].into_boxed_slice()), Some(n)); }
        assert_eq!(intern(&mut map, vec![LIMIT as u32].into_boxed_slice()), None);
        assert_eq!(intern(&mut map, vec![0].into_boxed_slice()), Some(0));
        assert_eq!(map.len(), LIMIT);
    }
}
