//! Link oversized mesh output signatures against the paired pixel program.
//! Do this after translating the original exports. Their half packing and all
//! root bindings are then identical for every use of the same title shader.
use super::{
    HostShader,
    container::{self, SigElement},
    shader::Shader,
};
use crate::dxbc::u32_at;
use crate::{Container, FourCC, ShaderError};

/// Whether an oversized mesh shader is linked to its pixel program: on,
/// `DARNER_MESH_LINK=0` turns it off.
///
/// The title declares 71 mesh programs (ped skin, fire, spatter, decal and
/// mirror transforms) with 128 vertices of 65 to 71 scalars. Its compiler
/// counts a 16-bit one as two bytes; D3D12 counts every one as four, so
/// they pass the 32 KiB of outputs (#4672: the validator refuses them, and
/// what a driver does past the limit is its own business). The maxima
/// cannot come down instead: lane n writes vertex n of the title's own
/// meshlet, which names up to 128 vertices, and the title, not the host,
/// splits a mesh into meshlets and dispatches them, so every vertex past a
/// lower count would be lost with its triangles. What can go is what the
/// pixel program of the pipeline never reads: all 85 pairs the title makes
/// with these programs fit that way.
pub fn mesh_link_enabled() -> bool {
    link_enabled(std::env::var_os("DARNER_MESH_LINK").as_deref())
}

fn link_enabled(setting: Option<&std::ffi::OsStr>) -> bool {
    setting.is_none_or(|v| v != "0")
}

/// Whether a translated mesh template needs its pixel signature before PSO creation.
pub fn mesh_requires_link(dxil: &[u8]) -> Result<bool, ShaderError> {
    let c = Container::parse(dxil)?;
    let p = c
        .part(FourCC::PSV0)
        .ok_or(ShaderError::Malformed("missing mesh PSV"))?
        .data;
    let limits = u32_at(p, 16)?;
    let bytes = |tag, limit: u32| -> Result<u64, ShaderError> {
        let Some(part) = c.part(tag) else {
            return Ok(0);
        };
        let data = part.data;
        let count = u32_at(data, 0)? as usize;
        let start = u32_at(data, 4)? as usize;
        let rows = data
            .get(start..)
            .and_then(|s| s.get(..count.checked_mul(32)?))
            .ok_or(ShaderError::Malformed("truncated mesh signature"))?;
        let scalars: u64 = rows
            .chunks_exact(32)
            .map(|r| u64::from(r[24].count_ones()))
            .sum();
        Ok(4 * scalars * u64::from(limit).next_multiple_of(32))
    };
    Ok(
        bytes(FourCC::OSG1, limits & 0xffff)? + bytes(FourCC::PSG1, limits >> 16)?
            > container::MESH_OUTPUT_LIMIT,
    )
}

/// A pixel program's input signature with each element's read channels as its usage.
fn pixel_inputs(pixel: &[u8]) -> Result<Vec<SigElement>, ShaderError> {
    let c = Container::parse(pixel)?;
    let Some(part) = c.part(FourCC::ISG1) else {
        return Ok(Vec::new());
    };
    let mut inputs = super::signature(part.data)?;
    let base = u32_at(part.data, 4)? as usize;
    for (i, input) in inputs.iter_mut().enumerate() {
        input.usage = part.data[base + i * 32 + 25] >> input.col;
    }
    Ok(inputs)
}

/// Materialize the mesh variant for a specific translated pixel shader, or a depth-only draw.
pub fn link_mesh(source: &[u8], pixel: Option<&[u8]>) -> Result<HostShader, ShaderError> {
    let inputs = match pixel {
        Some(pixel) => pixel_inputs(pixel)?,
        None => Vec::new(),
    };
    let linked = scoped_translate(source, inputs)?;
    if mesh_requires_link(&linked.dxil)? {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "live mesh outputs exceed the 32 KiB limit",
        });
    }
    Ok(linked)
}

/// One per-primitive corner value a pixel program translated with mesh corners reads
/// ([`super::with_mesh_corner_barycentrics`]): its private input, the pixel input it is a
/// corner of (by semantic), the column of that input each of its columns carries, and
/// the corner (0 the first index of the primitive, the provoking vertex).
#[derive(Debug, Clone)]
pub(super) struct Corner {
    pub element: SigElement,
    pub name: String,
    pub index: u32,
    pub channels: Vec<u8>,
    pub vertex: u8,
}

/// What a pixel program translated with mesh corners needs of its mesh program: the clip
/// position as a vertex output (one element per interpolation mode it is read in), and as
/// per-primitive outputs the inverse rows of the corners and the corner values.
#[derive(Debug, Clone, Default)]
pub(super) struct CornerPlan {
    pub clip: Vec<SigElement>,
    pub rows: Vec<SigElement>,
    pub corners: Vec<Corner>,
}

impl CornerPlan {
    /// The plan of a pixel program's inputs; empty if it reads no mesh corners.
    pub(super) fn of(inputs: &[SigElement]) -> Result<Self, ShaderError> {
        use container::{INTERNAL_SEMANTIC, MESH_CLIP_SEMANTIC_INDEX, MESH_ROW_SEMANTIC_INDEX};
        let mut plan = Self::default();
        for e in inputs.iter().filter(|e| e.name == INTERNAL_SEMANTIC && e.cols != 0) {
            match e.index & 0xFFFF_0000 {
                MESH_CLIP_SEMANTIC_INDEX => plan.clip.push(e.clone()),
                MESH_ROW_SEMANTIC_INDEX => plan.rows.push(e.clone()),
                container::BARY_SEMANTIC_INDEX => {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a pixel program with the geometry stage's barycentrics, not mesh corners",
                    });
                }
                _ => {
                    let Some((source, vertex, columns)) = container::corner_source(inputs, e) else {
                        return Err(ShaderError::Unsupported {
                            offset: 0,
                            what: "a private pixel input mesh corners cannot give",
                        });
                    };
                    plan.corners.push(Corner {
                        element: e.clone(),
                        name: source.name.clone(),
                        index: source.index,
                        channels: columns[..usize::from(e.cols)].to_vec(),
                        vertex: vertex as u8,
                    });
                }
            }
        }
        Ok(plan)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.clip.is_empty() && self.rows.is_empty() && self.corners.is_empty()
    }
}

/// The mesh variant for a pixel program translated with mesh corners
/// ([`super::with_mesh_corner_barycentrics`]): linked to it as [`link_mesh`] links, and also
/// writing what [`CornerPlan`] says it reads (as [`link_mesh`] links, when it reads none).
/// Refused when the mesh program cannot give them (its outputs or shared memory past the
/// host's).
pub fn link_mesh_corners(source: &[u8], pixel: &[u8]) -> Result<HostShader, ShaderError> {
    // (a pixel program whose private inputs all went unread, and were linked away, needs no
    // corners: the plain link)
    if CornerPlan::of(&pixel_inputs(pixel)?)?.is_empty() {
        return link_mesh(source, Some(pixel));
    }
    let linked = with_corners(pixel, |inputs| scoped_translate(source, inputs))??;
    if mesh_requires_link(&linked.dxil)? {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "live mesh outputs exceed the 32 KiB limit",
        });
    }
    Ok(linked)
}

/// `f` (given the pixel program's inputs, to link to) with the corner plan of `pixel` on this
/// thread.
pub(super) fn with_corners<R>(pixel: &[u8], f: impl FnOnce(Vec<SigElement>) -> R) -> Result<R, ShaderError> {
    let inputs = pixel_inputs(pixel)?;
    let plan = CornerPlan::of(&inputs)?;
    if plan.is_empty() {
        return Err(ShaderError::Unsupported { offset: 0, what: "a pixel program that reads no mesh corners" });
    }
    struct Restore(Option<CornerPlan>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CORNERS.set(self.0.take());
        }
    }
    let _restore = Restore(CORNERS.replace(Some(plan)));
    Ok(f(inputs))
}

/// [`with_corners`] with the pixel program's inputs as the link scope too (a test's mesh
/// program, translated without a console container).
#[cfg(test)]
pub(super) fn with_corner_link<R>(pixel: &[u8], f: impl FnOnce() -> R) -> Result<R, ShaderError> {
    with_corners(pixel, |inputs| with_link(inputs, f))
}

/// `f` (a test's translation, without a console container) linked to `inputs` as
/// [`scoped_translate`] links: a pixel program, as [`link_pixel`], with none.
#[cfg(test)]
pub(super) fn with_link<R>(inputs: Vec<SigElement>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Vec<SigElement>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            INPUTS.set(self.0.take());
        }
    }
    let _restore = Restore(INPUTS.replace(Some(inputs)));
    f()
}

/// The corner plan of the mesh variant being translated on this thread ([`link_mesh_corners`]).
pub(super) fn corner_plan() -> Option<CornerPlan> {
    CORNERS.with_borrow(Clone::clone)
}

// Lowering may retry with a different control-flow form. Keep the requested
// linkage across those attempts, restoring the caller's context on unwind.
thread_local! {
    static INPUTS: std::cell::RefCell<Option<Vec<SigElement>>> = const { std::cell::RefCell::new(None) };
    static CORNERS: std::cell::RefCell<Option<CornerPlan>> = const { std::cell::RefCell::new(None) };
}
fn scoped_translate(source: &[u8], inputs: Vec<SigElement>) -> Result<HostShader, ShaderError> {
    struct Restore(Option<Vec<SigElement>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            INPUTS.set(self.0.take());
        }
    }
    let _restore = Restore(INPUTS.replace(Some(inputs)));
    super::translate(source)
}

/// Remove unread generic inputs and narrow the remaining declarations to their
/// live prefix, exactly as on the producing mesh stage.
pub fn link_pixel(source: &[u8]) -> Result<HostShader, ShaderError> {
    scoped_translate(source, Vec::new())
}

pub(super) fn apply(shader: &mut Shader) {
    INPUTS.with_borrow(|scope| {
        let Some(inputs) = scope else { return };
        if shader.pixel {
            // (an input read only through its corners, with mesh corners, stays: the mesh
            // program finds what to write as a corner by it)
            let sources: Vec<(u32, u8)> = shader
                .inputs
                .iter()
                .filter(|e| e.name == container::INTERNAL_SEMANTIC && e.index & 0xFFFE_0000 == container::ATV_SEMANTIC_INDEX)
                .map(|e| ((e.index >> 12) & 31, ((e.index >> 10) & 3) as u8))
                .collect();
            let mut map = Vec::with_capacity(shader.inputs.len());
            let mut next = 0;
            shader.inputs.retain_mut(|i| {
                let source = i.name != container::INTERNAL_SEMANTIC
                    && i.row.is_some_and(|r| sources.contains(&(r, i.col)));
                if i.kind == 0 && !source {
                    i.cols = i.cols.min((8 - i.usage.leading_zeros()) as u8);
                }
                let keep = i.cols != 0;
                map.push(keep.then_some((next, i.cols)));
                next += u32::from(keep);
                keep
            });
            shader.m.link_signature_ops(&[], &[], &map);
        } else if shader.mesh.is_some() {
            link_outputs(shader, inputs);
        }
    });
}

fn link_outputs(shader: &mut Shader, inputs: &[SigElement]) {
    // (with mesh corners the pixel program keeps an input it reads only through its corners,
    // unread: the output stays as wide as that input is declared)
    let corners = CORNERS.with_borrow(Option::is_some);
    let prune = |outputs: &mut Vec<SigElement>| {
        let mut map = Vec::with_capacity(outputs.len());
        let mut next = 0;
        outputs.retain_mut(|o| {
            if o.kind == 0 {
                let used = inputs
                    .iter()
                    .filter(|i| {
                        i.kind == 0 && i.index == o.index && i.name.eq_ignore_ascii_case(&o.name)
                    })
                    .map(|i| if corners { (1u8 << i.cols) - 1 } else { i.usage })
                    .fold(0u8, |a, b| a | b);
                o.cols = o.cols.min((8 - used.leading_zeros()) as u8);
                o.usage &= ((1u16 << o.cols) - 1) as u8;
            }
            let keep = o.cols != 0;
            map.push(keep.then_some((next, o.cols)));
            next += u32::from(keep);
            keep
        });
        map
    };
    let vertex = prune(&mut shader.outputs);
    let primitive = prune(&mut shader.prims);
    shader.m.link_signature_ops(&vertex, &primitive, &[]);
}

#[cfg(test)]
mod tests {
    use super::link_enabled;
    use std::ffi::OsStr;

    /// Linking is on unless `DARNER_MESH_LINK=0` (#4672): the runs that
    /// set `1` while it was opt-in get what they got.
    #[test]
    fn linking_is_on_unless_turned_off() {
        assert!(link_enabled(None));
        assert!(link_enabled(Some(OsStr::new("1"))));
        assert!(link_enabled(Some(OsStr::new(""))));
        assert!(!link_enabled(Some(OsStr::new("0"))));
    }
}
