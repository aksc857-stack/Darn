//! Indirect records with bounded heap indices and user words of their own.
//! Constants are appended to the existing clamp's CPU job table; that GPU
//! pass copies them beside the GPU-produced, still-budgeted arguments. No
//! argument readback or extra packing pass is needed. Fixed root bindings
//! are compared exactly after preparation; a differing one ends the run.
//!
//! The held execution owns its last binding snapshot. It restores that state
//! before execution and restores constants afterwards: ExecuteIndirect resets
//! signature-written constants to zero (Microsoft, Indirect Drawing).
//! https://learn.microsoft.com/en-us/windows/win32/direct3d12/indirect-drawing
//! This is source-level recording only, with no native command interception.
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;

mod census;

pub(crate) fn on() -> bool { crate::asked_for!("DARNER_INDIRECT_ROOTS") }

#[derive(Clone, Copy, Debug)]
enum Param { Words { at: usize, n: usize }, Table, Cbv, Srv, Uav }

struct Layout { params: Vec<Param>, words: usize, mask: u64, pixel_words: u64 }

impl Layout {
    fn new(params: &[D3D12_ROOT_PARAMETER1]) -> Option<Self> {
        if params.is_empty() || params.len() > 64 { return None; }
        let mut words = 0usize;
        let mut pixel_words = 0u64;
        let mut out = Vec::with_capacity(params.len());
        for p in params {
            out.push(match p.ParameterType {
                D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => {
                    // SAFETY: the pipeline builder supplied this union's tag.
                    let n = unsafe { p.Anonymous.Constants.Num32BitValues } as usize;
                    let at = words;
                    words = words.checked_add(n)?;
                    if n == 0 || words > super::batch::ROOT_WORDS as usize { return None; }
                    if matches!(p.ShaderVisibility, D3D12_SHADER_VISIBILITY_ALL | D3D12_SHADER_VISIBILITY_PIXEL) {
                        for word in at..words { pixel_words |= 1u64 << word; }
                    }
                    Param::Words { at, n }
                }
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => Param::Table,
                D3D12_ROOT_PARAMETER_TYPE_CBV => Param::Cbv,
                D3D12_ROOT_PARAMETER_TYPE_SRV => Param::Srv,
                D3D12_ROOT_PARAMETER_TYPE_UAV => Param::Uav,
                _ => return None,
            });
        }
        if words == 0 { return None; }
        let mask = if out.len() == 64 { u64::MAX } else { (1u64 << out.len()) - 1 };
        Some(Self { params: out, words, mask, pixel_words })
    }
}

pub(crate) struct Plans {
    layout: Option<Arc<Layout>>,
    made: [OnceLock<Option<Arc<Plan>>>; 4],
}

impl Plans {
    pub(crate) fn new(params: &[D3D12_ROOT_PARAMETER1]) -> Self {
        Self { layout: Layout::new(params).map(Arc::new), made: std::array::from_fn(|_| OnceLock::new()) }
    }

    pub(crate) fn get(&self, p: &crate::pipeline::host::HostPipeline, kind: u32) -> Option<Arc<Plan>> {
        let i = match kind { 0..=2 => kind as usize, 10 => 3, _ => return None };
        self.made[i].get_or_init(|| {
            let layout = self.layout.clone()?;
            let mut args = Vec::new();
            for (param, value) in layout.params.iter().enumerate() {
                if let Param::Words { n, .. } = *value {
                    args.push(D3D12_INDIRECT_ARGUMENT_DESC {
                        Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
                        Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 { Constant: D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                            RootParameterIndex: param as u32, DestOffsetIn32BitValues: 0, Num32BitValuesToSet: n as u32,
                        } },
                    });
                }
            }
            args.push(D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32), ..Default::default() });
            let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: super::batch::ROOT_SLOT,
                NumArgumentDescs: args.len() as u32, pArgumentDescs: args.as_ptr(), NodeMask: 0 };
            let mut signature: Option<ID3D12CommandSignature> = None;
            // SAFETY: descriptions are live; parameter ranges come from this root signature.
            if let Err(e) = unsafe { crate::host::host()?.device.CreateCommandSignature(&desc, &p.root, &mut signature) } {
                tracing::warn!(error = %e, "root-record signature refused; individual indirect executions remain available");
                return None;
            }
            let single = crate::draw::host_signature(kind, super::min_stride(kind)?)?.clone();
            let pixel = p.stages.iter().any(|s| s.translated().host.stage == darner_shader::HwStage::Ps);
            Some(Arc::new(Plan { identity:p.identity.clone(), layout, signature: signature?, single, root: p.root.clone(), pso: p.pso.clone(), kind, pixel, fusion: p.mesh_fusion.clone() }))
        }).clone()
    }
}

pub(crate) struct Plan {
    identity: Arc<()>,
    layout: Arc<Layout>,
    pub(crate) signature: ID3D12CommandSignature,
    single: ID3D12CommandSignature,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    pub(crate) kind: u32,
    pixel: bool,
    fusion: Option<Arc<crate::pipeline::host::fusion::Pipeline>>,
}

impl Plan {
    pub(crate) fn words(&self) -> u32 { self.layout.words as u32 }
    pub(crate) fn single(&self) -> &ID3D12CommandSignature { &self.single }
    pub(crate) fn matches(&self, p: &crate::pipeline::host::HostPipeline) -> bool {
        Arc::ptr_eq(&self.identity,&p.identity) && self.root.as_raw() == p.root.as_raw() && self.pso.as_raw() == p.pso.as_raw()
    }
}

pub(crate) enum Arg<'a> { Words(&'a [u32]), Table(u64), Cbv(u64), Srv(u64), Uav(u64) }

/// The actual values bound, not title addresses or guesses from rebind counts.
pub(crate) struct Snapshot {
    pub(crate) plan: Arc<Plan>,
    pub(crate) other_rebinds: u64,
    pub(crate) ia_rebinds: u64,
    pub(crate) pipeline_rebinds: u64,
    pub(crate) heaps: [(usize,u64);2],
    words: [u32; 64],
    fixed: [u64; 64],
    seen: u64,
    valid: bool,
    pixel_sequence: census::Sequence,
    fusion_job: Option<super::fusion::Ticket>,
}

impl Snapshot {
    pub(crate) fn new(plan: Arc<Plan>) -> Self {
        Self { plan, other_rebinds: 0, ia_rebinds: 0, pipeline_rebinds: 0, heaps: [(0,0);2], words: [0; 64], fixed: [0; 64], seen: 0, valid: true, pixel_sequence: census::Sequence::new(), fusion_job: None }
    }

    pub(crate) fn compute(&self) -> bool { self.plan.kind == 2 }
    pub(crate) fn invalidate(&mut self) { self.valid = false; }

    pub(crate) fn set(&mut self, param: u32, arg: &Arg<'_>) {
        let i = param as usize;
        let Some(expected) = self.plan.layout.params.get(i) else { self.valid = false; return; };
        match (*expected, arg) {
            (Param::Words { at, n }, Arg::Words(values)) if values.len() == n => self.words[at..at + n].copy_from_slice(values),
            (Param::Table, Arg::Table(v)) | (Param::Cbv, Arg::Cbv(v)) |
            (Param::Srv, Arg::Srv(v)) | (Param::Uav, Arg::Uav(v)) => self.fixed[i] = *v,
            _ => { self.valid = false; return; }
        }
        self.seen |= 1u64 << i;
    }

    pub(crate) fn complete(&self) -> bool { self.valid && self.seen == self.plan.layout.mask }
    pub(crate) fn fill(&mut self, job: super::batch::RootJob) -> bool {
        if !self.complete() || !job.fill(&self.words[..self.plan.layout.words]) { return false; }
        self.fusion_job = job.fusion;
        true
    }

    pub(crate) fn same_fixed(&self, other: &Self) -> bool {
        self.heaps==other.heaps && Arc::ptr_eq(&self.plan.identity,&other.plan.identity)
            && self.plan.kind == other.plan.kind && self.plan.root.as_raw() == other.plan.root.as_raw()
            && self.plan.pso.as_raw() == other.plan.pso.as_raw() && self.fixed == other.fixed
    }

    /// Observe only after the existing boundary and fixed-binding checks pass.
    /// Carry whole-group and contiguous-run state into the last snapshot.
    pub(crate) fn observe_join(&mut self, before: &Self) {
        if census::on() && self.plan.kind == 10 {
            let mask = if self.plan.pixel { self.plan.layout.pixel_words } else { 0 };
            self.pixel_sequence = before.pixel_sequence.continued(
                census::same_words(mask, &before.words, &self.words));
        }
    }

    fn apply(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: held pipeline/root objects and list-owned resources/descriptors.
        unsafe {
            list.SetPipelineState(&self.plan.pso);
            if self.compute() { list.SetComputeRootSignature(&self.plan.root); }
            else { list.SetGraphicsRootSignature(&self.plan.root); }
            for (i, param) in self.plan.layout.params.iter().enumerate() {
                let arg = match *param {
                    Param::Words { at, n } => Arg::Words(&self.words[at..at + n]),
                    Param::Table => Arg::Table(self.fixed[i]), Param::Cbv => Arg::Cbv(self.fixed[i]),
                    Param::Srv => Arg::Srv(self.fixed[i]), Param::Uav => Arg::Uav(self.fixed[i]),
                };
                set_native(list, self.compute(), i as u32, &arg);
            }
            if let Some(fused)=&self.plan.fusion {fused.ordinary(list);}
        }
    }

    pub(crate) fn record(&self, owner: &crate::host::HostList, run: &super::merge::Run, buffer: &ID3D12Resource) {
        let execute=super::fusion::execute();
        let timed=if self.plan.kind==10 && super::fusion::on() {
            crate::cardmeter::begin_fusion(&owner.list,if execute {
                crate::cardmeter::Own::FusionEnabled
            } else { crate::cardmeter::Own::FusionDisabled })
        } else {crate::cardmeter::Span::NONE};
        self.record_inner(owner,run,buffer,execute);
        crate::cardmeter::end(&owner.list,timed);
    }

    fn record_inner(&self, owner: &crate::host::HostList, run: &super::merge::Run, buffer: &ID3D12Resource, execute: bool) {
        // Root-bearing signatures belong to the pipeline's Plan, not the
        // process-wide cache of plain signatures. Retain one even if the title
        // releases its pipeline and this final held snapshot before submission.
        if run.records > 1 { owner.keep_command_signature(&self.plan.signature); }
        let list = &owner.list;
        if self.plan.kind == 10 { census::recorded(run.records, self.plan.pixel, self.pixel_sequence); }
        if self.record_fused(list, run, buffer, execute) { return; }
        self.apply(list);
        let (signature, at) = if run.records == 1 {
            COUNTS[2].fetch_add(1, Relaxed);
            (&self.plan.single, run.at + u64::from(self.plan.words()) * 4)
        } else {
            COUNTS[0].fetch_add(1, Relaxed);
            COUNTS[1].fetch_add(u64::from(run.records), Relaxed);
            (&self.plan.signature, run.at)
        };
        // SAFETY: the clamp owns a distinct bounded slot for each record;
        // run assembly requires identical layout and contiguous slots.
        unsafe { list.ExecuteIndirect(signature, run.records, buffer, at, None, 0) };
        if run.records == 1 { return; } // the native one-record signature changes no roots
        // Signature-written constants become zero. Leave exactly the last
        // preparation's values, matching State's cached native state.
        for (i, param) in self.plan.layout.params.iter().enumerate() {
            if let Param::Words { at, n } = *param {
                // SAFETY: same open list/root signature and checked parameter range.
                unsafe { set_native(list, self.compute(), i as u32, &Arg::Words(&self.words[at..at + n])) };
            }
        }
    }

    fn record_fused(&self, list: &ID3D12GraphicsCommandList, run: &super::merge::Run, buffer: &ID3D12Resource, execute: bool) -> bool {
        let Some(fused) = &self.plan.fusion else { return false; };
        let Some(prefix) = self.fusion_job.as_ref().and_then(|job|job.publish(run,self.plan.words(),execute)) else { return false; };
        super::fusion::recorded(run.records);
        if !execute {return false;}
        if let Some(shared)=&fused.shared {
            self.apply(list);
            // SAFETY: this admitted pipeline uses one full-width root and PSO
            // in both modes. Prefix/rows are owned and bounded as in the legacy
            // path; the fallback signature changes only original constants.
            unsafe {
                list.SetGraphicsRootShaderResourceView(fused.rows,buffer.GetGPUVirtualAddress()+run.at);
                list.SetGraphicsRootShaderResourceView(fused.prefix,prefix.buffer.GetGPUVirtualAddress()+prefix.at);
                list.SetGraphicsRoot32BitConstant(shared.mode,1,0);
                list.ExecuteIndirect(&self.plan.single,1,&prefix.buffer,prefix.at,&prefix.buffer,prefix.at+12);
                list.SetGraphicsRoot32BitConstant(shared.mode,0,0);
                list.ExecuteIndirect(&self.plan.signature,run.records,buffer,run.at,&prefix.buffer,prefix.at+16);
                for (i,param) in self.plan.layout.params.iter().enumerate() {
                    if let Param::Words {at,n}=*param {set_native(list,false,i as u32,&Arg::Words(&self.words[at..at+n]));}
                }
            }
            return true;
        }
        // SAFETY: the same held-run boundaries protect every original binding.
        // Prefix counts choose either one bounded fused dispatch or ALL original
        // records. Both outputs and root rows are list-owned and shader-readable.
        unsafe {
            list.SetPipelineState(&fused.pso);list.SetGraphicsRootSignature(&fused.root);
            for (i,param) in self.plan.layout.params.iter().enumerate() {
                let arg=match *param {
                    Param::Words {at,..}=>Arg::Words(&self.words[at..at+1]),
                    Param::Table=>Arg::Table(self.fixed[i]),Param::Cbv=>Arg::Cbv(self.fixed[i]),
                    Param::Srv=>Arg::Srv(self.fixed[i]),Param::Uav=>Arg::Uav(self.fixed[i]),
                };
                set_native(list,false,i as u32,&arg);
            }
            list.SetGraphicsRootShaderResourceView(fused.rows,buffer.GetGPUVirtualAddress()+run.at);
            list.SetGraphicsRootShaderResourceView(fused.prefix,prefix.buffer.GetGPUVirtualAddress()+prefix.at);
            list.ExecuteIndirect(&self.plan.single,1,&prefix.buffer,prefix.at,&prefix.buffer,prefix.at+12);
            self.apply(list);
            list.ExecuteIndirect(&self.plan.signature,run.records,buffer,run.at,&prefix.buffer,prefix.at+16);
        }
        // Even a zero-count ExecuteIndirect invalidates signature-written root
        // constants. Restore the COMPLETE ordinary state, matching State's cache.
        self.apply(list);
        true
    }
}

/// As the corresponding D3D12 setter: caller supplies the open list, matching
/// root signature and live resources. Used directly only outside capture.
pub(crate) unsafe fn set_native(list: &ID3D12GraphicsCommandList, compute: bool, param: u32, arg: &Arg<'_>) {
    // SAFETY: the caller's D3D12 binding contract.
    unsafe {
        match (compute, arg) {
            (true, Arg::Words(v)) if v.len() == 1 => list.SetComputeRoot32BitConstant(param, v[0], 0),
            (false, Arg::Words(v)) if v.len() == 1 => list.SetGraphicsRoot32BitConstant(param, v[0], 0),
            (true, Arg::Words(v)) => list.SetComputeRoot32BitConstants(param, v.len() as u32, v.as_ptr().cast(), 0),
            (false, Arg::Words(v)) => list.SetGraphicsRoot32BitConstants(param, v.len() as u32, v.as_ptr().cast(), 0),
            (true, Arg::Table(v)) => list.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: *v }),
            (false, Arg::Table(v)) => list.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: *v }),
            (true, Arg::Cbv(v)) => list.SetComputeRootConstantBufferView(param, *v),
            (false, Arg::Cbv(v)) => list.SetGraphicsRootConstantBufferView(param, *v),
            (true, Arg::Srv(v)) => list.SetComputeRootShaderResourceView(param, *v),
            (false, Arg::Srv(v)) => list.SetGraphicsRootShaderResourceView(param, *v),
            (true, Arg::Uav(v)) => list.SetComputeRootUnorderedAccessView(param, *v),
            (false, Arg::Uav(v)) => list.SetGraphicsRootUnorderedAccessView(param, *v),
        }
    }
}

pub(crate) static COUNTS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];
pub(crate) fn resource_flush() { if on() { COUNTS[9].fetch_add(1, Relaxed); } }
pub(crate) fn line(frames: f64) {
    if !on() { return; }
    census::line(frames);
    super::fusion::line(frames);
    let c = COUNTS.each_ref().map(|v| v.swap(0, Relaxed) as f64 / frames.max(1.0));
    tracing::info!("root indirect records per frame: {:.1} grouped executions for {:.1} records, {:.1} singles; {:.1} incomplete captures, {:.1} fixed-binding splits, {:.1} allocation fallbacks (DARNER_INDIRECT_ROOTS)",
        c[0], c[1], c[2], c[3], c[4], c[5]);
    tracing::info!("root indirect boundaries per frame: {:.1} other-state changes, {:.1} unsettled epochs, {:.1} pipeline/argument boundaries, {:.1} resource-change flushes",
        c[6], c[7], c[8], c[9]);
    tracing::info!(joins=c[10],"mesh root joins across unused input-assembler changes per frame");
    tracing::info!(splits=c[11],"mesh restored-state candidates still split by execution boundaries per frame");
    tracing::info!(joins=c[12],"mesh root joins across aliases of the same host pipeline per frame");
    tracing::info!(joins=c[13],"mesh root joins across restored heap bindings per frame");
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

    #[test]
    fn pixel_census_mask_includes_all_visible_constants_and_skips_fixed_parameters() {
        let words = |n, visibility| D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: n,
            } },
            ShaderVisibility: visibility,
        };
        let fixed = D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        let layout = Layout::new(&[words(2, D3D12_SHADER_VISIBILITY_MESH), fixed,
            words(3, D3D12_SHADER_VISIBILITY_PIXEL), words(1, D3D12_SHADER_VISIBILITY_ALL)]).unwrap();
        assert_eq!((layout.words, layout.pixel_words), (6, 0b11_1100));
        assert_eq!(Layout::new(&[words(64, D3D12_SHADER_VISIBILITY_ALL)]).unwrap().pixel_words, u64::MAX);
        assert!(Layout::new(&[words(1, D3D12_SHADER_VISIBILITY_MESH), words(64, D3D12_SHADER_VISIBILITY_PIXEL)]).is_none());
    }

    #[test]
    #[ignore = "software-only own process: WARP, debug/error-abort; reads packed bytes before any indirect execution"]
    fn gpu_prefix_layout_preserves_all_words_and_places_arguments_after_them() {
        assert!(crate::switch::on("DARNER_D3D12_WARP"));
        let host = crate::host::host().unwrap();
        assert!(host.adapter_name().unwrap().1);
        let _: ID3D12InfoQueue = host.device.cast().expect("debug layer required");
        let (source, data) = host.shared_buffer_own(256).unwrap();
        // SAFETY: the owned mapping covers the three argument dwords.
        unsafe { std::ptr::copy_nonoverlapping([1u32, 1, 1].as_ptr(), data.cast(), 3) };
        // SAFETY: additional complete synthetic records inside the mapping.
        unsafe {
            std::ptr::copy_nonoverlapping([3u32,1,0,u32::MAX-1,7].as_ptr(),data.add(16).cast(),5);
            std::ptr::copy_nonoverlapping([2u32,7,9].as_ptr(),data.add(48).cast(),3);
        }
        let list = host.new_list().unwrap();
        list.keep(&source);
        let (mut table, scratch) = super::super::open_batch(&list, (1, &source), &[], true, true).unwrap();
        let mut expected = Vec::new();
        for (i, count) in [1, 4, 5, 16, 32, 64].into_iter().enumerate() {
            let values: Vec<_> = (0..count).map(|j| 0x8000_0000u32 | ((i as u32) << 8) | j).collect();
            let (at, job) = table.reserve_roots(1, 0, 2, count).unwrap();
            assert!(job.fill(&values));
            expected.push((at as usize / 4, values, vec![1,1,1]));
        }
        for (kind, offset, values, arguments) in [
            (1,16,vec![0xdeadbeefu32;7],vec![3,1,0,u32::MAX-1,7]),
            (10,48,vec![0xa55a5aa5u32;9],vec![2,1,1]),
        ] {
            let (at,job)=table.reserve_roots(1,offset,kind,values.len() as u32).unwrap();
            assert!(job.fill(&values));expected.push((at as usize/4,values,arguments));
        }
        let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 65536, Height: 1, DepthOrArraySize: 1, MipLevels: 1, Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default() };
        let mut back: Option<ID3D12Resource> = None;
        // SAFETY: descriptions are live; the dedicated readback remains alive
        // through synchronous completion. This test submits no indirect draws.
        unsafe {
            host.device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK,
                CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() }, D3D12_HEAP_FLAG_NONE,
                &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back).unwrap();
            let back = back.as_ref().unwrap();
            list.list.ResourceBarrier(&[crate::host::transition(&scratch, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.list.CopyBufferRegion(back, 0, &scratch, 0, 65536);
            list.list.ResourceBarrier(&[crate::host::transition(&scratch, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT)]);
            list.close();
            assert_eq!(host.log_messages(), None);
            host.execute(&[&list]);
            assert_eq!(host.log_messages(), None);
            let mut mapped = std::ptr::null_mut();
            back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 65536 }), Some(&mut mapped)).unwrap();
            let words = std::slice::from_raw_parts(mapped.cast::<u32>(), 65536 / 4);
            for (at, values, arguments) in expected {
                assert_eq!(&words[at..at + values.len()], values);
                assert_eq!(&words[at + values.len()..at + values.len() + arguments.len()], arguments);
            }
            back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
}
