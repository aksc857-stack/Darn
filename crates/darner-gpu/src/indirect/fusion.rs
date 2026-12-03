//! Ordered mesh dispatch fusion, opt-in and backed by the original executions.
//!
//! Combining ExecuteIndirect calls still leaves individual hardware dispatches.
//! Instead, concatenate the already-clamped mesh groups in their original order,
//! recover (draw, original GroupID) in the mesh shader, and carry the draw row as
//! a non-interpolated primitive attribute to the pixel shader. No amplification
//! stage is needed: a plain mesh dispatch retires groups in x/y/z order.
//! https://microsoft.github.io/DirectX-Specs/d3d/MeshShader.html#rasterization-order
//!
//! This first ABI accepts only one-dimensional, already-budgeted records and a
//! combined x count below 64K. An incompatible batch retains ALL original
//! records through a separate indirect count; it is never truncated to fit.
//! The source is immutable through both consumers. Admission into a batch still
//! needs the existing recording boundaries plus a shader semantic proof: pixel
//! wave operations may see pixels from different original draws after fusion.

use std::sync::{Arc, OnceLock};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;

pub(crate) mod probe;

/// Execution may switch only after preparation/resource contracts are fixed.
/// Evaluate once per complete held run; its metadata records that same choice.
pub(crate) fn execute() -> bool {
    #[cfg(test)]
    if let Some(on)=TEST_EXECUTE.get() { return on; }
    crate::toggled!("DARNER_MESH_FUSION_EXECUTE")
}

#[cfg(test)]
thread_local! { pub(crate) static TEST_EXECUTE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) }; }

/// Resource read states and pipeline availability are fixed for this process.
/// This preparation flag cannot flip live. Only execute() may change while
/// both phases keep this same prepared state contract and pipeline availability.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(||crate::asked_for!("DARNER_MESH_FUSION") && super::roots::on())
}

/// Both root-bearing and ordinary batches share scratch blocks, so their state
/// contract must agree even when only one of them is read by a fused shader.
pub(crate) fn arguments_state() -> D3D12_RESOURCE_STATES {
    if on() { D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE }
    else { D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT }
}

pub(crate) fn prefix_state() -> D3D12_RESOURCE_STATES {
    D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
}

pub(crate) const MAX_RECORDS: u32 = 128;
#[cfg(test)]
pub(crate) const MAX_GROUPS: u32 = 65_535;
pub(crate) const PREFIX_AT: u32 = 64;
pub(crate) const BYTES: u32 = PREFIX_AT + MAX_RECORDS * 4;
const METADATA_BYTES: u64 = MAX_RECORDS as u64 * 16;
const OUTPUT_BYTES: u64 = MAX_RECORDS as u64 * BYTES as u64;
const _: () = {
    assert!(MAX_RECORDS == super::batch::ROOT_JOBS);
    assert!(super::batch::ROOT_SLOT == darner_shader::emit::mesh_fusion::ROW_STRIDE);
    assert!(PREFIX_AT == darner_shader::emit::mesh_fusion::PREFIX_AT);
};
pub(crate) static COUNTS: [std::sync::atomic::AtomicU64;2] = [const {std::sync::atomic::AtomicU64::new(0)};2];

pub(crate) fn recorded(records: u32) {
    COUNTS[0].fetch_add(1,std::sync::atomic::Ordering::Relaxed);
    COUNTS[1].fetch_add(u64::from(records),std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn line(frames: f64) {
    if !on() {return;}
    probe::line(frames);
    let c=COUNTS.each_ref().map(|v|v.swap(0,std::sync::atomic::Ordering::Relaxed) as f64/frames.max(1.0));
    tracing::info!("mesh fusion candidate runs per frame: {:.1} for {:.1} original records; GPU eligibility and execution observations reported separately when enabled",c[0],c[1]);
}

/// Output: dispatch xyz, fused-record count, original-record count, row count,
/// reserved through byte 63, then the exclusive end group of each source row.
/// Inputs: source byte offset, row stride, root words, number of source rows.
/// The host must validate the complete input range before binding it. Only
/// clamped records enter here: this helper neither replaces nor recharges the
/// title-work budget. Nonempty non-linear shapes cause fallback; a zero in any
/// dimension preserves the original record's empty execution.
macro_rules! pack_body { () => { r#"
void pack(uint start, uint stride, uint words, uint rows, uint dest, bool execute) {
    uint total = 0;
    bool valid = rows > 1 && rows <= 128 && words <= 64;
    for (uint i = 0; i < min(rows,128u); ++i) {
        uint3 count = records.Load3(start + i * stride + words * 4);
        // A disabled record stays disabled, regardless of its other axes.
        uint n = (count.x == 0 || count.y == 0 || count.z == 0) ? 0 : count.x;
        bool shape = n == 0 || (count.y == 1 && count.z == 1);
        bool fits = n <= 65535u - total;
        valid = valid && shape && fits;
        if (shape && fits) total += n;
        output.Store(dest + 64 + i * 4,total);
    }
    output.Store3(dest,uint3(valid ? total : 0,1,1));
    output.Store(dest+12,valid && total != 0 ? 1 : 0);
    output.Store(dest+16,valid ? 0 : rows);
    output.Store(dest+20,rows);
#ifdef FUSION_PROFILE
    bool eligible=valid && total!=0;
    uint seen[9]={eligible ? 1 : 0,eligible ? rows : 0,eligible ? total : 0,
        valid ? 0 : 1,valid ? 0 : rows,valid && total==0 ? 1 : 0,
        eligible && execute ? 1 : 0,eligible && execute ? rows : 0,eligible && execute ? total : 0};
    // Same nine atomic operations in both execute phases; no argument changes.
    [unroll] for (uint k=0;k<9;++k) { uint was; notes.InterlockedAdd(20+k*4,seen[k],was); }
#endif
}
"# }; }

#[cfg(test)]
pub(crate) const PACK: &str = concat!(r#"
#define RS "RootConstants(num32BitConstants=4,b0), SRV(t0), UAV(u0)"
cbuffer Config : register(b0) { uint start; uint stride; uint words; uint rows; };
ByteAddressBuffer records : register(t0);
RWByteAddressBuffer output : register(u0);
"#,pack_body!(),r#"
[RootSignature(RS)] [numthreads(1,1,1)]
void main() { pack(start,stride,words,rows,0,true); }
"#);

const BATCH_PACK: &str = concat!(r#"
#ifdef FUSION_PROFILE
#define RS "SRV(t0), SRV(t1), UAV(u0), UAV(u1)"
RWByteAddressBuffer notes : register(u1);
#else
#define RS "SRV(t0), SRV(t1), UAV(u0)"
#endif
ByteAddressBuffer records : register(t0);
ByteAddressBuffer jobs : register(t1);
RWByteAddressBuffer output : register(u0);
"#,pack_body!(),r#"
[RootSignature(RS)] [numthreads(64,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= 128) return;
    uint4 job=jobs.Load4(id.x*16);
    if (job.z == 0) return;
    pack(job.x,288,job.y,job.z,id.x*576,job.w!=0);
}
"#);

/// One clamp batch's prefix output and list-owned CPU job rows. Like the clamp's
/// root upload table, metadata is filled only during recording and read only
/// after submission; the host list owns both resources through completion.
pub(crate) struct Batch {
    source: usize,
    base: u32,
    source_size: u64,
    metadata: usize,
    output: ID3D12Resource,
}

#[derive(Clone)]
pub(crate) struct Ticket { batch: Arc<Batch>, row: u32 }

pub(crate) struct Prefix { pub(crate) buffer: ID3D12Resource, pub(crate) at: u64 }

impl Batch {
    pub(crate) fn ticket(self: &Arc<Self>, row: u32) -> Option<Ticket> {
        (row<MAX_RECORDS).then(||Ticket {batch:self.clone(),row})
    }
}

impl Ticket {
    /// Publish only a complete, compatible run, in its last row. The helper
    /// sees every run in this batch at once; recording draws adds no compute
    /// dispatch or compute-root mutation of its own.
    pub(crate) fn publish(&self, run: &super::merge::Run, words: u32, execute: bool) -> Option<Prefix> {
        use super::batch::ROOT_SLOT;
        if run.kind!=10 || run.records<2 || run.buffer!=self.batch.source || run.step!=ROOT_SLOT {return None;}
        let relative=run.at.checked_sub(u64::from(self.batch.base))?;
        if !relative.is_multiple_of(u64::from(ROOT_SLOT)) {return None;}
        let first=u32::try_from(relative/u64::from(ROOT_SLOT)).ok()?;
        if first.checked_add(run.records)?!=self.row+1 || self.row>=MAX_RECORDS {return None;}
        source_end(run.at,ROOT_SLOT,words,run.records,self.batch.source_size)?;
        let start=u32::try_from(run.at).ok()?;
        // SAFETY: row<128, the list retains the full metadata upload until its
        // recording is reset. Publication happens before submission, not during
        // GPU execution. No other held run owns this final root-job row.
        unsafe {
            let p=(self.batch.metadata as *mut u32).add(self.row as usize*4);
            p.write_volatile(start);p.add(1).write_volatile(words);
            p.add(3).write_volatile(u32::from(execute));p.add(2).write_volatile(run.records);
        }
        Some(Prefix {buffer:self.batch.output.clone(),at:u64::from(self.row)*u64::from(BYTES)})
    }
}

/// Record once beside an existing root clamp. Its CPU metadata is intentionally
/// still empty, and is populated as the subsequent draws form complete runs.
pub(crate) fn open(list: &crate::host::HostList, source: &ID3D12Resource, base: u32) -> Option<Arc<Batch>> {
    if !on() {return None;}
    static PASS: OnceLock<Option<super::Clamp>> = OnceLock::new();
    let pass=PASS.get_or_init(|| {
        let source=if probe::on() {format!("#define FUSION_PROFILE\n{BATCH_PACK}")} else {BATCH_PACK.to_owned()};
        match super::make_from(&crate::host::host()?.device,&source) {
            Ok(pass)=>Some(pass),
            Err(error)=>{tracing::warn!(%error,"mesh fusion packer unavailable; original records retained");None}
        }
    }).as_ref()?;
    let notes=if probe::on() {Some(list.budget()?.1)} else {None};
    let (metadata,mapped)=list.scratch(METADATA_BYTES)?;
    let output=list.copy_scratch(OUTPUT_BYTES)?;
    // SAFETY: the list-owned upload covers all128 initially-disabled jobs.
    unsafe {std::ptr::write_bytes(mapped,0,METADATA_BYTES as usize)};
    let timed=crate::cardmeter::begin_fusion(&list.list,crate::cardmeter::Own::FusionPrefix);
    // SAFETY: all buffers are retained by this list, source is already clamped
    // and shader-readable, output is fresh COMMON, and2x64 bounded jobs launch.
    let size=unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(&output,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.list.SetPipelineState(&pass.pso);list.list.SetComputeRootSignature(&pass.root);
        list.list.SetComputeRootShaderResourceView(0,source.GetGPUVirtualAddress());
        list.list.SetComputeRootShaderResourceView(1,metadata);
        list.list.SetComputeRootUnorderedAccessView(2,output.GetGPUVirtualAddress());
        if let Some(notes)=notes {list.list.SetComputeRootUnorderedAccessView(3,notes);}
        list.list.Dispatch(MAX_RECORDS.div_ceil(64),1,1);
        list.list.ResourceBarrier(&[crate::host::transition(&output,D3D12_RESOURCE_STATE_UNORDERED_ACCESS,prefix_state())]);
        source.GetDesc().Width
    };
    crate::cardmeter::end(&list.list,timed);
    list.fusion_prefix(&output);
    Some(Arc::new(Batch {source:source.as_raw() as usize,base,source_size:size,metadata:mapped as usize,output}))
}

/// Return the CPU-validated source extent. A bad range must never reach PACK.
pub(crate) fn source_end(start: u64, stride: u32, words: u32, rows: u32, size: u64) -> Option<u32> {
    if !(1..=MAX_RECORDS).contains(&rows) || words > 64 || !stride.is_multiple_of(4) || !start.is_multiple_of(4) {
        return None;
    }
    let used = words.checked_mul(4)?.checked_add(12)?;
    if stride < used { return None; }
    let end = start.checked_add(u64::from(rows - 1) * u64::from(stride))?.checked_add(u64::from(used))?;
    if end > size { return None; }
    u32::try_from(end).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_bounds_reject_overflow_misalignment_and_partial_last_record() {
        assert_eq!(source_end(16,288,64,128,37_000),Some(36_860));
        assert_eq!(source_end(16,288,64,128,36_859),None);
        for (start,stride,words,rows,size) in [
            (1,288,64,2,1024), (0,287,64,2,1024), (0,256,64,2,1024),
            (0,288,65,2,1024), (0,288,64,0,1024), (0,288,64,129,100_000),
            (u64::MAX-3,288,64,2,u64::MAX), (u64::from(u32::MAX)-3,288,64,2,u64::MAX),
        ] { assert_eq!(source_end(start,stride,words,rows,size),None); }
    }
}
