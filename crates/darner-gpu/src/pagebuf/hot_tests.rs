//! Mode 4 coherence on an explicitly verified software adapter. The installed
//! WARP/Agility 614 reported tiled tier 3 on 2026-12-02. These checks exercise
//! real tile mappings and shader reads, without removing the hardware guards
//! from the older adapter-specific benchmarks. At most two 64 MiB pool heaps
//! back a half-MiB test buffer and a small neighbour.

use super::*;
use crate::host::{Host, HostList, compile, transition};
use windows::core::s;
use windows::Win32::Graphics::Dxgi::*;

fn checked_host(hardware: bool) -> &'static Host {
    assert_eq!(crate::switch::on("DARNER_D3D12_WARP"), !hardware);
    assert!(crate::switch::on("DARNER_D3D12_DEBUG") && crate::switch::on("DARNER_D3D12_ERROR_ABORT"));
    if hardware { assert!(crate::switch::on("DARNER_TILED_TEST_HARDWARE")); }
    let host = crate::host::host().expect("strict fixture host required");
    // SAFETY: read-only verification before allocating any test tiles.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        let desc = adapter.GetDesc1().unwrap();
        assert_eq!(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0, !hardware);
        if hardware {
            let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_owned();
            assert!(name.contains("RTX 4080") && desc.VendorId == 0x10de, "unexpected adapter {name}");
        }
    }
    assert!(tier(&host.device) >= 2, "tiled support required");
    if hardware {
        assert!(host.video_memory().is_some_and(|[budget, used, ..]| budget.saturating_sub(used) >= 256 << 20),
            "tiny fixture requires room for two 64 MiB heaps and margin");
    }
    assert!(four());
    host
}

fn run(host: &Host, list: &HostList) {
    list.close();
    assert_eq!(host.log_messages(), None);
    host.execute(&[list]);
    assert_eq!(host.log_messages(), None);
}

struct Reader {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    output: ID3D12Resource,
    back: ID3D12Resource,
    size: usize,
}

impl Reader {
    fn new(host: &Host, size: usize) -> Self {
        assert!(size.is_multiple_of(16) && size <= 8 * TILE as usize);
        let code = compile(r#"
cbuffer Args : register(b0) { uint quads; }
ByteAddressBuffer source : register(t0);
RWByteAddressBuffer output : register(u0);
[RootSignature("RootConstants(num32BitConstants=1,b0),SRV(t0),UAV(u0)")]
[numthreads(64,1,1)] void main(uint3 id : SV_DispatchThreadID) {
    if (id.x < quads) output.Store4(id.x * 16, source.Load4(id.x * 16));
}
"#, s!("main"), s!("cs_5_1")).unwrap();
        // SAFETY: synthetic bytecode and live root object supplied to creation.
        let (root, pso) = unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
            let pso = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            }).unwrap();
            (root, pso)
        };
        Self { root, pso, output: host.uav_buffer(size as u64).unwrap(),
            back: host.read_back_buffer(size as u64).unwrap(), size }
    }

    fn check(&self, host: &Host, source: &ID3D12Resource, expected: &[u8], phase: &str) {
        self.check_with(host, source, expected, phase, |_| {});
    }

    fn check_with(&self, host: &Host, source: &ID3D12Resource, expected: &[u8], phase: &str, prepare: impl FnOnce(&HostList)) {
        assert_eq!(expected.len(), self.size);
        let list = host.new_list().unwrap();
        list.keep(source); list.keep(&self.output); list.keep(&self.back);
        prepare(&list);
        // SAFETY: all buffers stay live through synchronous execution; the
        // shader bounds every 16-byte read/write to the known buffer extent.
        unsafe {
            list.list.ResourceBarrier(&[transition(&self.output, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.list.SetComputeRootSignature(&self.root);
            list.list.SetPipelineState(&self.pso);
            let quads = (self.size / 16) as u32;
            list.list.SetComputeRoot32BitConstant(0, quads, 0);
            list.list.SetComputeRootShaderResourceView(1, source.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(2, self.output.GetGPUVirtualAddress());
            list.list.Dispatch(quads.div_ceil(64), 1, 1);
            list.list.ResourceBarrier(&[transition(&self.output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.list.CopyBufferRegion(&self.back, 0, &self.output, 0, self.size as u64);
            list.list.ResourceBarrier(&[transition(&self.output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        }
        run(host, &list);
        // SAFETY: completed GPU writes precede this mapped in-bounds read.
        unsafe {
            let mut data = std::ptr::null_mut();
            self.back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: self.size }), Some(&mut data)).unwrap();
            let got = std::slice::from_raw_parts(data.cast::<u8>(), self.size);
            let mismatch = got.iter().zip(expected).position(|(a, b)| a != b)
                .map(|i| (i, got[i], expected[i]));
            self.back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            assert_eq!(mismatch, None, "phase {phase}: first (offset, actual, expected)");
        }
        eprintln!("{phase}: {} shader-read bytes matched", self.size);
    }
}

fn apply(host: &Host, buffer: &ID3D12Resource, paged: &Paged, plan: &Plan) {
    assert!(paged.map(host.queue(), &host.device, buffer, plan));
    let list = host.new_list().unwrap();
    list.keep(buffer);
    for copy in &plan.hot_copies {
        list.keep(&copy.src);
        // SAFETY: the production take validated all spans; its mappings are
        // ahead of this send on the same queue, as in Host::card_record.
        unsafe { list.list.CopyBufferRegion(buffer, copy.dst, &copy.src, copy.src_offset, copy.len); }
    }
    run(host, &list);
}

fn take(host: &Host, paged: &Paged) -> Plan {
    let mut plan = Plan { direct: paged.take_pending(), ..Default::default() };
    paged.take_hot(&host.device, &mut plan);
    plan
}

#[test]
#[ignore = "owned strict WARP process, PAGE_BUFFERS=4, pool limits64MiB, 30s deadline"]
fn hot_tiles_preserve_bytes_through_promotions_writes_demotions_and_handoff() {
    exercise_coherence(checked_host(false));
}

#[test]
#[ignore = "separately admitted tiny RTX 4080 check, TILED_TEST_HARDWARE=1, strict validation, 30s deadline"]
fn rtx_hot_tiles_preserve_bytes_through_promotions_writes_demotions_and_handoff() {
    exercise_coherence(checked_host(true));
}

fn exercise_coherence(host: &Host) {
    let t = TILE as usize;
    let size = 8*t - 1024;
    // A neighbour occupies the first PC tiles: the CPU offsets must not be
    // confused with the reserved buffer's logical tile indices.
    let (neighbour, neighbour_pages) = make_direct_on(&host.device, (3*t) as u64).unwrap();
    let other = vec![0xee; 3*t];
    assert_eq!(neighbour_pages.write_direct(&host.device, 0, other.len(), other.as_ptr() as usize), Some(3));
    apply(host, &neighbour, &neighbour_pages, &take(host, &neighbour_pages));
    let (buffer, paged) = make_direct_on(&host.device, size as u64).unwrap();
    let reader = Reader::new(host, size);
    let mut title = vec![0u8; size];
    title[t..2*t].fill(0x11); title[3*t..4*t].fill(0x33); title[7*t..].fill(0x77);
    assert_eq!(paged.write_direct(&host.device, 0, size, title.as_ptr() as usize), Some(3));
    apply(host, &buffer, &paged, &take(host, &paged));
    reader.check(host, &buffer, &title, "direct, including zero holes and partial tail");
    assert_eq!(paged.places(), [0,1,0,1,0,0,0,1]);

    paged.want_hot(&[7,1,7,u32::MAX]);
    let plan = take(host, &paged);
    assert_eq!(plan.hot_in.len(), 2);
    assert_eq!(plan.hot_copies.iter().map(|c| c.len).sum::<u64>(), 2*TILE-1024);
    apply(host, &buffer, &paged, &plan);
    reader.check(host, &buffer, &title, "promoted hot pages");
    assert_eq!(paged.places(), [0,2,0,1,0,0,0,2]);

    for (a,b,value) in [(t+19,t+87,0xa1), (7*t-32,7*t+19,0xb2)] {
        title[a..b].fill(value);
        paged.write_direct(&host.device, a, b, title.as_ptr() as usize).unwrap();
    }
    let plan = take(host, &paged);
    assert_eq!(plan.direct, [6]);
    assert_eq!(plan.hot_copies.iter().map(|c| c.len).sum::<u64>(), 87);
    apply(host, &buffer, &paged, &plan);
    reader.check(host, &buffer, &title, "partial hot writes and a fresh cold tile");

    paged.want_cold(&[1,1]);
    let plan = take(host, &paged);
    assert_eq!(plan.hot_out.len(), 1);
    assert!(plan.hot_copies.is_empty());
    apply(host, &buffer, &paged, &plan);
    reader.check(host, &buffer, &title, "demoted page keeps the latest CPU bytes");
    paged.want_hot(&[1]);
    apply(host, &buffer, &paged, &take(host, &paged));
    reader.check(host, &buffer, &title, "promoted again after retirement");
    Reader::new(host, other.len()).check(host, &neighbour, &other, "neighbour remains unchanged");

    // The caller's normal full send when a shader write ends direct mode.
    title[t+128..t+144].fill(0xc3);
    paged.write_direct(&host.device, t+128, t+144, title.as_ptr() as usize).unwrap();
    assert!(paged.end_direct());
    assert!(!paged.end_direct());
    assert!(paged.write_direct(&host.device, 0, size, title.as_ptr() as usize).is_none());
    paged.declare(t, t+32);
    // SAFETY: title owns size readable bytes, exactly this paged buffer's size.
    let (ranges, plan) = unsafe { paged.admit(&[(0,size)], title.as_ptr()) };
    assert!(paged.map(host.queue(), &host.device, &buffer, &plan));
    let (upload, data) = host.upload_buffer(size as u64).unwrap();
    // SAFETY: a new mapped allocation of size bytes; it is not in use yet.
    unsafe { data.copy_from_nonoverlapping(title.as_ptr(), size); }
    let list = host.new_list().unwrap();
    list.keep(&upload); list.keep(&buffer);
    for (a,b) in ranges {
        // SAFETY: admitted in-bounds spans, both buffers retained by the list.
        unsafe { list.list.CopyBufferRegion(&buffer, a as u64, &upload, a as u64, (b-a) as u64); }
    }
    run(host, &list);
    reader.check(host, &buffer, &title, "handoff full send includes pending hot writes");
    let code = compile(r#"
cbuffer Args : register(b0) { uint at; uint value; }
RWByteAddressBuffer target : register(u0);
[RootSignature("RootConstants(num32BitConstants=2,b0),UAV(u0)")]
[numthreads(1,1,1)] void main() { target.Store(at, value); }
"#, s!("main"), s!("cs_5_1")).unwrap();
    let list = host.new_list().unwrap();
    list.keep(&buffer);
    let at = t+16;
    let value = 0xdecafbad_u32;
    // SAFETY: a single in-bounds store to a declared tile, with all objects
    // retained through synchronous execution and its required state changes.
    unsafe {
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
        let pso: ID3D12PipelineState = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        }).unwrap();
        list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.list.SetComputeRootSignature(&root);
        list.list.SetPipelineState(&pso);
        list.list.SetComputeRoot32BitConstant(0, at as u32, 0);
        list.list.SetComputeRoot32BitConstant(0, value, 1);
        list.list.SetComputeRootUnorderedAccessView(1, buffer.GetGPUVirtualAddress());
        list.list.Dispatch(1,1,1);
        list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)]);
        run(host, &list);
    }
    title[at..at+4].copy_from_slice(&value.to_le_bytes());
    reader.check(host, &buffer, &title, "shader write after handoff");
    paged.want_cold(&[1,7]);
    assert!(take(host, &paged).is_empty(), "shader-written buffers must not be demoted as CPU-owned");
    reader.check(host, &buffer, &title, "demotion request cannot lose shader-written bytes");
    assert_eq!(paged.hot_tiles(), 2);
    assert!(STATS[4].load(Ordering::Relaxed) <= HEAP_BYTES);
    assert!(STATS[5].load(Ordering::Relaxed) <= HEAP_BYTES);
}

#[test]
#[ignore = "owned strict WARP process, PAGE_BUFFERS=4, 30s deadline; no hardware"]
fn external_resource_references_keep_their_mapped_tiles_reserved() {
    let host = checked_host(false);
    let t = TILE as usize;
    let before = STATS[3].load(Ordering::Relaxed);
    let (buffer, paged) = make_direct_on(&host.device, (3*t) as u64).unwrap();
    let bytes = vec![0x5a; 3*t];
    paged.write_direct(&host.device, 0, bytes.len(), bytes.as_ptr() as usize).unwrap();
    apply(host, &buffer, &paged, &take(host, &paged));
    let old = paged.state.lock().unwrap().at.clone();
    let weak = Arc::downgrade(&paged);
    let descriptor_reference = buffer.clone();
    drop(paged); drop(buffer);
    assert!(weak.upgrade().is_some(), "COM resource reference must retain the paging state");
    assert_eq!(STATS[3].load(Ordering::Relaxed), before+3*TILE);

    let (other, other_paged) = make_direct_on(&host.device, TILE).unwrap();
    let other_bytes = vec![0xa5; t];
    other_paged.write_direct(&host.device, 0, t, other_bytes.as_ptr() as usize).unwrap();
    assert!(!old.contains(&other_paged.state.lock().unwrap().at[0]), "live tiles cannot be handed to another window");
    apply(host, &other, &other_paged, &take(host, &other_paged));
    Reader::new(host, bytes.len()).check(host, &descriptor_reference, &bytes, "external reference still reads its original tiles");
    drop(descriptor_reference);
    assert!(weak.upgrade().is_none(), "the final resource release must drop the paging state");
    assert_eq!(STATS[3].load(Ordering::Relaxed), before+TILE);

    let (reuse, reuse_paged) = make_direct_on(&host.device, (3*t) as u64).unwrap();
    let fresh = vec![0x3c; 3*t];
    reuse_paged.write_direct(&host.device, 0, fresh.len(), fresh.as_ptr() as usize).unwrap();
    assert_eq!(reuse_paged.state.lock().unwrap().at, old, "released tiles become available again");
    apply(host, &reuse, &reuse_paged, &take(host, &reuse_paged));
    Reader::new(host, fresh.len()).check(host, &reuse, &fresh, "reused tiles are fully initialised");
    Reader::new(host, other_bytes.len()).check(host, &other, &other_bytes, "neighbour survives reuse");
}

#[test]
#[ignore = "owned strict WARP process, PAGE_BUFFERS4 and CARD_WINDOWS_MB0/WINDOWS_BAR_MB0/WINDOWS_OWN0; 30s deadline"]
fn renderer_submissions_refresh_and_map_hot_window_pages_before_reads() {
    use windows_sys::Win32::System::Memory::{VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RESERVE, MEM_RELEASE, PAGE_READWRITE};
    const MEM_WRITE_WATCH: u32 = 0x0020_0000;
    let host = checked_host(false);
    for name in ["DARNER_CARD_WINDOWS_MB", "DARNER_WINDOWS_BAR_MB", "DARNER_WINDOWS_OWN"] {
        assert_eq!(std::env::var(name).as_deref(), Ok("0"), "force only this fixture's window through the PC fallback");
    }
    struct Memory(usize);
    impl Drop for Memory {
        fn drop(&mut self) {
            // SAFETY: this owns the complete reservation; all submissions have finished.
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE); }
        }
    }
    let reserved = 16 << 20;
    // SAFETY: a fresh private write-watched reservation, released by Memory.
    let memory = Memory(unsafe { VirtualAlloc(std::ptr::null(), reserved, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize);
    assert_ne!(memory.0, 0);
    let base = (memory.0 as u64).next_multiple_of(crate::shadow::TEST_WINDOW);
    let size = 8*TILE as usize;
    let shadow = crate::shadow::find_any(base, size as u64).expect("synthetic window");
    let (start, len) = shadow.span();
    assert_eq!(start, base);
    assert!(start + len <= memory.0 as u64 + reserved as u64, "whole window stays inside the owned reservation");
    let paged = crate::shadow::direct_windows().into_iter()
        .find(|(s, _)| Arc::ptr_eq(s, &shadow)).expect("real renderer must choose direct tiled storage").1;
    let reader = Reader::new(host, size);
    let mut expected = vec![0x11u8; size];
    // SAFETY: owned committed bytes cover the complete read range and window.
    unsafe { (base as *mut u8).copy_from_nonoverlapping(expected.as_ptr(), size); }
    let look = |expected: &[u8], phase| {
        crate::frame::test_advance();
        reader.check_with(host, &shadow.buffer, expected, phase, |list| shadow.refresh(list, base, size as u64));
    };
    look(&expected, "renderer first direct refresh and mappings");
    paged.want_hot(&[0,2,5]);
    shadow.hot_touch();
    look(&expected, "renderer promotes pages without a new CPU write");
    assert_eq!(paged.hot_tiles(), 3);
    expected[2*TILE as usize+19..2*TILE as usize+87].fill(0x4d);
    // SAFETY: in-bounds update to write-watched title memory between completed submissions.
    unsafe { (base as *mut u8).add(2*TILE as usize+19).write_bytes(0x4d, 68); }
    look(&expected, "renderer forwards CPU updates to hot pages");
    paged.want_cold(&[2]);
    shadow.hot_touch();
    look(&expected, "renderer demotes to the latest CPU contents");
    assert_eq!(paged.hot_tiles(), 2);
    let code = compile(r#"
cbuffer Args : register(b0) { uint at; uint value; }
RWByteAddressBuffer target : register(u0);
[RootSignature("RootConstants(num32BitConstants=2,b0),UAV(u0)")]
[numthreads(1,1,1)] void main() { target.Store(at, value); }
"#, s!("main"), s!("cs_5_1")).unwrap();
    crate::frame::test_advance();
    let list = host.new_list().unwrap();
    let at = 5*TILE as usize+32;
    let value = 0x1234_abcd_u32;
    shadow.refresh(&list, base, size as u64);
    shadow.gpu_writes(&list, base+at as u64, 4);
    list.keep(&shadow.buffer);
    // SAFETY: bounded synthetic store; the real Shadow path declares the
    // write, creates its reference and schedules the synchronous copy-back.
    unsafe {
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
        let pso: ID3D12PipelineState = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        }).unwrap();
        list.list.SetComputeRootSignature(&root);
        list.list.SetPipelineState(&pso);
        list.list.SetComputeRoot32BitConstant(0, at as u32, 0);
        list.list.SetComputeRoot32BitConstant(0, value, 1);
        list.list.SetComputeRootUnorderedAccessView(1, shadow.gpu(base));
        list.list.Dispatch(1,1,1);
        list.list.ResourceBarrier(&[crate::host::uav_barrier(&shadow.buffer)]);
        run(host, &list);
        assert_eq!((base as *const u8).add(at).cast::<u32>().read_volatile(), value,
            "GPU result must be copied back to title memory");
    }
    expected[at..at+4].copy_from_slice(&value.to_le_bytes());
    assert!(!paged.is_direct());
    reader.check(host, &shadow.buffer, &expected, "renderer shader-write handoff and copy-back");
    crate::shadow::remove_loose_for_test(start, len);
    drop(shadow); drop(paged);
}
