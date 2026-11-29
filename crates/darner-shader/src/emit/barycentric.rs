//! A triangle geometry stage that transports values needed by pixel
//! shaders on hosts without D3D12 barycentrics.

use super::bitcode::{Attr, Term};
use super::container::{self, SigElement};
use super::shader::{Geometry, Shader};
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};

const MAX_REGISTERS: u32 = 32;
const MAX_ELEMENTS: usize = 32;
const MAX_SCALARS: u32 = 1024;
const VERTEX_COUNT: u32 = 3;

enum Output {
    Forward(usize),
    Vertex {
        source: usize,
        vertex: u32,
        columns: [u8; 4],
    },
    Barycentric,
    PrimitiveId,
}

/// Whether `ps` has the private inputs populated by [`barycentric_gs`].
pub fn needs_barycentric_fallback(ps: &[u8]) -> bool {
    let Ok(c) = Container::parse(ps) else {
        return false;
    };
    let Some(part) = c.part(FourCC::ISG1) else {
        return false;
    };
    let Ok(inputs) = super::signature(part.data) else {
        return false;
    };
    inputs
        .iter()
        .any(|e| e.name == container::INTERNAL_SEMANTIC && is_private_index(e.index))
}

/// The geometry shader for a translated pixel shader containing emulated
/// barycentric inputs. The geometry stage forwards the linked and rasterizer
/// outputs and broadcasts the three source-vertex values as flat inputs.
pub fn barycentric_gs(vs: &[u8], ps: &[u8]) -> Result<Vec<u8>, ShaderError> {
    let signature = |bytes: &[u8], fourcc| -> Result<Vec<SigElement>, ShaderError> {
        let c = Container::parse(bytes)?;
        match c.part(fourcc) {
            Some(part) => super::signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let mut vs_outputs = signature(vs, FourCC::OSG1)?;
    let ps_inputs = signature(ps, FourCC::ISG1)?;
    if let Some(psv) = Container::parse(vs)?.part(FourCC::PSV0) {
        super::vertex_output_interpolation(psv.data, &mut vs_outputs)?;
    }
    build(vs_outputs, &ps_inputs)
}

fn is_private_index(index: u32) -> bool {
    index & 0xFF00_0000 == container::ATV_SEMANTIC_INDEX
        || index & 0xFFFF_0000 == container::BARY_SEMANTIC_INDEX
}

fn build(
    mut vs_outputs: Vec<SigElement>,
    ps_inputs: &[SigElement],
) -> Result<Vec<u8>, ShaderError> {
    let unsupported = |what| ShaderError::Unsupported { offset: 0, what };
    if vs_outputs.iter().any(|e| e.row.is_none()) {
        return Err(unsupported(
            "barycentric fallback needs register-backed vertex outputs",
        ));
    }
    if vs_outputs.len() > MAX_ELEMENTS {
        return Err(unsupported(
            "barycentric fallback exceeds geometry input elements",
        ));
    }
    for e in &mut vs_outputs {
        e.usage = (1 << e.cols) - 1;
    }

    // D3D12 links by semantic *and* physical register. The GS inputs keep
    // the VS layout; its outputs use the PS layout, including private rows.
    let mut occupied: std::collections::HashSet<u32> =
        ps_inputs.iter().filter_map(|e| e.row).collect();
    let mut outputs = Vec::new();
    let mut append = |mut e: SigElement, value: Output| -> Result<(), ShaderError> {
        if outputs.len() >= MAX_ELEMENTS {
            return Err(unsupported(
                "barycentric fallback exceeds geometry output elements",
            ));
        }
        if !e.row.is_some_and(|r| r < MAX_REGISTERS) {
            return Err(unsupported(
                "barycentric fallback exceeds geometry output registers",
            ));
        }
        e.usage = (1 << e.cols) - 1;
        outputs.push((e, value));
        Ok(())
    };

    for (id, source) in vs_outputs.iter().enumerate() {
        let mut output = source.clone();
        if let Some(input) = ps_inputs.iter().find(|input| {
            input.row.is_some()
                && input.kind == source.kind
                && input.index == source.index
                && input.name.eq_ignore_ascii_case(&source.name)
        }) {
            if source.comp != input.comp || source.cols < input.cols {
                return Err(unsupported(
                    "barycentric fallback has incompatible varying types",
                ));
            }
            output.row = input.row;
            output.col = input.col;
            output.cols = input.cols;
        } else if source.kind != 0 {
            // Position, clip distances, etc. can be needed by rasterization
            // even if the pixel shader does not declare them.
            output.row = (0..MAX_REGISTERS).find(|&r| occupied.insert(r));
        } else {
            continue;
        }
        append(output, Output::Forward(id))?;
    }

    for hidden in ps_inputs.iter().filter(|e| {
        e.name == container::INTERNAL_SEMANTIC
            && e.index & 0xFF00_0000 == container::ATV_SEMANTIC_INDEX
    }) {
        let (source, vertex, columns) = container::corner_source(ps_inputs, hidden)
            .ok_or_else(|| unsupported("barycentric fallback has an invalid vertex input"))?;
        let Some(vs_id) = vs_outputs.iter().position(|o| {
            o.name.eq_ignore_ascii_case(&source.name)
                && o.index == source.index
                && o.kind == source.kind
                && o.comp == source.comp
                && o.col == source.col
                && o.cols >= source.cols
        }) else {
            return Err(unsupported(
                "barycentric fallback input has no matching vertex output",
            ));
        };
        append(
            hidden.clone(),
            Output::Vertex {
                source: vs_id,
                vertex: vertex as u32,
                columns,
            },
        )?;
    }

    for hidden in ps_inputs.iter().filter(|e| {
        e.name == container::INTERNAL_SEMANTIC
            && e.index & 0xFFFF_0000 == container::BARY_SEMANTIC_INDEX
    }) {
        let mode = (hidden.index & 0xFFFF) as u8;
        if !matches!(mode, 2 | 3 | 4 | 5 | 6 | 7) || hidden.cols != 3 || hidden.comp != 9 {
            return Err(unsupported(
                "barycentric fallback has an invalid basis input",
            ));
        }
        append(hidden.clone(), Output::Barycentric)?;
    }

    let primitive = ps_inputs
        .iter()
        .find(|e| e.kind == 10 && e.row.is_some())
        .filter(|_| !vs_outputs.iter().any(|e| e.kind == 10));
    if let Some(id) = primitive {
        append(
            SigElement {
                interp: 1,
                usage: (1 << id.cols) - 1,
                ..id.clone()
            },
            Output::PrimitiveId,
        )?;
    }

    let scalars: u32 = outputs.iter().map(|(e, _)| u32::from(e.cols)).sum();
    if scalars * VERTEX_COUNT > MAX_SCALARS {
        return Err(unsupported(
            "barycentric fallback exceeds geometry output scalar budget",
        ));
    }

    let mut shader = Shader::new(false);
    shader.geometry = Some(Geometry {
        max_vertices: VERTEX_COUNT,
    });
    shader.inputs = vs_outputs;
    let (signature, values): (Vec<_>, Vec<_>) = outputs.into_iter().unzip();
    shader.outputs = signature;
    let entry = shader.entry;
    let stream = shader.m.i8(0);
    let primitive_value = values
        .iter()
        .any(|e| matches!(e, Output::PrimitiveId))
        .then(|| {
            shader.op(
                entry,
                "primitiveID.i32",
                Attr::ReadNone,
                shader.t.i32,
                108,
                &[],
            )
        });

    for vertex in 0..VERTEX_COUNT {
        for (id, value) in values.iter().enumerate() {
            match value {
                Output::Forward(source) => {
                    for col in 0..shader.outputs[id].cols {
                        let value = load(&mut shader, *source, col, vertex);
                        store(&mut shader, id, col, value);
                    }
                }
                Output::Vertex {
                    source,
                    vertex: at,
                    columns,
                } => {
                    for col in 0..shader.outputs[id].cols {
                        let value = load(&mut shader, *source, columns[col as usize], *at);
                        store(&mut shader, id, col, value);
                    }
                }
                Output::Barycentric => {
                    for col in 0..3 {
                        let value = shader.m.f32(if col == vertex as u8 {
                            1.0f32.to_bits()
                        } else {
                            0
                        });
                        store(&mut shader, id, col, value);
                    }
                }
                Output::PrimitiveId => {
                    let value = primitive_value
                        .ok_or_else(|| ShaderError::Malformed("barycentric primitive id"))?;
                    store(&mut shader, id, 0, value);
                }
            }
        }
        shader.op(
            entry,
            "emitStream",
            Attr::NoUnwind,
            shader.t.void,
            97,
            &[stream],
        );
    }
    shader.m.terminate(entry, Term::Ret);
    Ok(shader.finish())
}

fn load(shader: &mut Shader, id: usize, col: u8, vertex: u32) -> super::bitcode::V {
    let (name, ty) = if shader.inputs[id].comp == 9 {
        ("loadInput.f32", shader.t.f32)
    } else {
        ("loadInput.i32", shader.t.i32)
    };
    let args = [
        shader.m.i32(id as u32),
        shader.m.i32(0),
        shader.m.i8(col),
        shader.m.i32(vertex),
    ];
    let entry = shader.entry;
    shader.op(entry, name, Attr::ReadNone, ty, 4, &args)
}

fn store(shader: &mut Shader, id: usize, col: u8, value: super::bitcode::V) {
    let name = if shader.outputs[id].comp == 9 {
        "storeOutput.f32"
    } else {
        "storeOutput.i32"
    };
    let args = [
        shader.m.i32(id as u32),
        shader.m.i32(0),
        shader.m.i8(col),
        value,
    ];
    let entry = shader.entry;
    shader.op(entry, name, Attr::NoUnwind, shader.t.void, 5, &args);
}
