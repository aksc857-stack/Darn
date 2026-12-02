//! Synthetic table snapshots across a shader write. Exercises State::tables,
//! including its unchanged-record cache, and the normal submission prelude.
//! No title bytes or physical adapter are used by these explicit rig tests.
use super::*;
use windows::core::s;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory4, IDXGIAdapter1};

#[test]
#[ignore = "own software process: WARP=1, DEBUG=1, ERROR_ABORT=1, TABLE_COPY=0 or2, CARD_BUFFERS=0 (DARNER_ prefix)"]
fn a_cached_table_reads_a_shader_write_after_its_first_read() {
    table_readbacks(true, false, false, false, false);
}

#[test]
#[ignore = "same software-only configuration as the cached table write regression"]
fn a_read_only_cached_table_keeps_its_gpu_snapshot() {
    table_readbacks(false, false, false, false, false);
}

#[test]
#[ignore = "same software-only configuration as the cached table write regression"]
fn a_later_recorded_writer_submitted_first_precedes_the_snapshot() {
    table_readbacks(true, true, false, false, false);
}

#[test]
#[ignore = "same software-only configuration as the cached table write regression"]
fn two_tables_sharing_a_snapshot_observe_a_later_write() {
    table_readbacks(true, false, true, false, false);
}

#[test]
#[ignore = "same software-only configuration as the cached table write regression"]
fn a_restored_typed_view_keeps_its_format_and_nonzero_offset() {
    table_readbacks(true, false, false, true, false);
}

#[test]
#[ignore = "same software-only configuration as the cached table write regression"]
fn growing_the_ring_preserves_descriptors_already_recorded() {
    table_readbacks(false, false, false, false, true);
}

fn table_readbacks(writes: bool, late_writer: bool, separate_tables: bool, typed: bool, grow: bool) {
    assert!(crate::switch::on("DARNER_D3D12_WARP")
        && crate::switch::on("DARNER_D3D12_DEBUG")
        && crate::switch::on("DARNER_D3D12_ERROR_ABORT"));
    let mode = crate::host::card_copy::mode();
    assert!(matches!(mode, 0 | 2));
    let host = crate::host::host().expect("software host");
    // SAFETY: read-only identity query before constructing the workload.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        assert_ne!(adapter.GetDesc1().unwrap().Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0);
    }
    const FIRST: u32 = 0x1357_2468;
    const SECOND: u32 = 0x2468_1357;
    let source = crate::resource::test_buffer(256);
    let (title, _) = crate::resource::buffer_bytes(source).unwrap();
    // SAFETY: this synthetic resource owns 256 committed bytes.
    unsafe { title.write_bytes(0, 256); title.add(16).cast::<u32>().write(FIRST); }
    let address = title as u64;
    let shadow = crate::shadow::find(address, 256).unwrap();
    assert!(shadow.read_over_bus(), "this test must exercise the CPU-visible source path");
    if mode == 2 {
        let bounds = host.new_list().unwrap();
        assert!(bounds.card_copy(&shadow, address + 252, 16, 4).is_none(), "copy crosses the source end");
        assert!(bounds.card_copy(&shadow, address - 1, 4, 4).is_none(), "copy starts before the source");
        assert_eq!(bounds.card_view_status(), (0, 0, 0));
    }
    let heap_desc = [0u32, 64, 1, 1, 0, 0, 0, 0];
    let mut heap = std::ptr::null();
    assert_eq!(crate::descriptor::create_heap(std::ptr::null(), heap_desc.as_ptr().cast(),
        &crate::object::IUNKNOWN, &mut heap), crate::object::S_OK);
    let console_heap = crate::descriptor::heap(heap);
    let table = console_heap.start;
    let resource = [1u32, 0, 0, 0, 256, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 4, 0];
    let mut desc = [0u32; 16];
    let (format, first, raw) = if typed {
        (windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT.0 as u32, 8, 0)
    } else { (39, 4, 1) };
    desc[..10].copy_from_slice(&[format, 1, 5768, 0, first, 0, 4, 0, raw, 0]);
    desc[10] = address as u32;
    desc[11] = (address >> 32) as u32;
    crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, table);
    // A CBV forces the production snapshot-table path; its bytes are unused
    // by these shaders. The SRV beside it is the buffer whose ordering matters.
    crate::descriptor::create_cbv(std::ptr::null(), &[address as u32, (address >> 32) as u32, 256, 0], table + 32);
    if separate_tables {
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, table + 64);
        crate::descriptor::create_cbv(std::ptr::null(), &[address as u32, (address >> 32) as u32, 256, 0], table + 96);
    }
    let views = console_heap.host().unwrap();
    let used = |kind, offset| UsedResource { kind, root: RootType::Table,
        table_offset_dwords: offset, lower_bound: 0, stride: 0, dwords: 8, user_data: 0, slot: 0 };
    let plan = TablePlan::new(&[used(ResourceType::Srv, 0), used(ResourceType::Cbv, 8)], &[]);
    let code = r#"
ByteAddressBuffer input : register(t0);
RWByteAddressBuffer output : register(u0);
RWByteAddressBuffer writable : register(u1);
cbuffer Args : register(b1) { uint offset; }
#define ROOT "DescriptorTable(SRV(t0,flags=DESCRIPTORS_VOLATILE|DATA_VOLATILE),CBV(b0,flags=DESCRIPTORS_VOLATILE)),UAV(u0),UAV(u1),RootConstants(num32BitConstants=1,b1)"
[RootSignature(ROOT)] [numthreads(1,1,1)] void read_value() { output.Store(offset, input.Load(0)); }
[RootSignature(ROOT)] [numthreads(1,1,1)] void write_value() { writable.Store(0, 0x24681357); }
"#;
    let code = if typed { code.replace("ByteAddressBuffer input", "Buffer<uint> input") } else { code.to_owned() };
    let read = crate::host::compile(&code, s!("read_value"), s!("cs_5_1")).unwrap();
    let write = crate::host::compile(&code, s!("write_value"), s!("cs_5_1")).unwrap();
    let (output, result) = host.shared_buffer(256).unwrap();
    let growth_source = grow.then(|| crate::resource::test_buffer(128 << 10));
    let initial = host.new_list().unwrap();
    let earlier = host.new_list().unwrap();
    let list = host.new_list().unwrap();
    let mut state = State::default();
    state.set_heaps(&[heap]);
    state.set_table(true, 0, table);
    STORES.set(false);
    CARD_TABLE.set(mode != 0);
    // SAFETY: synthetic shaders, live resources and sized CPU mappings. All
    // objects are retained through the synchronous software submission.
    unsafe {
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &read).unwrap();
        let pipeline = |code: &[u8]| -> ID3D12PipelineState {
            host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            }).unwrap()
        };
        let reading = pipeline(&read);
        let writing = pipeline(&write);
        // Keep the source in a known read state across the prelude and main
        // list in one submission; the snapshot's COPY_SOURCE access is legal.
        initial.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer,
            D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_GENERIC_READ)]);
        initial.close();
        result.write_bytes(0, 256);
        list.list.SetDescriptorHeaps(&[Some(views.heap.clone())]);
        list.list.SetComputeRootSignature(&root);
        list.list.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
        list.list.SetComputeRootUnorderedAccessView(2, shadow.gpu(address + 16));
        let first = state.tables(&list, &plan, true);
        let index = first.iter().find(|(slot, _)| *slot == 0).unwrap().1 / 32;
        if mode == 2 { assert_eq!(list.card_ring_bytes(), 64 << 10, "small tables must not reserve the full 1 MiB limit"); }
        let second_index = if separate_tables {
            state.set_table(true, 0, table + 64);
            let other = state.tables(&list, &plan, true);
            let other = other.iter().find(|(slot, _)| *slot == 0).unwrap().1 / 32;
            assert_ne!(index, other, "two independent cached tables share the source");
            other
        } else { index };
        list.list.SetComputeRootDescriptorTable(0, views.gpu_handle(index));
        list.list.SetPipelineState(&reading);
        list.list.SetComputeRoot32BitConstant(3, 0, 0);
        list.list.Dispatch(1, 1, 1);
        if let Some(extra) = growth_source {
            let (bytes, _) = crate::resource::buffer_bytes(extra).unwrap();
            bytes.write_bytes(0x5a, 128 << 10);
            for i in 0..17 {
                let base = bytes.add(i * 4096) as u64;
                let mut large_desc = desc;
                large_desc[4] = 0;
                large_desc[6] = 1024;
                large_desc[10] = base as u32;
                large_desc[11] = (base >> 32) as u32;
                let mut large_resource = resource;
                large_resource[4] = 128 << 10;
                let other = table + (i as u64 + 1) * 64;
                crate::descriptor::create_placed_srv(std::ptr::null(), &large_resource, &large_desc, other);
                crate::descriptor::create_cbv(std::ptr::null(), &[address as u32, (address >> 32) as u32, 256, 0], other + 32);
                state.set_table(true, 0, other);
                assert_eq!(state.tables(&list, &plan, true).len(), 1);
            }
            state.set_table(true, 0, table);
            if mode == 2 { assert_eq!(list.card_ring_bytes(), 128 << 10, "the recording can grow past its initial capacity"); }
        }
        let write_to = |target: &HostList| {
            shadow.gpu_writes(target, address + 16, 4);
            target.list.SetComputeRootSignature(&root);
            target.list.SetComputeRootUnorderedAccessView(2, shadow.gpu(address + 16));
            target.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer,
                D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            target.list.SetPipelineState(&writing);
            target.list.Dispatch(1, 1, 1);
            target.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_GENERIC_READ)]);
        };
        if writes && !late_writer { write_to(&list); }
        list.list.ResourceBarrier(&[crate::host::uav_barrier(&output)]);
        let second = state.tables(&list, &plan, true);
        assert_eq!(second.iter().find(|(slot, _)| *slot == 0).unwrap().1 / 32, second_index,
            "exercise the unchanged table, not a newly created descriptor");
        list.list.SetComputeRootDescriptorTable(0, views.gpu_handle(second_index));
        list.list.SetPipelineState(&reading);
        list.list.SetComputeRoot32BitConstant(3, 4, 0);
        list.list.Dispatch(1, 1, 1);
        list.close();
        if late_writer { write_to(&earlier); }
        earlier.close();
        let copy_count = 1 + if grow { 17 } else { 0 };
        let view_count = copy_count + usize::from(separate_tables);
        assert_eq!(list.card_view_status(), if mode == 2 { (copy_count, view_count, 0) } else { (0, 0, 0) });
        if mode == 2 {
            assert_eq!(crate::object::slot::<extern "system" fn(This) -> u32>(heap, 0x10)(heap), view_count as u32,
                "snapshot records must retain the console heap after its owner releases it");
        }
        assert_eq!(host.log_messages(), None);
        eprintln!("submitting cached table read/write/read, snapshot mode {mode}");
        if late_writer { host.execute(&[&initial, &earlier, &list]); }
        else { host.execute(&[&initial, &list]); }
        assert_eq!(host.log_messages(), None);
        let actual = std::slice::from_raw_parts(result.cast::<u32>(), 2).to_vec();
        eprintln!("cached table read/write/read: {actual:x?}");
        let mask = if typed { 0xffff } else { u32::MAX };
        assert_eq!(actual, [if late_writer { SECOND } else { FIRST }, if writes { SECOND } else { FIRST }].map(|v| v & mask),
            "cached table must observe shader writes in submission order");
        assert_eq!(list.card_view_status(), if mode == 2 { (copy_count, view_count, if writes { view_count } else { 0 }) } else { (0, 0, 0) });
        for slot in [index, second_index] {
            assert_eq!(views.shows(slot, &shadow.buffer), Some(mode == 0 || writes),
                "retained-resource metadata must describe the descriptor actually used");
        }
        drop(state);
        if mode == 0 { crate::object::slot::<extern "system" fn(This) -> u32>(heap, 0x10)(heap); }
        crate::object::slot::<extern "system" fn(This) -> u32>(source, 0x10)(source);
        if let Some(extra) = growth_source { crate::object::slot::<extern "system" fn(This) -> u32>(extra, 0x10)(extra); }
    }
}
