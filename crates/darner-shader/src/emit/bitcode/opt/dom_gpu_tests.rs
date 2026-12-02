//! Execute synthetic branch and loop shaders with the DOM_LOADS pass off/on.
//! The CPU graph checks cover invalidation; these use real annotated handles,
//! DXIL validation and strict WARP, including mutable UAV reads which must
//! never be replaced by an earlier read. No title data or hardware adapter.

use super::*;
use crate::emit::{HostShader, host::{Dispatch, Host, Root}, shader::Shader};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case { ReadOnly, Barrier, Uav, Loop }

fn load(s: &mut Shader, b: usize, handle: V, offset: V) -> V {
    let result = s.m.named_struct("dx.types.ResRet.i32", vec![s.t.i32; 5]);
    let (undef, mask, align) = (s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
    let loaded = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, result, 139, &[handle, offset, undef, mask, align]);
    s.m.extract(b, loaded, 0)
}

fn store(s: &mut Shader, b: usize, handle: V, offset: V, value: V) {
    let (undef, mask, align) = (s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
    s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140,
        &[handle, offset, undef, value, undef, undef, undef, mask, align]);
}

fn fence(s: &mut Shader, b: usize) {
    let mode = s.m.i32(2); // Global UAV memory fence, no group rendezvous in a divergent branch.
    s.op(b, "barrier", Attr::NoUnwind, s.t.void, 80, &[mode]);
}

fn program(case: Case, passes: u32) -> (HostShader, usize) {
    use crate::emit::shader::ROOT_BUFFER_INDICES_HERE;
    struct Reset(Option<bool>);
    impl Drop for Reset { fn drop(&mut self) { ROOT_BUFFER_INDICES_HERE.set(self.0); } }
    let _reset = Reset(ROOT_BUFFER_INDICES_HERE.replace(Some(false)));
    let mut s = Shader::new(false);
    s.threads = Some([4, 1, 1]);
    let entry = s.entry;
    let srv = s.root_srv_handle(0);
    let uav = s.root_uav_handle(1);
    let zero = s.m.i32(0);
    let one = s.m.i32(1);
    let four = s.m.i32(4);
    let sixteen = s.m.i32(16);
    let tid = s.op(entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
    let input = s.m.bin(entry, Bin::Mul, tid, four);
    let base = s.m.bin(entry, Bin::Mul, tid, sixteen);
    let eight = s.m.i32(8);
    let output = s.m.bin(entry, Bin::Add, base, eight);

    if case == Case::Loop {
        let head = s.m.new_block();
        let exit = s.m.new_block();
        s.m.terminate(entry, Term::Br(head));
        let iter = s.m.phi(head, s.t.i32);
        let old = load(&mut s, head, uav, base);
        let new = s.m.bin(head, Bin::Add, old, one);
        store(&mut s, head, uav, base, new);
        fence(&mut s, head);
        let next = s.m.bin(head, Bin::Add, iter, one);
        let three = s.m.i32(3);
        let more = s.m.cmp(head, pred::IULT, next, three);
        s.m.terminate(head, Term::CondBr(more, head, exit));
        s.m.set_phi(iter, vec![(zero, entry), (next, head)]);
        let last = load(&mut s, exit, uav, base);
        store(&mut s, exit, uav, output, last);
        s.m.terminate(exit, Term::Ret);
    } else {
        let (source, offset) = if case == Case::Uav { (uav, base) } else { (srv, input) };
        let first = load(&mut s, entry, source, offset);
        let bit = s.m.bin(entry, Bin::And, tid, one);
        let even = s.m.cmp(entry, pred::EQ, bit, zero);
        let then = s.m.new_block();
        let other = s.m.new_block();
        let join = s.m.new_block();
        s.m.terminate(entry, Term::CondBr(even, then, other));
        if case == Case::Barrier {
            let marker = s.m.i32(0x51);
            let at = s.m.bin(then, Bin::Add, base, four);
            store(&mut s, then, uav, at, marker);
            fence(&mut s, then);
        } else if case == Case::Uav {
            let next = s.m.bin(then, Bin::Add, first, one);
            store(&mut s, then, uav, base, next);
            fence(&mut s, then);
        }
        let read_then = load(&mut s, then, source, offset);
        s.m.terminate(then, Term::Br(join));
        let value_other = s.m.bin(other, Bin::Add, first, one);
        s.m.terminate(other, Term::Br(join));
        let value = s.m.phi(join, s.t.i32);
        s.m.set_phi(value, vec![(read_then, then), (value_other, other)]);
        let last = load(&mut s, join, source, offset);
        let sum = s.m.bin(join, Bin::Add, first, value);
        let sum = s.m.bin(join, Bin::Add, sum, last);
        store(&mut s, join, uav, output, sum);
        s.m.terminate(join, Term::Ret);
    }
    finish(s, crate::HwStage::Cs, passes)
}

fn finish(mut s: Shader, stage: crate::HwStage, passes: u32) -> (HostShader, usize) {
    s.m.optimise(passes);
    let reads = s.m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| {
        matches!(&s.m.insts[i as usize].op, Op::Call(f, _) if s.m.funcs[*f as usize].name.starts_with("dx.op.rawBufferLoad."))
    }).count();
    let root_srvs = s.root_srvs.iter().map(|r| r.0).collect();
    let root_uavs = s.root_uavs.iter().map(|r| r.0).collect();
    let root_buffer_indices = s.root_buffer_indices.iter().map(|r| r.0).collect();
    let shader = HostShader {
        stage, dxil: crate::emit::with_shader_opt(passes, || s.finish()),
        user_data: Vec::new(), samplers: Vec::new(), static_samplers: Vec::new(),
        root_cbvs: Vec::new(), root_srvs, root_uavs, root_buffer_indices,
        root_indexed_views: Vec::new(), ray_queries: Default::default(),
    };
    (shader, reads)
}

pub(super) fn strict_host() -> (Host, ID3D12InfoQueue) {
    assert!(std::env::var("DARNER_D3D12_DEBUG").is_ok_and(|v| v == "1"));
    let host = Host::new(true).expect("software host required");
    let info: ID3D12InfoQueue = host.device.cast().expect("strict debug layer required");
    // SAFETY: read-only actual adapter query before synthetic commands; filter
    // entries are copied by D3D12 and retain all error/corruption messages.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        assert_ne!(adapter.GetDesc1().unwrap().Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0);
        let mut ignored = [D3D12_MESSAGE_SEVERITY_WARNING, D3D12_MESSAGE_SEVERITY_INFO, D3D12_MESSAGE_SEVERITY_MESSAGE];
        info.AddRetrievalFilterEntries(&D3D12_INFO_QUEUE_FILTER {
            DenyList: D3D12_INFO_QUEUE_FILTER_DESC { NumSeverities: ignored.len() as u32,
                pSeverityList: ignored.as_mut_ptr(), ..Default::default() }, ..Default::default()
        }).unwrap();
    }
    (host, info)
}

#[test]
#[ignore = "isolated software-only process: DARNER_WARP=1, DARNER_D3D12_DEBUG=1, matching Agility/WARP, 30s deadline"]
fn dominated_loads_keep_branch_and_mutable_loop_results_on_warp() {
    let (host, info) = strict_host();
    let mut validator = crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref()).unwrap();
    let values = [7u32, 0x1020_3040, 0xffff_ffff, 0x7fc0_0001];
    for case in [Case::ReadOnly, Case::Barrier, Case::Uav, Case::Loop] {
        let mut expected = vec![0u32; 16];
        let mut initial = expected.clone();
        for (i, &value) in values.iter().enumerate() {
            if matches!(case, Case::Uav | Case::Loop) { initial[4*i] = value; }
            expected[4*i] = match case {
                Case::Uav => value.wrapping_add(u32::from(i % 2 == 0)),
                Case::Loop => value.wrapping_add(3),
                _ => 0,
            };
            expected[4*i+1] = if case == Case::Barrier && i % 2 == 0 { 0x51 } else { 0 };
            expected[4*i+2] = if case == Case::Loop { value.wrapping_add(3) }
                else { value.wrapping_mul(3).wrapping_add(if i % 2 != 0 { 1 } else if case == Case::Uav { 2 } else { 0 }) };
        }
        for passes in [DEFAULT, DEFAULT | DOM_LOADS] {
            let (mut shader, reads) = program(case, passes);
            assert_eq!(reads, if case == Case::ReadOnly && passes & DOM_LOADS != 0 { 1 } else if case == Case::Loop { 2 } else { 3 }, "{case:?} {passes}");
            validator.validate(&mut shader.dxil).unwrap();
            let (root, pipeline) = host.compute_pipeline(&shader).unwrap();
            let got = host.dispatch(&root, &pipeline, &Dispatch {
                roots: vec![(0, Root::Constants(vec![0])), (1, Root::View { srv: true, data: values.to_vec() }), (2, Root::Uav(initial.clone()))],
                views: &[], samplers: &[], groups: [1,1,1],
            }).unwrap();
            assert_eq!(got, [expected.clone()], "{case:?} passes={passes}");
            // SAFETY: retrieval after the synchronous software dispatch completed.
            assert_eq!(unsafe { info.GetNumStoredMessagesAllowedByRetrievalFilter() }, 0, "D3D12 validation error");
            eprintln!("{case:?}: passes={passes}, raw reads={reads}, exact output verified");
        }
    }
}

#[test]
#[ignore = "same isolated strict WARP process as the compute DOM_LOADS fixture"]
fn dominated_pixel_reads_preserve_both_sides_of_a_branch() {
    use crate::emit::{container::SigElement, host::Draw, shader::ROOT_BUFFER_INDICES_HERE};
    let (host, info) = strict_host();
    let element = |name: &str, kind, interp| SigElement {
        name: name.into(), index: 0, kind, comp: 9, interp,
        row: Some(0), col: 0, cols: 4, usage: 15, half: false,
    };
    let mut vs = Shader::new(false);
    vs.inputs.push(element("POSITION", 0, 0));
    vs.outputs.push(element("SV_Position", 3, 4));
    for col in 0..4 {
        let args = [vs.m.i32(0), vs.m.i32(0), vs.m.i8(col), vs.m.undef(vs.t.i32)];
        let value = vs.op(vs.entry, "loadInput.f32", Attr::ReadOnly, vs.t.f32, 4, &args);
        let args = [vs.m.i32(0), vs.m.i32(0), vs.m.i8(col), value];
        vs.op(vs.entry, "storeOutput.f32", Attr::NoUnwind, vs.t.void, 5, &args);
    }
    vs.m.terminate(vs.entry, Term::Ret);
    let (mut vs, _) = finish(vs, crate::HwStage::Vs, DEFAULT);
    let mut validator = crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref()).unwrap();
    validator.validate(&mut vs.dxil).unwrap();
    for passes in [DEFAULT, DEFAULT | DOM_LOADS] {
        struct Reset(Option<bool>);
        impl Drop for Reset { fn drop(&mut self) { ROOT_BUFFER_INDICES_HERE.set(self.0); } }
        let reset = Reset(ROOT_BUFFER_INDICES_HERE.replace(Some(true)));
        let mut ps = Shader::new(true);
        let buffer = ps.root_srv_handle(0);
        drop(reset);
        ps.inputs.push(element("SV_Position", 3, 4));
        ps.outputs.push(element("SV_Target", 16, 0));
        let entry = ps.entry;
        let zero = ps.m.i32(0);
        let args = [zero, zero, ps.m.i8(0), ps.m.undef(ps.t.i32)];
        let x = ps.op(entry, "loadInput.f32", Attr::ReadOnly, ps.t.f32, 4, &args);
        let two = ps.m.f32(2.0f32.to_bits());
        let left = ps.m.cmp(entry, pred::OLT, x, two);
        let first_bits = load(&mut ps, entry, buffer, zero);
        let first = ps.m.cast(entry, Cast::Bitcast, first_bits, ps.t.f32);
        let (then, other, join) = (ps.m.new_block(), ps.m.new_block(), ps.m.new_block());
        ps.m.terminate(entry, Term::CondBr(left, then, other));
        let then_bits = load(&mut ps, then, buffer, zero);
        let then_value = ps.m.cast(then, Cast::Bitcast, then_bits, ps.t.f32);
        ps.m.terminate(then, Term::Br(join));
        let other_value = ps.m.bin(other, Bin::Mul, first, two);
        ps.m.terminate(other, Term::Br(join));
        let mid = ps.m.phi(join, ps.t.f32);
        ps.m.set_phi(mid, vec![(then_value, then), (other_value, other)]);
        let last_bits = load(&mut ps, join, buffer, zero);
        let last = ps.m.cast(join, Cast::Bitcast, last_bits, ps.t.f32);
        let sum = ps.m.bin(join, Bin::Add, first, mid);
        let sum = ps.m.bin(join, Bin::Add, sum, last);
        let channels = [sum, ps.m.f32(0), ps.m.f32(0), ps.m.f32(1.0f32.to_bits())];
        for (col, value) in channels.into_iter().enumerate() {
            let args = [zero, zero, ps.m.i8(col as u8), value];
            ps.op(join, "storeOutput.f32", Attr::NoUnwind, ps.t.void, 5, &args);
        }
        ps.m.terminate(join, Term::Ret);
        let (mut ps, reads) = finish(ps, crate::HwStage::Ps, passes);
        assert_eq!(reads, if passes & DOM_LOADS != 0 { 1 } else { 3 });
        validator.validate(&mut ps.dxil).unwrap();
        let (root, pipeline) = host.pipeline(&vs, &ps).unwrap();
        let pixels = host.draw(&root, &pipeline, &Draw {
            roots: vec![(0, Root::Constants(vec![0])), (1, Root::Constants(vec![0])),
                (2, Root::IndexedBuffer(vec![0.125f32.to_bits()]))],
            textures: &[], samplers: &[], vertices: &[-1.,-1.,0.,1., 3.,-1.,0.,1., -1.,3.,0.,1.],
            stride: 16, size: (4,4), mesh_groups: 0,
        }).unwrap();
        let expected: Vec<_> = (0..16).map(|i| [if i % 4 < 2 { 0.375 } else { 0.5 }, 0., 0., 1.]).collect();
        assert_eq!(pixels, expected, "passes={passes}");
        // SAFETY: retrieval after the synchronous software draw completed.
        assert_eq!(unsafe { info.GetNumStoredMessagesAllowedByRetrievalFilter() }, 0, "D3D12 validation error");
        eprintln!("pixel: passes={passes}, raw reads={reads}, 16 exact pixels verified");
    }
}
