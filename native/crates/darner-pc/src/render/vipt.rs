//! Private, opt-in near-scene diagnostic. noasden/VIPT v0.3.4 (GPL-3.0,
//! 4d0d78e00983d2db87663c92fe5574123bb2f235), full_pt.rs:491-501 and
//! full_pt/trace.hlsl:251-262. No pass suppression, material or history path.
//! Build darner-native with --features darner-pc/vipt-probe and set
//! DARNER_VIPT_PROBE=1 for the experiment. Remove the switch with the experiment.
use super::*;
use crate::render::{desc::Stage, plan::TableStructure, rays, sheet};

pub(super) const TRACE: u64 = 0xf22a_76fc_b967_ee59;
const PROGRAM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt.dxil"));
const RAYS: usize = 64;
type Results = [[u32; 4]; RAYS];
const BYTES: u64 = size_of::<Results>() as u64;

// f22a76fcb967ee59.compute.views: t248/t249/t250 in space1 are dword
// 8/24/48 of table 1. darner-pack/ours.rs converts to 32-byte entries.
// Only take the two near addresses the recorder actually bound for this dispatch.
pub(super) fn near(views: &[TableStructure], set: &Set, empty: u64, instances: impl Fn(u64) -> Option<u32>) -> Option<([u64; 2], [u32; 2])> {
    let [a, b, far] = views else { return None };
    if [a, b, far].map(|s| (s.register, s.slot, s.entry)) != [(248, 1, 1), (249, 1, 3), (250, 1, 6)] {
        return None;
    }
    let bound = |param: u32| {
        let address = *set.values.get(param as usize)?;
        (set.valid & (1 << param) != 0 && address != 0 && address != empty && address % 256 == 0).then_some(address)
    };
    let pair = [bound(a.param)?, bound(b.param)?];
    if pair[0] == pair[1] {
        return None;
    }
    let counts = [instances(pair[0])?, instances(pair[1])?];
    (!counts.contains(&0)).then_some((pair, counts))
}

#[derive(Clone, Copy)]
struct Picture {
    depth: u32,
    size: [u32; 2],
    surfaces: [u32; 3],
}

#[derive(Default)]
struct Inputs {
    frame: u64,
    picture: Option<Picture>,
    camera: Option<(u32, rr::View)>,
    recorded: bool,
    reported: bool,
}

impl Inputs {
    fn at(&mut self, frame: u64) -> Option<&mut Self> {
        if frame < self.frame {
            return None;
        }
        if frame != self.frame {
            // Different lists can be recorded in either order. Never delay the
            // trace or keep GPU addresses while waiting for the camera.
            if self.recorded {
                self.report_inputs();
            }
            *self = Self { frame, ..Default::default() };
        }
        Some(self)
    }

    fn report_inputs(&self) {
        let frame = self.frame;
        if let Some(Picture { depth, size: [w, h], surfaces }) = self.picture
            && let Some((id, view)) = self.camera
            && id == depth
            && w != 0
            && h != 0
        {
            tracing::info!(
                "VIPT probe: inputs frame={frame} size={w}x{h} depth={depth} surfaces={surfaces:?} projection={:.3},{:.3}",
                view.projection[0][0],
                view.projection[1][1]
            );
        } else if frame % 60 == 0 {
            tracing::info!(
                "VIPT probe: incomplete frame={frame} depth={:?} camera={:?}",
                self.picture.map(|p| p.depth),
                self.camera.map(|c| c.0)
            );
        }
    }

    fn trace(&mut self, frame: u64) -> Option<&mut Self> {
        self.at(frame).filter(|input| !input.recorded)
    }
}

#[derive(Default)]
pub(super) struct Probe {
    inputs: Mutex<Inputs>,
    // Per renderer. No old device, camera, bindings or resources survive reset.
    pass: std::sync::OnceLock<Option<Arc<Pass>>>,
}

impl Probe {
    pub(super) fn enabled() -> Option<Box<Self>> {
        #[cfg(feature = "vipt")]
        if super::lighting::requested() {
            return None;
        }
        (std::env::var_os("DARNER_VIPT_PROBE").as_deref() == Some(std::ffi::OsStr::new("1"))).then(|| {
            tracing::info!("VIPT probe: enabled, waiting for screen probes");
            Box::default()
        })
    }

    fn inputs(&self) -> std::sync::MutexGuard<'_, Inputs> {
        self.inputs.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn targets(&self, formats: &[u32], bound: &[Bound], frame: u64) {
        if formats != rr::SURFACES || bound.len() < 7 {
            return;
        }
        let depth = &bound[6].tex;
        let size = |t: &Tex| [t.title.width as u32, t.title.height];
        if depth.depth()
            && bound[..6].iter().all(|b| size(&b.tex) == size(depth))
            && let Some(input) = self.inputs().at(frame)
        {
            input.picture = Some(Picture {
                depth: depth.id,
                size: size(depth),
                surfaces: [0, 1, 2].map(|i| bound[i].tex.id),
            });
        }
    }
}

impl Recorder {
    /// # Safety
    /// Immediately after a draw or dispatch, as in tell_of_rays. Never populate RR's own history.
    pub(super) unsafe fn probe_camera(&mut self, pipe: Pipe) {
        let entry = match self.hashes() {
            [None, Some(v), Some(p)] if [v, p] == rr::MOVED || [p, v] == rr::MOVED => 1,
            [Some(c), ..] if rr::TRACED.contains(&c) => 18,
            [Some(rr::FILTERED_GROUPS), ..] => 11,
            _ => return,
        };
        let r = self.shared();
        let Some(probe) = &r.probe else { return };
        let frame = r.space.frames();
        // SAFETY: the same constants and lifetime as Recorder::tell_of_rays.
        let Some(Says::Constant { address, size }) = (unsafe { self.says(pipe, 1, entry) }) else {
            return;
        };
        let depth = if pipe == Pipe::Graphics {
            self.bound_depth()
        } else {
            // SAFETY: the last dispatch's depth SRV from the same table as in RR.
            let Some(Says::Shader { resource, .. }) = (unsafe { self.says(pipe, rr::DEPTH.0, rr::DEPTH.1) }) else {
                return;
            };
            r.textures.get(resource.object)
        };
        let Some(depth) = depth else { return };
        let mut bytes = [0; rr::VIEW];
        // SAFETY: read checks backing, and the destination has exactly VIEW bytes.
        if size as usize >= rr::VIEW
            && unsafe { r.space.read(r.space.title_address(address), bytes.as_mut_ptr(), rr::VIEW as u64) }
            && let Some(view) = rr::View::of(&bytes)
            && let Some(input) = probe.inputs().at(frame)
        {
            input.camera = Some((depth.id, view));
        }
    }

    pub(super) fn probe_trace(&mut self, probe: &Probe, list: &ID3D12GraphicsCommandList7, plan: &Plan) {
        let r = self.shared();
        if !r.rays.on() {
            return;
        }
        let [stage] = &plan.stages[..] else { return };
        if stage.stage != Stage::Compute {
            return;
        }
        let frame = r.space.frames();
        let mut inputs = probe.inputs();
        let Some(input) = inputs.trace(frame) else { return };
        let scenes = near(&stage.structures, &self.sets[1], r.rays.nothing, |address| {
            Some(r.rays.at(address)?.1?.instances)
        });
        let Some((addresses, counts)) = scenes else {
            if !input.reported && frame % 60 == 0 {
                tracing::info!("VIPT probe: skipped frame={frame} missing near TLAS or bindings");
                input.reported = true;
            }
            return;
        };
        let Some(pass) = probe.pass.get_or_init(|| match Pass::new(&r.device) {
            Ok(pass) => Some(Arc::new(pass)),
            Err(e) => {
                tracing::warn!("VIPT probe: disabled: {e}");
                None
            }
        }) else {
            return;
        };
        // One owner in the pool. The only other reference can be a list's
        // pending sample. Acquisitions are serialized by the inputs lock.
        let Some(slot) = pass.slots.iter().find(|s| Arc::strong_count(s) == 1) else {
            return;
        };
        let Some(open) = &self.open else { return };
        let sample = Sample {
            _pass: pass.clone(),
            slot: slot.clone(),
            frame,
            counts,
        };
        if !r.lists.retain_probe(open.number, sample) {
            return;
        }
        input.recorded = true;
        drop(inputs);
        pass.record(list, slot, [frame as u32, (frame >> 32) as u32], addresses);
        // As for estimate::forget_state, invalidate cached PSO and compute arguments.
        self.state = 0;
        self.sets[1].anew(0);
    }
}

struct Slot {
    output: ID3D12Resource,
    readback: ID3D12Resource,
}

struct Pass {
    signature: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    slots: Vec<Arc<Slot>>,
}

impl Pass {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        // SAFETY: the root signature is embedded in this private shader.
        let (signature, pipeline) = unsafe {
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, PROGRAM).map_err(err("VIPT signature"))?;
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: PROGRAM.as_ptr().cast(),
                    BytecodeLength: PROGRAM.len(),
                },
                ..Default::default()
            };
            let result = device.CreateComputePipelineState(&desc);
            std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
            (signature, result.map_err(err("VIPT pipeline"))?)
        };
        let mut slots = Vec::new();
        for _ in 0..4 {
            slots.push(Arc::new(Slot {
                output: rays::own_buffer(device, BYTES)?,
                readback: sheet::buffer(device, BYTES, D3D12_HEAP_TYPE_READBACK)?,
            }));
        }
        Ok(Self { signature, pipeline, slots })
    }

    fn record(&self, list: &ID3D12GraphicsCommandList7, slot: &Slot, words: [u32; 2], addresses: [u64; 2]) {
        // SAFETY: the stock dispatch just read both TLAS on this list. No
        // changes to heap or to the engine's resources. The list retains the
        // PSO and this exclusive slot through its own completion fence.
        unsafe {
            list.SetComputeRootSignature(&self.signature);
            list.SetPipelineState(&self.pipeline);
            list.SetComputeRoot32BitConstants(0, 2, words.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, addresses[0]);
            list.SetComputeRootShaderResourceView(2, addresses[1]);
            list.SetComputeRootUnorderedAccessView(3, slot.output.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);

            // Enhanced-barrier buffer, fully overwritten once per submission.
            // Next use is after fence completion, never in the same execution.
            let mut barrier = D3D12_BUFFER_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                SyncAfter: D3D12_BARRIER_SYNC_COPY,
                AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                pResource: std::mem::ManuallyDrop::new(Some(slot.output.clone())),
                Offset: 0,
                Size: u64::MAX,
            };
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &barrier },
            }]);
            std::mem::ManuallyDrop::drop(&mut barrier.pResource);
            list.CopyBufferRegion(&slot.readback, 0, &slot.output, 0, BYTES);
        }
    }
}

pub(crate) struct Sample {
    _pass: Arc<Pass>,
    slot: Arc<Slot>,
    frame: u64,
    counts: [u32; 2],
}

fn hits(frame: u64, results: &Results) -> Option<[usize; 2]> {
    let mut hits = [0; 2];
    for &[lo, hi, a, b] in results {
        if u64::from(lo) | (u64::from(hi) << 32) != frame {
            return None;
        }
        for (sum, t) in hits.iter_mut().zip([a, b].map(f32::from_bits)) {
            if t != 0.0 {
                if !(0.05..=250.0).contains(&t) {
                    return None;
                }
                *sum += 1;
            }
        }
    }
    Some(hits)
}

impl Sample {
    pub(crate) fn landed(self) {
        let back = &self.slot.readback;
        let mut p = std::ptr::null_mut();
        let frame = self.frame;
        // SAFETY: called only for a completed list. Read exactly BYTES, writing
        // nothing, and do not release the slot until after Unmap.
        let result = unsafe {
            if let Err(e) = back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: BYTES as usize }), Some(&mut p)) {
                tracing::warn!("VIPT probe: map frame={frame} failed: {e}");
                return;
            }
            let result = p.cast::<Results>().as_ref().and_then(|values| hits(frame, values));
            back.Unmap(0, Some(&D3D12_RANGE::default()));
            result
        };
        let Some([a, b]) = result else {
            tracing::warn!("VIPT probe: invalid GPU results frame={frame}");
            return;
        };
        tracing::info!(
            "VIPT probe: verified frame={frame} instances={:?} hits={a},{b} misses={},{}",
            self.counts,
            RAYS - a,
            RAYS - b
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_two_distinct_built_near_scenes_from_the_current_set() {
        let view = |entry, register| TableStructure {
            register,
            slot: 1,
            entry,
            param: entry + 1,
            places: None,
        };
        let mut views = [view(1, 248), view(3, 249), view(6, 250)];
        let mut set = Set::default();
        set.values[2] = 256;
        set.values[4] = 512;
        set.values[7] = 768;
        set.valid = 1 << 2 | 1 << 4 | 1 << 7;
        let built = |address| Some((address / 256u64) as u32);
        assert_eq!(near(&views, &set, 0, built), Some(([256, 512], [1, 2])));
        assert_eq!(near(&views[..1], &set, 0, built), None);
        assert_eq!(near(&views, &set, 512, built), None);
        assert_eq!(near(&views, &set, 0, |a| (a == 256).then_some(1)), None);
        assert_eq!(near(&views, &set, 0, |_| Some(0)), None);
        views.swap(0, 1);
        assert_eq!(near(&views, &set, 0, built), None);
        views.swap(0, 1);
        views[1].register = 248;
        assert_eq!(near(&views, &set, 0, built), None);
        views[1].register = 249;
        for address in [0, 256, 513] {
            set.values[4] = address;
            assert_eq!(near(&views, &set, 0, built), None);
        }
        set.values[4] = 512;
        set.anew(1);
        assert_eq!(near(&views, &set, 0, built), None);
    }

    #[test]
    fn no_replay_or_carry_over_after_a_frame_change() {
        let mut inputs = Inputs::default();
        let now = inputs.at(45).unwrap();
        now.picture = Some(Picture {
            depth: 1,
            size: [720, 480],
            surfaces: [2, 3, 4],
        });
        assert!(now.camera.is_none());
        now.recorded = true;
        assert!(inputs.trace(45).is_none());
        assert!(inputs.at(45).unwrap().picture.is_some());
        assert!(inputs.at(46).unwrap().picture.is_none());
        assert!(inputs.at(45).is_none());
    }

    #[test]
    fn every_lane_returns_the_full_frame_id_and_a_valid_distance_or_miss() {
        let frame = 1u64 << 32 | 7;
        let mut data = [[7, 1, 0, 0]; RAYS];
        data[0][2] = 1f32.to_bits();
        data[1][3] = 2f32.to_bits();
        data[2][3] = 3f32.to_bits();
        assert_eq!(hits(frame, &data), Some([1, 2]));
        data[63][1] = 0;
        assert_eq!(hits(frame, &data), None);
        data[63][1] = 1;
        for value in [f32::NAN, f32::INFINITY, -1.0, 251.0] {
            data[63][3] = value.to_bits();
            assert_eq!(hits(frame, &data), None);
        }
    }
}
