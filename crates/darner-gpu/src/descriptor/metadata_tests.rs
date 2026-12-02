//! Synthetic metadata checks in a strict, bounded process. Software mode uses
//! upload backing for allocator/descriptor tests; separately admitted hardware
//! mode verifies GPU_UPLOAD and reads values through a shader, never the BAR.
use super::*;
use super::super::{HostHeap, VIEW_ADDRESSES_OFFSET, VIEW_TAG, View};
use crate::host::{host, compile, uav_barrier};
use windows::core::s;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4};

fn checked_host() -> &'static Host {
    assert!(crate::switch::on("DARNER_D3D12_DEBUG") && crate::switch::on("DARNER_D3D12_ERROR_ABORT"));
    assert!(on());
    let hardware = crate::switch::on("DARNER_GPU_VIEW_METADATA_TEST_HARDWARE");
    if hardware {
        assert!(!software_backing());
        let expected = std::env::var("DARNER_CAPABILITY_ADAPTER").expect("expected physical adapter");
        assert!(!expected.is_empty() && crate::streamline::adapter_name().is_some_and(|n| n.contains(&expected)));
    } else {
        assert!(crate::switch::on("DARNER_D3D12_WARP") && software_backing());
    }
    let host = host().expect("fixture host");
    // SAFETY: read-only queries of the actual device before the workload.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        assert_eq!(adapter.GetDesc1().unwrap().Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0, !hardware);
    }
    if hardware { assert!(host.mapped_card_memory()); }
    host
}

fn heap_type(buffer: &ID3D12Resource) -> D3D12_HEAP_TYPE {
    let mut props = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: a live resource and correctly sized output.
    unsafe { buffer.GetHeapProperties(Some(&mut props), None).unwrap(); }
    props.Type
}

fn read_words(host: &Host, buffer: &ID3D12Resource, offsets: &[u32]) -> Vec<u32> {
    assert!(!offsets.is_empty() && offsets.len() <= 64);
    let code = compile(r#"
ByteAddressBuffer source : register(t0);
RWByteAddressBuffer result : register(u0);
cbuffer Args : register(b0) { uint inputOffset; uint outputOffset; }
[RootSignature("SRV(t0,flags=DATA_VOLATILE),UAV(u0),RootConstants(num32BitConstants=2,b0)")]
[numthreads(1,1,1)] void main() { result.Store(outputOffset, source.Load(inputOffset)); }
"#, s!("main"), s!("cs_5_1")).unwrap();
    let (output, data) = host.shared_buffer(256).unwrap();
    let list = host.new_list().unwrap();
    list.keep(buffer);
    list.keep(&output);
    // SAFETY: synthetic shader, live resources and bounded word offsets; all
    // objects and mappings outlive the synchronous execution and readback.
    unsafe {
        let width = buffer.GetDesc().Width;
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
        let pipeline: ID3D12PipelineState = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        }).unwrap();
        list.list.SetComputeRootSignature(&root);
        list.list.SetPipelineState(&pipeline);
        list.list.SetComputeRootShaderResourceView(0, buffer.GetGPUVirtualAddress());
        list.list.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
        for (i, &offset) in offsets.iter().enumerate() {
            assert!(u64::from(offset) + 4 <= width && offset % 4 == 0);
            list.list.SetComputeRoot32BitConstant(2, offset, 0);
            list.list.SetComputeRoot32BitConstant(2, i as u32 * 4, 1);
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[uav_barrier(&output)]);
        }
        list.close();
        assert_eq!(host.log_messages(), None);
        host.execute(&[&list]);
        assert_eq!(host.log_messages(), None);
        (0..offsets.len()).map(|i| data.cast::<u32>().add(i).read_volatile()).collect()
    }
}

#[test]
fn failed_allocations_release_reserved_budget_and_oversize_is_rejected() {
    assert_eq!(charged(0), None);
    assert_eq!(charged(u64::MAX), None);
    assert_eq!(charged(1), Some(ALIGN));
    assert_eq!(charged(ALIGN), Some(ALIGN));
    assert_eq!(charged(ALIGN + 1), Some(2 * ALIGN));
    let pool = Mutex::new(Pool::new(ALIGN));
    assert!(take(&pool, ALIGN + 1, |_| panic!("oversized allocation reached driver")).is_none());
    assert!(take(&pool, 1, |_| {
        assert_eq!(pool.lock().unwrap().bytes(), ALIGN);
        assert!(take(&pool, 1, |_| panic!("concurrent reservation exceeded cap")).is_none());
        None
    }).is_none());
    assert_eq!(pool.lock().unwrap().bytes(), 0);
    assert!(take(&pool, ALIGN, |_| None).is_none());
    assert_eq!(pool.lock().unwrap().bytes(), 0);
}

#[test]
fn publication_cache_has_bounded_storage_and_keeps_heaps_independent() {
    assert!(WriteCache::new(0).is_none());
    assert!(WriteCache::new(usize::MAX).is_none());
    let a = WriteCache::new(2).unwrap();
    assert!(a.same(0, 0));
    a.published(0, u64::MAX);
    assert!(a.same(0, u64::MAX));
    assert!(!a.same(2, 0));
    a.published(2, 12);
    let b = WriteCache::new(2).unwrap();
    assert!(b.same(0, 0), "a new heap must not inherit another heap's publication cache");
    a.published(0, 0);
    assert!(a.same(0, 0));
    a.word_published(0, 0x1234);
    assert!(a.same_word(0, 0x1234) && b.same_word(0, 0));
    assert!(!a.same_word(darner_shader::emit::SLOT_STRIDES_COUNT, 0));
}

#[test]
#[ignore = "owned strict WARP with GPU_VIEW_METADATA=1 and GPU_VIEW_METADATA_TEST_UPLOAD=1; separately admitted hardware mode available"]
fn external_resource_references_keep_the_metadata_budget_charged() {
    let host = checked_host();
    let pool = Mutex::new(Pool::new(ALIGN));
    let make = |size| if software_backing() { host.upload_buffer(size) } else { host.gpu_constants_buffer(size) };
    let (buffer, data) = take(&pool, 256, make).unwrap();
    assert_eq!(heap_type(&buffer), if software_backing() { D3D12_HEAP_TYPE_UPLOAD } else { D3D12_HEAP_TYPE_GPU_UPLOAD });
    // SAFETY: freshly allocated mapped buffer, four bytes within its extent.
    unsafe { data.cast::<u32>().write_volatile(0x1357_2468); }
    let held_by_descriptor = buffer.clone();
    drop(buffer);
    trim(&pool);
    assert_eq!(pool.lock().unwrap().bytes(), ALIGN);
    assert!(take(&pool, 256, |_| panic!("externally held resource lost its charge")).is_none());
    assert_eq!(read_words(host, &held_by_descriptor, &[0]), [0x1357_2468]);
    drop(held_by_descriptor);
    trim(&pool);
    assert_eq!(pool.lock().unwrap().bytes(), 0);
    let (next, _) = take(&pool, 256, make).unwrap();
    assert_eq!(pool.lock().unwrap().bytes(), ALIGN);
    drop(next);
    trim(&pool);
    assert_eq!(pool.lock().unwrap().bytes(), 0);
}

#[test]
#[ignore = "same owned strict software/hardware fixture as the metadata ownership test"]
fn shader_reads_metadata_updates_and_cpu_lookup_uses_current_records() {
    metadata_updates(false);
}

#[test]
#[ignore = "same owned strict software/hardware fixture as the metadata ownership test"]
fn exhausted_metadata_pool_preserves_the_original_upload_path() {
    metadata_updates(true);
}

#[test]
#[ignore = "owned strict WARP, GPU_VIEW_METADATA=1 and GPU_VIEW_METADATA_TEST_UPLOAD=1, STRIDES_WB=0"]
fn unchanged_addresses_do_not_republish_but_stale_records_and_zero_transitions_do() {
    use std::sync::atomic::Ordering::Relaxed;
    let host = checked_host();
    assert!(!crate::switch::on("DARNER_STRIDES_WB"));
    let heap = HostHeap::new(false, 2).unwrap();
    assert!(!heap.strides_wb);
    let record = |address| {
        let [i, generation] = crate::descriptor::words_for(View::Constant(address, 256));
        [VIEW_TAG, i, generation]
    };
    let first = record(0x12_3456_7800);
    let second = record(0x24_68ac_f000);
    let before = ADDRESS_STORES.load(Relaxed);
    for _ in 0..1025 {
        heap.copied_view_address_sync(0, first.as_ptr() as u64, first, false);
    }
    let repeated = ADDRESS_STORES.load(Relaxed) - before;
    eprintln!("1025 unchanged address observations produced {repeated} mapped stores");
    assert_eq!(repeated, 1, "unchanged metadata must not cross the CPU/GPU mapping again");
    heap.quick_is(0, u64::from(first[2]) << 32 | u64::from(first[1]));
    // The caller's old snapshot agrees with the published address. We must
    // still re-read the current record under the slot lock, then publish it.
    heap.copied_view_address_sync(0, second.as_ptr() as u64, first, false);
    assert_eq!(ADDRESS_STORES.load(Relaxed) - before, 2);
    let buffer = heap.strides_buffer().unwrap();
    let at = VIEW_ADDRESSES_OFFSET as u32 + 8;
    assert_eq!(read_words(host, buffer, &[at, at + 4]), [0x68ac_f000, 0x24]);
    assert_eq!(heap.quick[0].load(Relaxed), 0);
    let empty = [0u32; 3];
    heap.copied_view_address_sync(0, empty.as_ptr() as u64, second, false);
    heap.copied_view_address_sync(0, empty.as_ptr() as u64, empty, false);
    assert_eq!(ADDRESS_STORES.load(Relaxed) - before, 3);
    assert_eq!(read_words(host, buffer, &[at, at + 4]), [0, 0]);
    assert!(!heap.addressed.contains(0));
    assert_eq!(host.log_messages(), None);
}

#[test]
#[ignore = "same owned strict WARP metadata fixture; cache enabled"]
fn unchanged_stride_words_do_not_republish_and_kind_bits_and_zero_are_preserved() {
    stride_publications(false);
}

#[test]
#[ignore = "owned strict WARP, STRIDES_WB=1 and SCRATCH_WB=1; metadata allocation forced to the WB fallback"]
fn writeback_stride_comparison_preserves_format_changes_without_a_cpu_shadow() {
    stride_publications(true);
}

fn stride_publications(writeback: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let host = checked_host();
    let heap = if writeback {
        assert!(software_backing(), "this fixture is software only");
        let old = POOL.lock().unwrap().limit;
        POOL.lock().unwrap().limit = 0;
        let made = HostHeap::new(false, 2);
        POOL.lock().unwrap().limit = old;
        made.unwrap()
    } else { HostHeap::new(false, 2).unwrap() };
    assert_eq!(heap.strides_wb, writeback);
    if writeback { assert!(heap.metadata_cache.is_none()); }
    let before = STRIDE_STORES.load(Relaxed);
    let integer = 16 | darner_shader::emit::VIEW_INTEGER;
    for _ in 0..1025 { heap.write_stride(0, integer); }
    let repeated = STRIDE_STORES.load(Relaxed) - before;
    eprintln!("1025 unchanged stride observations produced {repeated} mapped stores");
    assert_eq!(repeated, 1);
    let signed = 16 | darner_shader::emit::VIEW_SIGNED;
    heap.write_stride(0, signed);
    assert_eq!(STRIDE_STORES.load(Relaxed) - before, 2, "same stride, different format bits must be published");
    assert_eq!(read_words(host, heap.strides_buffer().unwrap(), &[0]), [signed]);
    heap.write_stride(0, 0);
    heap.write_stride(0, 0);
    assert_eq!(STRIDE_STORES.load(Relaxed) - before, 3);
    assert_eq!(read_words(host, heap.strides_buffer().unwrap(), &[0]), [0]);
    assert_eq!(host.log_messages(), None);
}

fn metadata_updates(exhausted: bool) {
    let host = checked_host();
    assert!(!crate::switch::on("DARNER_STRIDES_WB"), "fixture pins upload fallback");
    struct RestoreLimit(u64);
    impl Drop for RestoreLimit {
        fn drop(&mut self) { POOL.lock().unwrap().limit = self.0; }
    }
    let _restore = {
        let mut p = POOL.lock().unwrap();
        let old = p.limit;
        if exhausted { p.limit = 0; }
        RestoreLimit(old)
    };
    let heap = HostHeap::new(false, 2).unwrap();
    assert!(!heap.strides_wb, "GPU mapping must never be used as CPU lookup memory");
    let buffer = heap.strides_buffer().unwrap();
    assert_eq!(heap_type(buffer), if software_backing() || exhausted { D3D12_HEAP_TYPE_UPLOAD } else { D3D12_HEAP_TYPE_GPU_UPLOAD });
    assert_eq!(POOL.lock().unwrap().bytes() != 0, !exhausted);
    let at = VIEW_ADDRESSES_OFFSET as u32;
    let offsets = [0, at - 4, at, at + 4, at + 8, at + 12, at + 16, at + 20, at + 24, at + 28];
    assert_eq!(read_words(host, buffer, &offsets), [0, 0, 2, 0, 0, 0, 0, 0, 0, 0]);
    let count = darner_shader::emit::SLOT_STRIDES_COUNT;
    heap.write_stride(0, 16 | darner_shader::emit::VIEW_INTEGER);
    heap.write_stride(count - 1, 32 | darner_shader::emit::VIEW_SIGNED);
    heap.write_stride(count, u32::MAX); // Must not overwrite the address header.
    let record = |address| {
        let [i, generation] = crate::descriptor::words_for(View::Constant(address, 256));
        [VIEW_TAG, i, generation]
    };
    let first = record(0x12_3456_7800);
    let second = record(0x24_68ac_f000);
    heap.copied_view_address_sync(0, first.as_ptr() as u64, first, false);
    heap.quick_is(0, u64::from(first[2]) << 32 | u64::from(first[1]));
    heap.copied_view_address_sync(0, first.as_ptr() as u64, first, false);
    assert!(heap.addressed.contains(0));
    // The record changed after the caller saw it. The non-WB path must read
    // the CPU record under its slot lock, not trust that snapshot or read VRAM.
    heap.copied_view_address_sync(0, second.as_ptr() as u64, first, false);
    heap.write_view_address(1, 0x56_789a_bc00);
    heap.write_view_address(2, u64::MAX); // Sentinel is outside the title slots.
    assert_eq!(read_words(host, buffer, &offsets), [
        16 | darner_shader::emit::VIEW_INTEGER, 32 | darner_shader::emit::VIEW_SIGNED,
        2, 0, 0x68ac_f000, 0x24, 0x789a_bc00, 0x56, 0, 0,
    ]);
    assert_eq!(heap.quick[0].load(std::sync::atomic::Ordering::Acquire), 0);
    let empty = [0u32; 3];
    heap.copied_view_address_sync(0, empty.as_ptr() as u64, first, false);
    heap.write_view_address(1, 0);
    assert!(!heap.addressed.contains(0) && !heap.addressed.contains(1));
    assert_eq!(read_words(host, buffer, &offsets[2..]), [2, 0, 0, 0, 0, 0, 0, 0]);
    drop(heap);
    trim(&POOL);
    assert_eq!(POOL.lock().unwrap().bytes(), 0);
}
