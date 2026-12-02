//! Loop-entry raw SRV reads may move only when their memory stays unchanged.
//! These synthetic programs also cover zero-trip entry, guarded reads, changing
//! addresses, UAVs, writes and barriers. The software fixture checks every word
//! with real annotated handles; it never selects a hardware adapter.

use super::*;
use crate::emit::shader::{Shader, ROOT_BUFFER_INDICES_HERE};

const LOOP_READ_BIT: u32 = LOOP_LOADS;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case { Plain, Guarded, ChangingAddress, Uav, Store, Barrier, Unknown, Volatile }

struct Fixture {
    shader: Shader,
    entry: usize,
    head: usize,
    read_block: usize,
    read: u32,
}

fn raw_read(s: &mut Shader, block: usize, handle: V, offset: V) -> (V, u32) {
    let result = s.m.named_struct("dx.types.ResRet.i32", vec![s.t.i32; 5]);
    let (undef, mask, alignment) = (s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
    let loaded = s.op(block, "rawBufferLoad.i32", Attr::ReadOnly, result, 139,
        &[handle, offset, undef, mask, alignment]);
    let V::Inst(id) = loaded else { panic!("load must be an instruction") };
    (s.m.extract(block, loaded, 0), id)
}

fn raw_write(s: &mut Shader, block: usize, handle: V, offset: V, value: V) {
    let (undef, mask, alignment) = (s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
    s.op(block, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140,
        &[handle, offset, undef, value, undef, undef, undef, mask, alignment]);
}

fn fixture(case: Case) -> Fixture {
    struct Reset(Option<bool>);
    impl Drop for Reset { fn drop(&mut self) { ROOT_BUFFER_INDICES_HERE.set(self.0); } }
    let _reset = Reset(ROOT_BUFFER_INDICES_HERE.replace(Some(false)));
    let mut s = Shader::new(false);
    s.threads = Some([4, 1, 1]);
    let entry = s.entry;
    let srv = s.root_srv_handle(0);
    let uav = s.root_uav_handle(1);
    let (zero, one, four) = (s.m.i32(0), s.m.i32(1), s.m.i32(4));
    let tid = s.op(entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
    let offset = s.m.bin(entry, Bin::Mul, tid, four);
    let enter = s.m.cmp(entry, pred::NE, tid, zero);
    let (head, exit) = (s.m.new_block(), s.m.new_block());
    s.m.terminate(entry, Term::CondBr(enter, head, exit));
    let iter = s.m.phi(head, s.t.i32);
    let acc = s.m.phi(head, s.t.i32);
    let read_block = if case == Case::Guarded { s.m.new_block() } else { head };
    let address = if case == Case::ChangingAddress { s.m.bin(head, Bin::Mul, iter, four) } else { offset };
    let source = if case == Case::Uav { uav } else { srv };
    let (value, read) = raw_read(&mut s, read_block, source, address);
    let (latch, value) = if case == Case::Guarded {
        let latch = s.m.new_block();
        let first = s.m.cmp(head, pred::EQ, iter, zero);
        s.m.terminate(head, Term::CondBr(first, read_block, latch));
        s.m.terminate(read_block, Term::Br(latch));
        let joined = s.m.phi(latch, s.t.i32);
        s.m.set_phi(joined, vec![(zero, head), (value, read_block)]);
        (latch, joined)
    } else { (head, value) };
    match case {
        Case::Store => {
            let sixteen = s.m.i32(16);
            let at = s.m.bin(latch, Bin::Add, offset, sixteen);
            let marker = s.m.i32(0x51);
            raw_write(&mut s, latch, uav, at, marker);
        }
        Case::Barrier => {
            let mode = s.m.i32(2); // UAV memory ordering, no divergent group rendezvous.
            s.op(latch, "barrier", Attr::NoUnwind, s.t.void, 80, &[mode]);
        }
        Case::Unknown => {
            let ty = s.m.func_ty(s.t.void, vec![]);
            let f = s.m.function("unknown_effect", ty, Some(Attr::NoUnwind), false);
            s.m.call(latch, f, vec![]);
        }
        Case::Volatile => {
            let p = s.m.global("volatile_test", s.t.i32, 3);
            s.m.load_volatile(latch, p);
        }
        _ => {}
    }
    let sum = s.m.bin(latch, Bin::Add, acc, value);
    let next = s.m.bin(latch, Bin::Add, iter, one);
    let more = s.m.cmp(latch, pred::IULT, next, tid);
    s.m.terminate(latch, Term::CondBr(more, head, exit));
    s.m.set_phi(iter, vec![(zero, entry), (next, latch)]);
    s.m.set_phi(acc, vec![(zero, entry), (sum, latch)]);
    let result = s.m.phi(exit, s.t.i32);
    s.m.set_phi(result, vec![(zero, entry), (sum, latch)]);
    raw_write(&mut s, exit, uav, offset, result);
    s.m.terminate(exit, Term::Ret);
    Fixture { shader: s, entry, head, read_block, read }
}

#[test]
fn guaranteed_raw_srv_read_moves_only_on_the_loop_entry_edge() {
    let mut f = fixture(Case::Plain);
    f.shader.m.optimise(LICM | LOOP_READ_BIT);
    let Some(Term::CondBr(_, preheader, exit)) = f.shader.m.blocks[f.entry].term else { panic!() };
    assert_ne!(preheader, f.head, "zero-trip entry needs a dedicated preheader");
    assert!(f.shader.m.blocks[preheader].body.contains(&f.read), "read must leave the loop");
    assert!(!f.shader.m.blocks[f.entry].body.contains(&f.read), "zero-trip lanes must not read");
    assert!(!f.shader.m.blocks[exit].body.contains(&f.read));
    assert!(!f.shader.m.blocks[f.head].body.contains(&f.read));
    f.shader.m.write();
}

#[test]
fn loop_reads_keep_guards_mutable_memory_and_varying_addresses() {
    for case in [Case::Guarded, Case::ChangingAddress, Case::Uav, Case::Store,
        Case::Barrier, Case::Unknown, Case::Volatile] {
        let mut f = fixture(case);
        f.shader.m.optimise(LICM | LOOP_READ_BIT);
        assert!(f.shader.m.blocks[f.read_block].body.contains(&f.read), "{case:?} must stay");
        f.shader.m.write();
    }
    let mut f = fixture(Case::Plain);
    f.shader.m.optimise(LICM);
    assert!(f.shader.m.blocks[f.head].body.contains(&f.read), "existing LICM is unchanged");
}

#[cfg(windows)]
#[test]
#[ignore = "isolated strict WARP: DARNER_WARP=1, DARNER_D3D12_DEBUG=1, matching Agility, 30s deadline"]
fn loop_read_motion_preserves_zero_trip_guards_and_integer_bits_on_warp() {
    use crate::emit::{HostShader, host::{Dispatch, Root}};
    let (host, info) = super::dom_gpu_tests::strict_host();
    let mut validator = crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref()).unwrap();
    let values = [7u32, 0x1020_3040, 0xffff_ffff, 0x7fc0_0001];
    for case in [Case::Plain, Case::Guarded, Case::ChangingAddress, Case::Uav, Case::Store, Case::Barrier] {
        let mut expected = vec![0u32; 8];
        let mut initial = expected.clone();
        if case == Case::Uav { initial[..4].copy_from_slice(&values); }
        for lane in 1..4 {
            expected[lane] = match case {
                Case::Guarded => values[lane],
                Case::ChangingAddress => values[..lane].iter().fold(0u32, |sum, v| sum.wrapping_add(*v)),
                _ => values[lane].wrapping_mul(lane as u32),
            };
            if case == Case::Store { expected[lane + 4] = 0x51; }
        }
        for passes in [DEFAULT, DEFAULT | LOOP_READ_BIT] {
            let mut f = fixture(case);
            f.shader.m.optimise(passes);
            let moved = !f.shader.m.blocks[f.read_block].body.contains(&f.read);
            assert_eq!(moved, case == Case::Plain && passes & LOOP_READ_BIT != 0, "{case:?} {passes}");
            let root_srvs = f.shader.root_srvs.iter().map(|r| r.0).collect();
            let root_uavs = f.shader.root_uavs.iter().map(|r| r.0).collect();
            let mut shader = HostShader {
                stage: crate::HwStage::Cs,
                dxil: crate::emit::with_shader_opt(passes, || f.shader.finish()),
                root_srvs, root_uavs, root_cbvs: Vec::new(), user_data: Vec::new(),
                samplers: Vec::new(), static_samplers: Vec::new(), root_buffer_indices: Vec::new(),
                root_indexed_views: Vec::new(), ray_queries: Default::default(),
            };
            validator.validate(&mut shader.dxil).unwrap();
            let (root, pipeline) = host.compute_pipeline(&shader).unwrap();
            let got = host.dispatch(&root, &pipeline, &Dispatch {
                roots: vec![(0, Root::Constants(vec![0])), (1, Root::View { srv: true, data: values.to_vec() }), (2, Root::Uav(initial.clone()))],
                views: &[], samplers: &[], groups: [1,1,1],
            }).unwrap();
            assert_eq!(got, [expected.clone()], "{case:?} passes={passes}");
            // SAFETY: the software dispatch completed synchronously; only retrieving diagnostics.
            assert_eq!(unsafe { info.GetNumStoredMessagesAllowedByRetrievalFilter() }, 0, "D3D12 validation error");
            eprintln!("{case:?}: passes={passes}, moved={moved}, every output word exact");
        }
    }
}
