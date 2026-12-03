//! Mesh corners: exact barycentrics for a mesh pipeline's pixel program on a host without
//! native ones (an Intel Arc A-series card).
//!
//! The vertex pipelines' fallback ([`crate::emit::barycentric`]) has a geometry stage hand the
//! pixel program each corner's values and a barycentric basis. A geometry stage cannot follow a
//! mesh stage, so those pixel programs had approximate barycentrics, a third each (the doors of
//! the prison cell drew a fixed pattern on every copy: VIctory-NVIDIA's `docs/arc-a770.md`, 2026-12-02). Here the
//! mesh program gives the same things itself. Lane n exports vertex n and primitive n, so a
//! triangle's corners are other lanes' vertices: each export is also kept in group shared memory,
//! and where the program ends, after a group barrier, each lane reads its primitive's three
//! corners and writes as per-primitive outputs
//!
//! - the corner values the pixel program reads ([`super::super::mesh_link::Corner`]), and
//! - rows 1 and 2 of the inverse of the matrix whose columns are the corners' clip x, y and w.
//!
//! It also writes the clip position's x, y and w as a vertex output. Interpolated, that is the
//! corners weighted by the pixel's barycentrics, so a row times it is that corner's weight
//! ([`super::with_mesh_corner_barycentrics`] does that in the pixel program). Clip space needs no
//! viewport, and the matrix is singular only for a triangle seen edge-on, which draws nothing.

use std::collections::BTreeMap;

use super::super::bitcode::{Attr, Bin, Cast, Term, V, pred};
use super::super::container::{INTERNAL_SEMANTIC, SigElement};
use super::super::mesh_link::CornerPlan;
use super::super::shader::{Mesh, Shader};
use super::{HOST_LDS_DWORDS, Lower, Why};

/// Where a mesh program with corners keeps what it exports, and what it writes at its end.
pub(super) struct Corners {
    /// Vertex outputs: the clip position's x, y and w (one per interpolation mode read).
    clip: Vec<usize>,
    /// Per-primitive outputs: inverse rows 1 and 2.
    rows: Vec<(usize, u8)>,
    /// Per-primitive outputs: each corner value's element, its vertex, and per column the
    /// dword of a vertex's record it comes from.
    corners: Vec<(usize, u8, Vec<u32>)>,
    /// The dword of a vertex's record holding (vertex output element, column), as stored
    /// (a 16-bit value already widened to 32 bits, as the host declares it).
    slots: BTreeMap<(usize, u8), u32>,
    /// The position's element: its x, y and w are dwords 0, 1 and 2 of the record.
    position: usize,
    /// First dword of the vertex records, and their length in dwords: x, y, w, then the slots.
    base: u32,
    stride: u32,
    /// First dword of the primitives' packed indices (one dword each).
    indices: u32,
    /// Vertices and primitives the lanes export: the records held.
    vertices: u32,
    primitives: u32,
    /// The block every exit of the program goes to, once asked for.
    end: Option<usize>,
}

/// The corner outputs and shared memory of the mesh program being set up, if it is translated
/// for a pixel program with mesh corners ([`super::super::mesh_link::link_mesh_corners`]).
/// `threads` is the group's lane count.
pub(super) fn setup(s: &mut Shader, mesh: Mesh, threads: u32) -> Result<Option<Corners>, Why> {
    let Some(plan) = super::super::mesh_link::corner_plan() else {
        return Ok(None);
    };
    setup_with(s, &plan, mesh, threads).map(Some)
}

fn setup_with(s: &mut Shader, plan: &CornerPlan, mesh: Mesh, threads: u32) -> Result<Corners, Why> {
    let private = |e: &SigElement, interp: u8| SigElement {
        interp,
        usage: 0,
        half: false,
        ..e.clone()
    };
    // The rows the pixel program reads them in, taken from what no pixel input reads of the
    // mesh program's own (the position, an unread entry): those move to a free row.
    let taken: Vec<u32> = plan
        .clip
        .iter()
        .chain(&plan.rows)
        .chain(plan.corners.iter().map(|c| &c.element))
        .filter_map(|e| e.row)
        .collect();
    for list in [&mut s.outputs, &mut s.prims] {
        let used: Vec<u32> = list.iter().filter_map(|e| e.row).collect();
        let mut free = (0..32).filter(|r| !taken.contains(r) && !used.contains(r));
        for e in list.iter_mut().filter(|e| e.kind != 0 && e.row.is_some_and(|r| taken.contains(&r))) {
            e.row = Some(free.next().ok_or("mesh corners: no free output row")?);
        }
    }
    let mut clip = Vec::new();
    for e in &plan.clip {
        clip.push(s.outputs.len());
        s.outputs.push(private(e, 2));
    }
    let mut rows = Vec::new();
    for e in &plan.rows {
        rows.push((s.prims.len(), (e.index & 0xFF) as u8));
        s.prims.push(private(e, 1));
    }
    let position = s.outputs.iter().position(|o| o.kind == 3).ok_or("mesh corners: no position output")?;
    // Each corner value's source: the mesh output with the pixel input's semantic.
    let mut slots = BTreeMap::new();
    let mut corners = Vec::new();
    for c in &plan.corners {
        let source = s
            .outputs
            .iter()
            .position(|o| o.kind == 0 && o.name != INTERNAL_SEMANTIC && o.index == c.index && o.name.eq_ignore_ascii_case(&c.name))
            .ok_or("mesh corners: a corner value the mesh program does not write")?;
        let mut dwords = Vec::new();
        for &col in &c.channels {
            if col >= s.outputs[source].cols {
                return Err("mesh corners: a corner value past its output's columns");
            }
            let next = 3 + slots.len() as u32;
            dwords.push(*slots.entry((source, col)).or_insert(next));
        }
        corners.push((s.prims.len(), c.vertex, dwords));
        s.prims.push(private(&c.element, 1));
    }
    let stride = 3 + slots.len() as u32;
    let vertices = mesh.max_vertices.min(threads);
    let primitives = mesh.max_primitives.min(threads);
    let base = s.lds_dwords;
    let indices = base + vertices * stride;
    let end = indices + primitives;
    if end > HOST_LDS_DWORDS {
        return Err("mesh corners: shared memory past the host's 32 KiB");
    }
    s.lds_dwords = end;
    Ok(Corners {
        clip,
        rows,
        corners,
        slots,
        position,
        base,
        stride,
        indices,
        vertices,
        primitives,
        end: None,
    })
}

impl Lower<'_> {
    /// A vertex output a mesh program with corners stores (in the lane's guarded code, `x` as
    /// stored: an f32 or i32): kept in the lane's record when the corners read it, and the
    /// position's x, y and w also stored as the clip output.
    pub(super) fn corner_store(&mut self, id: usize, col: u8, x: V) {
        let Some(corners) = &self.corners else {
            return;
        };
        let (dword, clip) = if id == corners.position {
            match col {
                0 | 1 => (u32::from(col), corners.clip.clone()),
                3 => (2, corners.clip.clone()),
                _ => return,
            }
        } else {
            match corners.slots.get(&(id, col)) {
                Some(&d) => (d, Vec::new()),
                None => return,
            }
        };
        let (base, stride) = (corners.base, corners.stride);
        let flat = self.mesh_thread();
        let c = self.cur;
        let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
        let float = self.s.m.type_of(x) == f32t;
        let bits = if float { self.s.m.cast(c, Cast::Bitcast, x, i32t) } else { x };
        let k = self.s.m.i32(stride);
        let at = self.s.m.bin(c, Bin::Mul, flat, k);
        let k = self.s.m.i32(base + dword);
        let at = self.s.m.bin(c, Bin::Add, at, k);
        let lds = self.s.lds();
        let ptr = self.s.m.element(c, lds, at);
        self.s.m.store(c, ptr, bits);
        for id in clip {
            let f = if float { x } else { self.s.m.cast(c, Cast::Bitcast, x, f32t) };
            self.store_mesh_output("storeVertexOutput.f32", 171, id, dword as u8, f, flat);
        }
    }

    /// A primitive export's corner indices (culled: all 0), kept for the program's end.
    pub(super) fn corner_indices(&mut self, indices: [V; 3]) {
        let Some(corners) = &self.corners else {
            return;
        };
        let at = corners.indices;
        let c = self.cur;
        let mut packed = indices[0];
        for (k, &i) in indices.iter().enumerate().skip(1) {
            let shift = self.s.m.i32(10 * k as u32);
            let i = self.s.m.bin(c, Bin::Shl, i, shift);
            packed = self.s.m.bin(c, Bin::Or, packed, i);
        }
        let flat = self.mesh_thread();
        let k = self.s.m.i32(at);
        let at = self.s.m.bin(c, Bin::Add, flat, k);
        let lds = self.s.lds();
        let ptr = self.s.m.element(c, lds, at);
        self.s.m.store(c, ptr, packed);
    }

    /// How an exit of a mesh program with corners leaves: to the block that writes them.
    pub(super) fn corner_exit(&mut self) -> Option<Term> {
        let corners = self.corners.as_mut()?;
        let end = match corners.end {
            Some(b) => b,
            None => {
                let b = self.s.m.new_block();
                corners.end = Some(b);
                b
            }
        };
        Some(Term::Br(end))
    }

    /// The end of a mesh program with corners: a group barrier, then each lane's primitive's
    /// inverse rows and corner values.
    pub(super) fn corner_end(&mut self) -> Result<(), Why> {
        let Some(corners) = self.corners.take() else {
            return Ok(());
        };
        let Some(end) = corners.end else {
            return Err("mesh corners: a program that does not end");
        };
        // (the paired form has lanes leave early, which would miss the barrier below)
        if self.twin.is_some() {
            return Err("mesh corners in the paired form");
        }
        let (f32t, void) = (self.s.t.f32, self.s.t.void);
        // (a group barrier with a fence on group shared memory, whatever DARNER_GROUP_SYNC says)
        let sync = self.s.m.i32(1 | 8);
        self.s.op(end, "barrier", Attr::NoDuplicate, void, 80, &[sync]);
        let flat = self.mesh_thread();
        let threads = self.s.threads.map_or(u32::MAX, |t| t[0]);
        let mut b = end;
        if threads > corners.primitives {
            let (body, out) = (self.s.m.new_block(), self.s.m.new_block());
            let n = self.s.m.i32(corners.primitives);
            let inside = self.s.m.cmp(b, pred::IULT, flat, n);
            self.s.m.terminate(b, Term::CondBr(inside, body, out));
            self.s.m.terminate(out, Term::Ret);
            b = body;
        }
        let lds = self.s.lds();
        let k = self.s.m.i32(corners.indices);
        let at = self.s.m.bin(b, Bin::Add, flat, k);
        let ptr = self.s.m.element(b, lds, at);
        let packed = self.s.m.load(b, ptr);
        // Each corner's record (an index past the records, as an unwritten primitive's may be,
        // reads the last one: its outputs are culled anyway).
        let mut records = [flat; 3];
        for (k, record) in records.iter_mut().enumerate() {
            let (shift, mask) = (self.s.m.i32(10 * k as u32), self.s.m.i32(0x1FF));
            let i = self.s.m.bin(b, Bin::LShr, packed, shift);
            let i = self.s.m.bin(b, Bin::And, i, mask);
            let last = self.s.m.i32(corners.vertices.saturating_sub(1));
            let past = self.s.m.cmp(b, pred::IUGT, i, last);
            let i = self.s.m.select(b, past, last, i);
            let stride = self.s.m.i32(corners.stride);
            let at = self.s.m.bin(b, Bin::Mul, i, stride);
            let base = self.s.m.i32(corners.base);
            *record = self.s.m.bin(b, Bin::Add, at, base);
        }
        let read = |l: &mut Self, vertex: usize, dword: u32| -> V {
            let k = l.s.m.i32(dword);
            let at = l.s.m.bin(b, Bin::Add, records[vertex], k);
            let ptr = l.s.m.element(b, lds, at);
            l.s.m.load(b, ptr)
        };
        if !corners.rows.is_empty() {
            // c[k] = corner k's (x, y, w)
            let mut c = [[flat; 3]; 3];
            for (k, corner) in c.iter_mut().enumerate() {
                for (n, v) in corner.iter_mut().enumerate() {
                    let x = read(self, k, n as u32);
                    *v = self.s.m.cast(b, Cast::Bitcast, x, f32t);
                }
            }
            let cross = |l: &mut Self, a: [V; 3], c: [V; 3]| -> [V; 3] {
                std::array::from_fn(|n| {
                    let (p, q) = ((n + 1) % 3, (n + 2) % 3);
                    let x = l.s.m.bin(b, Bin::Mul, a[p], c[q]);
                    let y = l.s.m.bin(b, Bin::Mul, a[q], c[p]);
                    l.s.m.bin(b, Bin::Sub, x, y)
                })
            };
            // Row k of the inverse of [c0 c1 c2]: (c[k+1] x c[k+2]) / det.
            let r1 = cross(self, c[2], c[0]);
            let r2 = cross(self, c[0], c[1]);
            let mut det = None;
            for n in 0..3 {
                let p = self.s.m.bin(b, Bin::Mul, c[1][n], r1[n]);
                det = Some(match det {
                    Some(d) => self.s.m.bin(b, Bin::Add, d, p),
                    None => p,
                });
            }
            let det = det.expect("three terms");
            let (zero, one) = (self.s.m.f32(0), self.s.m.f32(1f32.to_bits()));
            // (singular: a triangle seen edge-on, which covers no pixel; rows of 0)
            let flat_det = self.s.m.cmp(b, pred::OEQ, det, zero);
            let safe = self.s.m.select(b, flat_det, one, det);
            let inv = self.s.m.bin(b, Bin::SDiv, one, safe);
            let inv = self.s.m.select(b, flat_det, zero, inv);
            for &(id, k) in &corners.rows {
                let row = if k == 1 { r1 } else { r2 };
                for (n, &v) in row.iter().enumerate() {
                    let v = self.s.m.bin(b, Bin::Mul, v, inv);
                    self.store_mesh_output_in(b, "storePrimitiveOutput.f32", 172, id, n as u8, v, flat);
                }
            }
        }
        for (id, vertex, dwords) in &corners.corners {
            let int = self.s.prims[*id].comp != 9;
            for (n, &dword) in dwords.iter().enumerate() {
                let x = read(self, usize::from(*vertex), dword);
                if int {
                    self.store_mesh_output_in(b, "storePrimitiveOutput.i32", 172, *id, n as u8, x, flat);
                } else {
                    let f = self.s.m.cast(b, Cast::Bitcast, x, f32t);
                    self.store_mesh_output_in(b, "storePrimitiveOutput.f32", 172, *id, n as u8, f, flat);
                }
            }
        }
        self.s.m.terminate(b, Term::Ret);
        Ok(())
    }

    fn store_mesh_output(&mut self, name: &str, opcode: u32, id: usize, col: u8, value: V, index: V) {
        let c = self.cur;
        self.store_mesh_output_in(c, name, opcode, id, col, value, index);
    }

    #[allow(clippy::too_many_arguments)]
    fn store_mesh_output_in(&mut self, block: usize, name: &str, opcode: u32, id: usize, col: u8, value: V, index: V) {
        let list = if opcode == 172 { &mut self.s.prims } else { &mut self.s.outputs };
        list[id].usage |= 1 << col;
        let args = [self.s.m.i32(id as u32), self.s.m.i32(0), self.s.m.i8(col), value, index];
        let void = self.s.t.void;
        self.s.op(block, name, Attr::NoUnwind, void, opcode, &args);
    }
}
