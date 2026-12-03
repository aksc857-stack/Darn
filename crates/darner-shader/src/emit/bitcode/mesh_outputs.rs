//! SSA output retention and a single uniform publication point. Admission is
//! deliberately structural: acyclic reachable CFG, no existing group barrier,
//! and every output owned by the current flattened group index. It does not
//! infer safety from shader names or move native memory accesses across guards.
use super::{Attr,Bin,Module,Op,Rmw,Term,Ty,V,pred};
use crate::emit::shader::{Shader,flags};
use std::collections::{BTreeMap,HashSet};

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum Kind {Vertex,Primitive,Index(u8)}
struct Cell {kind:Kind,function:u32,prefix:Vec<V>,ty:Ty}

fn order(m:&Module,entry:usize) -> Result<Vec<usize>,&'static str> {
    let mut colours=vec![0u8;m.blocks.len()];let mut out=Vec::new();
    let mut stack=vec![(entry,false)];
    while let Some((b,done))=stack.pop() {
        if b>=m.blocks.len(){return Err("mesh output CFG edge is out of range");}
        if done {colours[b]=2;out.push(b);continue;}
        if colours[b]==2 {continue;}
        if colours[b]==1 {return Err("deferred mesh outputs do not yet accept loops");}
        colours[b]=1;stack.push((b,true));
        if m.blocks[b].term.is_none(){return Err("mesh output CFG is unterminated");}
        for &next in m.successors(b).iter().rev(){
            if next>=colours.len(){return Err("mesh output CFG edge is out of range");}
            if colours[next]==1{return Err("deferred mesh outputs do not yet accept loops");}
            if colours[next]==0{stack.push((next,false));}
        }
    }
    out.reverse();Ok(out)
}

fn maximum(s:&mut Shader,b:usize,a:V,c:V) -> V {
    s.op(b,"binary.i32",Attr::ReadNone,s.t.i32,39,&[a,c])
}
fn minimum(s:&mut Shader,b:usize,a:V,c:V) -> V {
    s.op(b,"binary.i32",Attr::ReadNone,s.t.i32,40,&[a,c])
}
fn barrier(s:&mut Shader,b:usize) {
    let mode=s.m.i32(9); // GroupSync | TGSMFence, no global memory fence.
    s.op(b,"barrier",Attr::NoDuplicate,s.t.void,80,&[mode]);
}

pub(in crate::emit) fn defer(s:&mut Shader,flat:V) -> Result<(),&'static str> {
    let mesh=s.mesh.ok_or("not a mesh shader")?;
    let threads=s.threads.ok_or("mesh group size absent")?;
    if threads[0]==0 || threads[0]>128 || threads[1..]!=[1,1] {
        return Err("deferred mesh outputs require one-dimensional groups up to128threads");
    }
    let mut order=order(&s.m,0)?;
    let mut cells=Vec::<Cell>::new();let mut keys=BTreeMap::new();
    let mut writes=vec![BTreeMap::<usize,V>::new();s.m.blocks.len()];
    let mut remove=HashSet::new();
    for &b in &order {
        for &id in &s.m.blocks[b].body {
            let Op::Call(f,args)=&s.m.insts[id as usize].op else{continue};
            let name=&s.m.funcs[*f as usize].name;
            if name=="dx.op.barrier" && s.m.int_value(args[1]).is_none_or(|mode|mode&1!=0) {
                return Err("deferred mesh outputs refuse existing group barriers");
            }
            if name=="dx.op.discard" || name=="dx.op.setMeshOutputCounts" {
                return Err("deferred mesh outputs require no discard or prior allocation");
            }
            let kind=if name.starts_with("dx.op.storeVertexOutput."){Kind::Vertex}
                else if name.starts_with("dx.op.storePrimitiveOutput."){Kind::Primitive}
                else if name=="dx.op.emitIndices"{Kind::Index(0)}else{continue};
            let indices=matches!(kind,Kind::Index(_));
            if args.len()!=if indices{5}else{6} || args[if indices{1}else{5}]!=flat {
                return Err("deferred mesh output is not owned by its lane");
            }
            if !indices && args[..4].iter().any(|v|s.m.int_value(*v).is_none()) {
                return Err("deferred mesh output signature indices must be constant");
            }
            for component in 0..if indices{3}else{1} {
                let prefix=if indices{vec![args[0]]}else{args[..4].to_vec()};
                let kind=if indices{Kind::Index(component)}else{kind};
                let value=args[if indices{2+usize::from(component)}else{4}];
                let ty=s.m.type_of(value);
                let key=(*f,prefix.clone(),component);
                let cell=*keys.entry(key).or_insert_with(||{
                    let cell=cells.len();cells.push(Cell {kind,function:*f,prefix,ty});cell
                });
                if cells[cell].ty!=ty{return Err("mesh output changes scalar type");}
                writes[b].insert(cell,value);remove.insert(id);
            }
        }
    }
    if cells.len()>160{return Err("too many deferred mesh output scalars");}
    let done=s.m.new_block();writes.push(BTreeMap::new());
    for &b in &order {
        s.m.blocks[b].body.retain(|id|!remove.contains(id));
        if matches!(s.m.blocks[b].term,Some(Term::Ret)){s.m.blocks[b].term=Some(Term::Br(done));}
    }
    order.push(done);
    let mut preds=vec![Vec::new();s.m.blocks.len()];
    for &b in &order {for &next in s.m.successors(b).iter(){if !preds[next].contains(&b){preds[next].push(b);}}}
    let no=s.m.bool(false);let yes=s.m.bool(true);let zero=s.m.i32(0);
    let defaults:Vec<_>=cells.iter().flat_map(|c|[
        if matches!(c.kind,Kind::Index(_)){zero}else{s.m.undef(c.ty)},no]).collect();
    let mut state=vec![Vec::<V>::new();s.m.blocks.len()];
    // Acyclic SSA merge: retain last writes and their guards, without adding
    // loads, stores or alloca spills to the original shader body.
    for &b in &order {
        let mut values=defaults.clone();
        for (var,value) in values.iter_mut().enumerate() {
            let incoming:Vec<_>=preds[b].iter().map(|&p|(state[p][var],p)).collect();
            if let Some(&(first,_))=incoming.first() {
                *value=if incoming.iter().all(|&(v,_)|v==first){first}else{
                    let ty=if var%2==1{s.t.i1}else{cells[var/2].ty};
                    let phi=s.m.phi(b,ty);s.m.set_phi(phi,incoming);phi
                };
            }
        }
        for (&cell,&value) in &writes[b]{values[cell*2]=value;values[cell*2+1]=yes;}
        state[b]=values;
    }
    let values=&state[done];
    let mut vertex=no;let mut primitive=no;let mut corners=[zero;3];
    let mut index_function=None;
    for (i,cell) in cells.iter().enumerate() {
        match cell.kind {
            Kind::Vertex=>vertex=s.m.bin(done,Bin::Or,vertex,values[i*2+1]),
            Kind::Primitive=>primitive=s.m.bin(done,Bin::Or,primitive,values[i*2+1]),
            Kind::Index(k)=>{
                primitive=s.m.bin(done,Bin::Or,primitive,values[i*2+1]);
                corners[usize::from(k)]=values[i*2];index_function=Some(cell.function);
            }
        }
    }
    let one=s.m.i32(1);let own=s.m.bin(done,Bin::Add,flat,one);
    let mut vertices=s.m.select(done,vertex,own,zero);
    let primitives=s.m.select(done,primitive,own,zero);
    let corner=maximum(s,done,corners[0],corners[1]);let corner=maximum(s,done,corner,corners[2]);
    let referenced=s.m.bin(done,Bin::Add,corner,one);
    // A hole is a degenerate(0,0,0) primitive, so any primitive allocation
    // still reserves vertex0 even when this lane wrote no vertex attributes.
    let referenced=s.m.select(done,primitive,referenced,zero);
    vertices=maximum(s,done,vertices,referenced);

    // Every reachable old exit reaches done exactly once. No earlier group
    // barrier or loop was admitted, so these two meetings cannot mismatch an
    // earlier meeting or strand a thread that returned early.
    s.lds_dwords=2;let shared=s.lds();
    let vptr=s.m.element(done,shared,zero);let pptr=s.m.element(done,shared,one);
    let first=s.m.cmp(done,pred::EQ,flat,zero);
    let init=s.m.new_block();let reduce=s.m.new_block();
    s.m.terminate(done,Term::CondBr(first,init,reduce));
    s.m.store(init,vptr,zero);s.m.store(init,pptr,zero);s.m.terminate(init,Term::Br(reduce));
    barrier(s,reduce);
    s.flags|=flags::WAVE_OPS;
    let max=s.m.i8(3);let unsigned=s.m.i8(1);
    let vertices=s.op(reduce,"waveActiveOp.i32",Attr::NoUnwind,s.t.i32,119,&[vertices,max,unsigned]);
    let primitives=s.op(reduce,"waveActiveOp.i32",Attr::NoUnwind,s.t.i32,119,&[primitives,max,unsigned]);
    let leader=s.op(reduce,"waveIsFirstLane",Attr::NoUnwind,s.t.i1,110,&[]);
    let put=s.m.new_block();let publish=s.m.new_block();
    s.m.terminate(reduce,Term::CondBr(leader,put,publish));
    s.m.atomic(put,Rmw::UMax,vptr,vertices);s.m.atomic(put,Rmw::UMax,pptr,primitives);s.m.terminate(put,Term::Br(publish));
    barrier(s,publish);
    let vertices=s.m.load(publish,vptr);let primitives=s.m.load(publish,pptr);
    let vmax=s.m.i32(mesh.max_vertices);let pmax=s.m.i32(mesh.max_primitives);
    let vertices=minimum(s,publish,vertices,vmax);let primitives=minimum(s,publish,primitives,pmax);
    s.op(publish,"setMeshOutputCounts",Attr::NoUnwind,s.t.void,168,&[vertices,primitives]);
    let mut tail=publish;
    for (i,cell) in cells.iter().enumerate().filter(|(_,c)|!matches!(c.kind,Kind::Index(_))) {
        let limit=if cell.kind==Kind::Vertex{vertices}else{primitives};
        let inside=s.m.cmp(tail,pred::IULT,flat,limit);let active=s.m.bin(tail,Bin::And,inside,values[i*2+1]);
        let write=s.m.new_block();let after=s.m.new_block();s.m.terminate(tail,Term::CondBr(active,write,after));
        let mut args=cell.prefix.clone();args.extend([values[i*2],flat]);
        s.m.call(write,V::Func(cell.function),args);s.m.terminate(write,Term::Br(after));tail=after;
    }
    let inside=s.m.cmp(tail,pred::IULT,flat,primitives);
    let indices=s.m.new_block();let end=s.m.new_block();s.m.terminate(tail,Term::CondBr(inside,indices,end));
    if let Some(f)=index_function {
        let op=s.m.i32(169);s.m.call(indices,V::Func(f),vec![op,flat,corners[0],corners[1],corners[2]]);
    }else{
        s.op(indices,"emitIndices",Attr::NoUnwind,s.t.void,169,&[flat,zero,zero,zero]);
    }
    s.m.terminate(indices,Term::Br(end));s.m.terminate(end,Term::Ret);
    Ok(())
}
