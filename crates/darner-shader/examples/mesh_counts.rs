//! CPU-only inventory of mesh allocation requests in external containers.
//!
//! Reports declared limits and M0 values proved constant by a small, conservative
//! scalar SSA evaluator. Unknown operations, memory reads and cyclic joins stay
//! unknown. A constant is not proof that moving an allocation or barrier is safe.
//! This tool never changes a shader, emits disassembly, or creates a GPU device.
//! Keep its CSV outside the repository, like all title-derived analysis.

use std::collections::{BTreeSet, HashMap, HashSet};
use darner_shader::{Container, FourCC, HwStage, gfx10::{Fields, Operand}, ir::{self, Inst, Program, Reg, Value}, native::StageIo, native_programs};

#[derive(Clone, Copy)]
enum Def<'a> { Instruction(&'a Inst, Reg), Phi(&'a [Value]) }

struct Constants<'a> {
    defs: HashMap<Value, Def<'a>>,
    cache: HashMap<Value, Option<u32>>,
    active: HashSet<Value>,
}

impl<'a> Constants<'a> {
    fn new(program: &'a Program) -> Self {
        let mut defs = HashMap::new();
        for block in &program.blocks {
            for phi in &block.phis { defs.insert(phi.value, Def::Phi(&phi.args)); }
            for inst in &block.insts {
                for &(reg, value) in &inst.writes { defs.insert(value, Def::Instruction(inst, reg)); }
            }
        }
        Self { defs, cache: HashMap::new(), active: HashSet::new() }
    }

    fn operand(&mut self, inst: &Inst, operand: &Operand) -> Option<u32> {
        match *operand {
            Operand::Literal(k) => Some(k),
            Operand::Const(k @ 128..=192) => Some(u32::from(k - 128)),
            Operand::Const(k @ 193..=208) => Some((192i32 - i32::from(k)) as u32),
            Operand::Scalar { code:125, .. } => Some(0),
            Operand::Scalar { code, dwords:1 } => self.value(inst.read(Reg::S(code))?),
            _ => None,
        }
    }

    fn value(&mut self, value: Value) -> Option<u32> {
        if let Some(answer) = self.cache.get(&value) { return *answer; }
        if self.active.len() >= 128 || !self.active.insert(value) { return None; }
        let answer = match self.defs.get(&value).copied() {
            Some(Def::Phi(args)) => {
                let first = args.first().and_then(|&v| self.value(v));
                first.filter(|&known| args.iter().all(|&v| self.value(v) == Some(known)))
            }
            Some(Def::Instruction(inst, reg)) => self.instruction(inst, reg),
            None => None,
        };
        self.active.remove(&value);
        self.cache.insert(value, answer);
        answer
    }

    fn instruction(&mut self, inst: &Inst, reg: Reg) -> Option<u32> {
        let Fields::Sop { dst:Some(Operand::Scalar { code, dwords:1 }), src, imm } = &inst.fields else { return None };
        if reg != Reg::S(*code) { return None; }
        if inst.name() == "s_movk_i32" { return imm.map(|k| i32::from(k as i16) as u32); }
        let a = self.operand(inst, src.first()?)?;
        match inst.name() {
            "s_mov_b32" => return Some(a),
            "s_not_b32" => return Some(!a),
            _ => {}
        }
        let b = self.operand(inst, src.get(1)?)?;
        Some(match inst.name() {
            "s_add_u32" | "s_add_i32" => a.wrapping_add(b),
            "s_sub_u32" | "s_sub_i32" => a.wrapping_sub(b),
            "s_mul_i32" => a.wrapping_mul(b),
            "s_and_b32" => a & b,
            "s_or_b32" => a | b,
            "s_xor_b32" => a ^ b,
            "s_andn2_b32" => a & !b,
            "s_orn2_b32" => a | !b,
            "s_lshl_b32" => a << (b & 31),
            "s_lshr_b32" => a >> (b & 31),
            "s_ashr_i32" => ((a as i32) >> (b & 31)) as u32,
            "s_min_u32" => a.min(b),
            "s_max_u32" => a.max(b),
            "s_cselect_b32" if a == b => a,
            _ => return None,
        })
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let folder = std::fs::canonicalize(std::env::args_os().nth(1).ok_or("expected external container directory")?)?;
    let repository = std::fs::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))?;
    if folder.starts_with(repository) { return Err("containers must be outside the repository".into()); }
    let mut files = std::fs::read_dir(folder)?.collect::<Result<Vec<_>, _>>()?
        .into_iter().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "cdxil")).collect::<Vec<_>>();
    files.sort();
    println!("hash,program,threads,max_vertices,max_primitives,allocation_sites,constant_sites,distinct_constants,m0_constant,status");
    for file in files {
        if std::fs::metadata(&file)?.len() > 64 << 20 { return Err("input exceeds64MiB".into()); }
        let bytes = std::fs::read(file)?;
        let hash = blake3::hash(&bytes).to_hex();
        let container = Container::parse(&bytes)?;
        let Some(part) = container.part(FourCC::DXIL).or(container.part(FourCC::ACCC)) else { continue };
        for (index, native) in native_programs(part.data)?.iter().enumerate() {
            let StageIo::Ms(mesh) = &native.io else { continue };
            if native.stage != HwStage::Ms { continue; }
            // Mesh programs have no pixel export patch; their stored code is
            // exactly the byte stream the translator sends to the IR builder.
            let program = match ir::build(&native.code, native.wave64, native.vgprs) {
                Ok(p) => p,
                Err(e) => { eprintln!("{}: {e}", &hash[..16]); continue; }
            };
            let mut constants = Constants::new(&program);
            let mut sites = 0;
            let mut known = 0;
            let mut values = BTreeSet::new();
            for block in &program.blocks { for inst in &block.insts {
                if inst.name() != "s_sendmsg" || !matches!(inst.fields, Fields::Sopp { imm } if imm & 15 == 9) { continue; }
                sites += 1;
                if let Some(value) = inst.read(Reg::S(ir::M0)).and_then(|v| constants.value(v)) {
                    known += 1;
                    values.insert(value);
                }
            }}
            let exact = sites > 0 && known == sites && values.len() == 1;
            let value = if exact { format!("{:08x}", values.first().expect("one value")) } else { String::new() };
            println!("{},{index},{},{},{},{sites},{known},{},{value},{}", &hash[..16], mesh.threads,
                mesh.max_vertices, mesh.max_primitives, values.len(), if exact {"constant"} else {"not_proved"});
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use darner_shader::gfx10::{Encoding, Instruction};

    fn instruction(name: &str, src: Vec<Operand>, output: Value, reads: Vec<(Reg,Value)>) -> Inst {
        let encoding = if src.len() == 1 { Encoding::Sop1 } else { Encoding::Sop2 };
        let opcode = (0..256).find(|&n| Instruction::new(0,encoding,n,vec![]).name() == Some(name)).unwrap();
        Inst { machine:Instruction::new(0,encoding,opcode,vec![]),
            fields:Fields::Sop { dst:Some(Operand::Scalar {code:124,dwords:1}),src,imm:None },
            reads,writes:vec![(Reg::S(124),output)] }
    }

    fn program(insts: Vec<Inst>, phis: Vec<ir::Phi>) -> Program {
        Program { wave64:false,vgprs:0,inputs:vec![],blocks:vec![ir::Block {
            offset:0,preds:vec![],phis,insts,exit:ir::Exit::End }] }
    }

    #[test]
    fn scalar_constants_propagate_but_inputs_and_cyclic_or_disagreeing_joins_do_not() {
        let p = program(vec![
            instruction("s_mov_b32",vec![Operand::Literal(7)],Value(0),vec![]),
            instruction("s_or_b32",vec![Operand::Scalar {code:124,dwords:1},Operand::Literal(4096)],Value(1),vec![(Reg::S(124),Value(0))]),
        ],vec![
            ir::Phi {reg:Reg::S(124),value:Value(2),args:vec![Value(1),Value(1)]},
            ir::Phi {reg:Reg::S(124),value:Value(3),args:vec![Value(0),Value(1)]},
            ir::Phi {reg:Reg::S(124),value:Value(4),args:vec![Value(4),Value(1)]},
            ir::Phi {reg:Reg::S(124),value:Value(5),args:vec![Value(1),Value(99)]},
        ]);
        let mut c=Constants::new(&p);
        assert_eq!(c.value(Value(2)),Some(4103));
        for value in [3,4,5,99] { assert_eq!(c.value(Value(value)),None); }
    }

    #[test]
    fn scalar_wrap_and_shift_mask_match_dword_arithmetic() {
        let p=program(vec![
            instruction("s_add_u32",vec![Operand::Literal(u32::MAX),Operand::Const(129)],Value(0),vec![]),
            instruction("s_lshl_b32",vec![Operand::Const(129),Operand::Const(160)],Value(1),vec![]),
            instruction("s_ashr_i32",vec![Operand::Literal(0x8000_0000),Operand::Const(159)],Value(2),vec![]),
        ],vec![]);
        let mut c=Constants::new(&p);
        assert_eq!(c.value(Value(0)),Some(0));
        assert_eq!(c.value(Value(1)),Some(1));
        assert_eq!(c.value(Value(2)),Some(u32::MAX));
    }
}
