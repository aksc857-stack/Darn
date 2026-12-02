use super::*;

#[test]
fn labels_are_bounded_valid_utf16_with_one_terminator() {
    for name in ["synthetic\0shader".to_owned(), "\u{1f332}".repeat(MAX_UNITS), "a".repeat(MAX_UNITS * 2)] {
        let label = Label::encode("dispatch", &name);
        assert!(label.0.len() <= MAX_UNITS);
        assert_eq!(label.0.last(), Some(&0));
        assert!(!label.0[..label.0.len() - 1].contains(&0));
        let text = String::from_utf16(&label.0[..label.0.len() - 1]).unwrap();
        assert!(text.starts_with("Darner / dispatch / "));
    }
}

#[test]
fn deferred_labels_own_the_original_pipeline_name() {
    let mut name = String::from("synthetic first pipeline");
    let label = Label::encode("indirect joined", &name);
    name.clear();
    name.push_str("synthetic next pipeline");
    assert_eq!(String::from_utf16(&label.0[..label.0.len() - 1]).unwrap(),
        "Darner / indirect joined / synthetic first pipeline");
}

#[test]
#[ignore = "owned strict WARP process, GPU_MARKERS=0 or 1, LATE_WAIT=0; tiny synthetic dispatches only"]
fn marked_direct_and_deferred_commands_preserve_results_and_list_reuse() {
    use super::super::{compile, host};
    use windows::core::s;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS,
        DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4};
    assert!(crate::switch::on("DARNER_D3D12_WARP"));
    assert!(crate::switch::on("DARNER_D3D12_DEBUG") && crate::switch::on("DARNER_D3D12_ERROR_ABORT"));
    let host = host().expect("strict software host");
    // SAFETY: query the actual adapter before recording any workload.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        assert_ne!(adapter.GetDesc1().unwrap().Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0);
    }
    let code = compile(r#"
RWByteAddressBuffer output : register(u0);
[RootSignature("UAV(u0)")]
[numthreads(1,1,1)] void main(uint3 id : SV_DispatchThreadID) { output.Store(id.x * 4, 31 + id.x); }
"#, s!("main"), s!("cs_5_1")).unwrap();
    let (output, data) = host.shared_buffer(256).unwrap();
    // SAFETY: synthetic bytecode, live device and mapping retained through the test.
    let (root, pipeline, signature, args) = unsafe {
        data.write_bytes(0, 256);
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
        let pipeline: ID3D12PipelineState = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        }).unwrap();
        let arg = D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, ..Default::default() };
        let mut signature: Option<ID3D12CommandSignature> = None;
        host.device.CreateCommandSignature(&D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: 12, NumArgumentDescs: 1, pArgumentDescs: &arg, NodeMask: 0,
        }, None, &mut signature).unwrap();
        let (args, args_data) = host.upload_buffer(12).unwrap();
        args_data.cast::<u32>().write(4);
        args_data.cast::<u32>().add(1).write(1);
        args_data.cast::<u32>().add(2).write(1);
        (root, pipeline, signature.unwrap(), args)
    };
    let list = host.new_list().unwrap();
    for indirect in [false, true, false] {
        // SAFETY: the mapped output is unused between synchronous executions.
        unsafe { data.write_bytes(0, 256); }
        list.keep(&output); list.keep(&args);
        // SAFETY: live objects held until synchronous execution returns.
        unsafe {
            list.list.SetComputeRootSignature(&root);
            list.list.SetPipelineState(&pipeline);
            list.list.SetComputeRootUnorderedAccessView(0, output.GetGPUVirtualAddress());
        }
        if indirect {
            use crate::indirect::merge::{Held, Run};
            let held = Held { signature: signature.clone(), buffer: args.clone(), roots: None,
                marker: Label::new("indirect joined", "synthetic deferred compute") };
            let run = Run { kind: 2, pipeline: 0, single: true, alone: false, buffer: 0,
                at: 0, step: 12, records: 1, calls: 0, rebinds: [0, 0], epoch: 0, settled: true };
            held.record(&list.list, &run);
        } else {
            let mut resolved_name = false;
            let marker = begin(&list.list, "dispatch", || { resolved_name = true; Some("synthetic direct compute") });
            assert_eq!(resolved_name, on(), "disabled markers must not resolve pipeline names");
            // SAFETY: four groups write one word each of the live 256-byte buffer.
            unsafe { list.list.Dispatch(4, 1, 1); }
            drop(marker);
        }
        list.close();
        host.execute(&[&list]);
        assert_eq!(host.log_messages(), None);
        // SAFETY: the dispatch completed before reading the mapped output.
        let words = unsafe { std::slice::from_raw_parts(data.cast::<u32>(), 4) };
        assert_eq!(words, [31, 32, 33, 34]);
        list.reset();
    }
    list.close();
    assert_eq!(host.log_messages(), None);
}
