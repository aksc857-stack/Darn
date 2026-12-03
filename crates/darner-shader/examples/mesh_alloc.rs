//! CPU-only mesh-allocation dependency report for an external shader container.
//! Unlike the constant-only inventory, retains masks, old values and phi inputs:
//! these are necessary when deciding whether a dynamic count can move. This is
//! evidence, not permission to move a load, output or thread-group barrier.
//! The report contains title-derived IR and can only be created OUTSIDE the
//! repository, without overwriting an existing file. No device is created.

use std::{collections::{BTreeMap,BTreeSet},io::Write,path::Path};
use darner_shader::{Container,FourCC,HwStage,gfx10::Fields,ir::{self,Reg},native::StageIo};

fn in_checkout(path:&Path) -> bool {path.ancestors().any(|p|p.join(".git").exists())}

fn main() -> Result<(),Box<dyn std::error::Error>> {
    let mut args=std::env::args_os().skip(1);
    let input=std::fs::canonicalize(args.next().ok_or("expected external container and new external report path")?)?;
    let output=args.next().ok_or("expected new external report path")?;
    if args.next().is_some(){return Err("expected exactly two paths".into());}
    let output=Path::new(&output);
    let parent=std::fs::canonicalize(output.parent().ok_or("output parent required")?)?;
    let root=std::fs::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"),"/../.."))?;
    if input.starts_with(&root) || parent.starts_with(&root) || in_checkout(&input) || in_checkout(&parent) {
        return Err("shader and report must be outside every repository".into());
    }
    if std::fs::metadata(&input)?.len()>64<<20{return Err("container exceeds64MiB".into());}
    let bytes=std::fs::read(input)?;
    let container=Container::parse(&bytes)?;
    let part=container.part(FourCC::DXIL).or(container.part(FourCC::ACCC)).ok_or("no native program")?;
    let native=darner_shader::native_programs(part.data)?;
    let path=parent.join(output.file_name().ok_or("output filename required")?);
    let mut out=std::io::BufWriter::new(std::fs::OpenOptions::new().write(true).create_new(true).open(path)?);
    for (n,native) in native.iter().enumerate().filter(|(_,n)|n.stage==HwStage::Ms) {
        let StageIo::Ms(ms)=&native.io else{continue};
        if native.code.len()>1<<20{return Err("native program exceeds1MiB".into());}
        let p=ir::build(&native.code,native.wave64,native.vgprs)?;
        if p.blocks.len()>8192{return Err("too many blocks".into());}
        let io=darner_shader::io::raise(&p,native)?;
        let st=darner_shader::structure::structure(&p)?;
        let mut defs=BTreeMap::new();let mut phis=BTreeMap::new();
        for (b,block) in p.blocks.iter().enumerate() {
            for phi in &block.phis {phis.insert(phi.value,(b,phi));}
            for (i,inst) in block.insts.iter().enumerate() {
                for &(reg,value) in &inst.writes {defs.insert(value,(b,i,reg,inst));}
            }
        }
        let inputs:BTreeMap<_,_>=p.inputs.iter().map(|&(r,v)|(v,r)).collect();
        let allocs:Vec<_>=p.blocks.iter().enumerate().flat_map(|(b,block)|block.insts.iter().enumerate().map(move |(i,inst)|(b,i,inst)))
            .filter(|(_,_,i)|i.name()=="s_sendmsg" && matches!(i.fields,Fields::Sopp {imm} if imm&15==9)).collect();
        writeln!(out,"program={n} wave64={} threads={} lds_bytes={} vertices={} primitives={} blocks={} allocation_sites={}",
            native.wave64,ms.threads,ms.lds_bytes,ms.max_vertices,ms.max_primitives,p.blocks.len(),allocs.len())?;
        writeln!(out,"layout={:?}\ninputs={:?}\nraised_inputs={:?}",native.layout,p.inputs,io.inputs)?;
        for (b,block) in p.blocks.iter().enumerate() {
            writeln!(out,"block {b} preds={:?} exit={:?} lane_exit={:?} exports={} barriers={}",block.preds,block.exit,st.exits[b],
                block.insts.iter().filter(|i|matches!(i.fields,Fields::Exp {..})).count(),block.insts.iter().filter(|i|i.name()=="s_barrier").count())?;
        }
        for (b,i,inst) in allocs {
            let value=inst.read(Reg::S(ir::M0)).ok_or("allocation has no M0 read")?;
            writeln!(out,"allocation {b}/{i} M0={value:?}")?;
            let mut todo=vec![value];let mut seen=BTreeSet::new();
            while let Some(value)=todo.pop() {
                if !seen.insert(value){continue}
                if seen.len()>16384{return Err("dependency graph exceeds16384values".into());}
                if let Some((_,phi))=phis.get(&value){todo.extend(phi.args.iter().copied());}
                if let Some((_,_,_,inst))=defs.get(&value){todo.extend(inst.reads.iter().map(|r|r.1));}
            }
            for value in seen {
                if let Some(reg)=inputs.get(&value){writeln!(out,"{value:?} input {reg:?}")?;}
                else if let Some((b,phi))=phis.get(&value){writeln!(out,"{value:?} phi block={b} {:?} args={:?}",phi.reg,phi.args)?;}
                else if let Some((b,i,reg,inst))=defs.get(&value){
                    writeln!(out,"{value:?} {b}/{i} {reg:?} {} fields={:?} reads={:?}",inst.name(),inst.fields,inst.reads)?;
                }else{writeln!(out,"{value:?} missing")?;}
            }
        }
        // Include the exact control instructions, which a value-only slice
        // does not contain. No control-flow proof is inferred from this report.
        for (b,block) in p.blocks.iter().enumerate() {
            if let Some(i)=block.insts.last(){writeln!(out,"control {b}: {} {:?} reads={:?}",i.name(),i.fields,i.reads)?;}
        }
    }
    out.flush()?;
    Ok(())
}
