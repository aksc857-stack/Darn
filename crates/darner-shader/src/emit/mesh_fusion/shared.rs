//! A draw-uniform choice of original inline constants or fused per-draw rows.
//! The measured prototype batches real work but gains no delivered frame time.
//! Sharing one PSO removes its mandatory alternate/original pipeline round trip.
//! A single prologue branch keeps row/prefix loads out of the ordinary branch;
//! the translated program is emitted once, using joined root words and GroupID.
use super::*;
use super::super::bitcode::Term;

fn constant_handle(s: &mut Shader, slot: u32, space: u32) -> V {
    let reg=s.m.i32(slot);
    let fields=[reg,reg,s.m.i32(space),s.m.i8(2)];
    let bind=s.m.aggregate(s.t.bind,&fields);
    let uniform=s.m.bool(false);
    let h=s.op(s.entry,"createHandleFromBinding",Attr::ReadNone,s.t.handle,217,&[bind,reg,uniform]);
    s.annotate(s.entry,h,13,4)
}

fn constant(s: &mut Shader, handle: V, index: u32) -> V {
    let row=s.m.i32(index/4);
    let value=s.op(s.entry,"cbufferLoadLegacy.i32",Attr::ReadOnly,s.t.cbuf_ret,59,&[handle,row]);
    s.m.extract(s.entry,value,index%4)
}

pub(super) fn prepare(s: &mut Shader, layout: Layout) -> Result<(),ShaderError> {
    let entry=s.entry;
    let handle=constant_handle(s,u32::from(MODE_SLOT),MODE_SPACE);
    s.root_cbvs.push((MODE_SLOT,handle));
    let mode=constant(s,handle,0);
    let zero=s.m.i32(0);
    let fused=s.m.cmp(entry,pred::NE,mode,zero);
    let (direct,indirect,join)=(s.m.new_block(),s.m.new_block(),s.m.new_block());
    s.m.terminate(entry,Term::CondBr(fused,indirect,direct));

    // Only the fused branch touches row/prefix SRVs. Its exact existing
    // admission and row-search semantics remain in prepare_fused.
    s.entry=indirect;
    super::prepare_fused(s,layout.clone())?;
    let mut indirect_words=[None;64];
    if let Some((at,n))=layout.user {
        for word in at..at+n {indirect_words[word as usize]=Some(super::word(s,Some(word)));}
    }
    for (_,word) in &layout.buffers {indirect_words[*word as usize]=Some(super::word(s,Some(*word)));}
    let state=s.fusion.as_ref().expect("prepared fused state");
    let (row,group)=(state.row,state.group);
    s.m.terminate(indirect,Term::Br(join));

    s.entry=direct;
    let mut direct_words=[None;64];
    if let Some((at,n))=layout.user {
        s.user_data=s.user_data.max(n);
        let handle=s.user_data_handle();
        for i in 0..n {direct_words[(at+i) as usize]=Some(constant(s,handle,i));}
    }
    for (binding,word) in &layout.buffers {
        let handle=constant_handle(s,u32::from(binding.slot),binding.space());
        direct_words[*word as usize]=Some(constant(s,handle,0));
    }
    let ordinary_group:Option<[V;3]>=group.map(|_|std::array::from_fn(|i| {
        let axis=s.m.i32(i as u32);s.op(direct,"groupId.i32",Attr::ReadNone,s.t.i32,94,&[axis])
    }));
    s.m.terminate(direct,Term::Br(join));

    let phi=|s:&mut Shader,a:V,b:V| {
        let value=s.m.phi(join,s.t.i32);s.m.set_phi(value,vec![(a,direct),(b,indirect)]);value
    };
    let mut words=[None;64];
    for i in 0..64 {
        if let (Some(a),Some(b))=(direct_words[i],indirect_words[i]) {words[i]=Some(phi(s,a,b));}
    }
    let row=phi(s,zero,row);
    let group=ordinary_group.zip(group).map(|(a,b)|std::array::from_fn(|i|phi(s,a[i],b[i])));
    let state=s.fusion.as_mut().expect("prepared fused state");
    state.row=row;state.group=group;state.words=words;state.shared=true;
    s.entry=join;
    Ok(())
}
