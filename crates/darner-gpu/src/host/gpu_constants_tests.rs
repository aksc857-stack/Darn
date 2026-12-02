//! Small owned-process fixtures. WARP uses ordinary upload backing to exercise
//! the same allocator and ownership rules; the separately admitted hardware
//! fixture additionally verifies the GPU_UPLOAD heap type. No title is loaded.
use super::*;
use windows::core::s;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4};

fn checked_host() -> &'static Host {
    assert!(crate::switch::on("DARNER_D3D12_DEBUG") && crate::switch::on("DARNER_D3D12_ERROR_ABORT"));
    assert!(on());
    let hardware = crate::switch::on("DARNER_GPU_CONSTANTS_TEST_HARDWARE");
    if hardware {
        assert!(!software_backing());
        let expected = std::env::var("DARNER_CAPABILITY_ADAPTER").expect("expected physical adapter");
        assert!(!expected.is_empty() && crate::streamline::adapter_name().is_some_and(|n| n.contains(&expected)));
    } else {
        assert!(crate::switch::on("DARNER_D3D12_WARP") && software_backing(), "software fixture required");
    }
    let host = host().expect("fixture host");
    // SAFETY: read-only queries of the actual device before the workload.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        assert_eq!(adapter.GetDesc1().unwrap().Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0, !hardware);
    }
    if hardware { assert!(host.mapped_card_memory(), "GPU upload must be available"); }
    host
}

fn heap_type(buffer: &ID3D12Resource) -> D3D12_HEAP_TYPE {
    let mut properties = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: a live resource and a correctly sized output.
    unsafe { buffer.GetHeapProperties(Some(&mut properties), None).unwrap(); }
    properties.Type
}

struct Reader {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    output: ID3D12Resource,
    result: *mut u8,
}

impl Reader {
    fn new(host: &Host) -> Self {
        let code = compile(r#"
cbuffer Input : register(b0) { uint4 words[16]; }
cbuffer Args : register(b1) { uint offset; }
RWByteAddressBuffer result : register(u0);
[RootSignature("CBV(b0,flags=DATA_VOLATILE),UAV(u0),RootConstants(num32BitConstants=1,b1)")]
[numthreads(1,1,1)] void main() { result.Store(offset, words[0].x); }
"#, s!("main"), s!("cs_5_1")).unwrap();
        let (output, result) = host.shared_buffer(256).unwrap();
        // SAFETY: synthetic code and a mapped 256-byte output retained by Self.
        unsafe {
            result.write_bytes(0, 256);
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
            let pipeline: ID3D12PipelineState = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            }).unwrap();
            Self { root, pipeline, output, result }
        }
    }

    fn record(&self, list: &HostList, buffer: &ID3D12Resource, gpu: u64, index: u32) {
        assert!(index < 64);
        list.keep(buffer);
        list.keep(&self.output);
        // SAFETY: open list, live objects held through synchronous execution;
        // each dispatch writes one in-bounds output word.
        unsafe {
            list.list.SetComputeRootSignature(&self.root);
            list.list.SetPipelineState(&self.pipeline);
            list.list.SetComputeRootConstantBufferView(0, gpu);
            list.list.SetComputeRootUnorderedAccessView(1, self.output.GetGPUVirtualAddress());
            list.list.SetComputeRoot32BitConstant(2, 4 * index, 0);
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[uav_barrier(&self.output)]);
        }
    }

    fn word(&self, index: usize) -> u32 {
        assert!(index < 64);
        // SAFETY: callers read only after synchronous execution completes.
        unsafe { self.result.cast::<u32>().add(index).read_volatile() }
    }
}

#[test]
fn constant_alignment_respects_page_and_cbv_limits() {
    assert_eq!(aligned_len(0), None);
    assert_eq!(aligned_len(1), Some(256));
    assert_eq!(aligned_len(257), Some(512));
    assert_eq!(aligned_len(PAGE - 1), Some(PAGE));
    assert_eq!(aligned_len(PAGE), Some(PAGE));
    assert_eq!(aligned_len(PAGE + 1), None);
    assert_eq!(aligned_len(u64::MAX), None);
}

#[test]
#[ignore = "owned strict WARP process with GPU_CONSTANTS=1 and GPU_CONSTANTS_TEST_UPLOAD=1; separately admitted hardware mode available"]
fn descriptor_holds_and_recording_leases_prevent_page_reuse() {
    let host = checked_host();
    let reader = Reader::new(host);
    let pool = Mutex::new(Pool::new(2 * PAGE));
    let (mut first, mut second, mut third) = (Arena::default(), Arena::default(), Arena::default());
    let (a, ag, ap) = first.allocate_from(&pool, host, PAGE).unwrap();
    let (b, bg, bp) = second.allocate_from(&pool, host, PAGE).unwrap();
    assert_ne!(ag, bg);
    assert_eq!(heap_type(&a), if software_backing() { D3D12_HEAP_TYPE_UPLOAD } else { D3D12_HEAP_TYPE_GPU_UPLOAD });
    // SAFETY: disjoint fresh mappings; all bytes the shader reads are written.
    unsafe { ap.cast::<u32>().write_volatile(0x1357_2468); bp.cast::<u32>().write_volatile(0x2468_1357); }
    assert!(third.allocate_from(&pool, host, PAGE).is_none(), "hard pool cap");
    first.clear();
    trim(&pool);
    assert_eq!(pool.lock().unwrap().bytes(), 2 * PAGE, "external descriptor/resource references retain the budget");
    assert!(third.allocate_from(&pool, host, PAGE).is_none(), "released lease is still externally held");
    {
        let list = host.new_list().unwrap();
        reader.record(&list, &a, ag, 0);
        reader.record(&list, &b, bg, 1);
        list.close();
        assert_eq!(host.log_messages(), None);
        host.execute(&[&list]);
        assert_eq!(host.log_messages(), None);
    }
    assert_eq!([reader.word(0), reader.word(1)], [0x1357_2468, 0x2468_1357]);
    drop(a);
    let (c, cg, cp) = third.allocate_from(&pool, host, PAGE).unwrap();
    assert_eq!(cg, ag, "reuse only after lease and resource holders are gone");
    // SAFETY: exclusive third lease, previous submission completed.
    unsafe { cp.cast::<u32>().write_volatile(0x1122_3344); }
    {
        let list = host.new_list().unwrap();
        reader.record(&list, &c, cg, 2);
        reader.record(&list, &b, bg, 3);
        list.close();
        host.execute(&[&list]);
    }
    assert_eq!([reader.word(2), reader.word(3)], [0x1122_3344, 0x2468_1357]);
    assert_eq!(host.log_messages(), None);
    second.clear(); third.clear(); drop(b); drop(c);
    trim(&pool);
    assert_eq!(pool.lock().unwrap().bytes(), 0);
}

#[test]
#[ignore = "same owned strict software/hardware fixture as the pool ownership test"]
fn ordered_constant_fills_keep_distinct_snapshots() {
    constant_fills(false);
}

#[test]
#[ignore = "same owned strict software/hardware fixture as the pool ownership test"]
fn exhausted_gpu_pool_falls_back_without_changing_constants() {
    constant_fills(true);
}

fn constant_fills(exhausted: bool) {
    let host = checked_host();
    assert_eq!(card_steps::stage(), 0, "isolate the existing CPU fill path");
    struct Limit(u64);
    impl Drop for Limit { fn drop(&mut self) { POOL.lock().unwrap().limit = self.0; } }
    let _limit = {
        let mut pool = POOL.lock().unwrap();
        let limit = pool.limit;
        if exhausted { pool.limit = 0; }
        Limit(limit)
    };
    let mut source = Box::new([0u32; 64]);
    source[0] = 0x1234_5678;
    let reader = Reader::new(host);
    let list = host.new_list().unwrap();
    let pointer = source.as_mut_ptr() as usize;
    let (a, ag) = list.constants_held(pointer as *const u8, 256, (0, 0)).unwrap();
    if exhausted { assert_ne!(heap_type(&a), D3D12_HEAP_TYPE_GPU_UPLOAD); }
    else { assert_eq!(heap_type(&a), if software_backing() { D3D12_HEAP_TYPE_UPLOAD } else { D3D12_HEAP_TYPE_GPU_UPLOAD }); }
    reader.record(&list, &a, ag, 0);
    list.defer(Box::new(move || {
        // SAFETY: source stays alive through the synchronous submission.
        unsafe { (pointer as *mut u32).write(0x7654_3210); }
    }));
    let (b, bg) = list.constants_held(pointer as *const u8, 256, (0, 0)).unwrap();
    assert_ne!(ag, bg, "CPU write invalidates constant snapshot sharing");
    reader.record(&list, &b, bg, 1);
    list.close();
    assert_eq!(host.log_messages(), None);
    host.execute(&[&list]);
    assert_eq!(host.log_messages(), None);
    assert_eq!([reader.word(0), reader.word(1)], [0x1234_5678, 0x7654_3210]);
    assert_eq!(list.gpu_constants.lock().unwrap().bytes() != 0, !exhausted);
    list.release_scratch();
    assert_eq!(list.gpu_constants.lock().unwrap().bytes(), 0);
}
