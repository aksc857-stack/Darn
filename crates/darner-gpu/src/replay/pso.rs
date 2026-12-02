//! Pipeline descriptions as parts: every form D3D12 takes them in (graphics,
//! compute, stream) is kept as the subobjects of a stream, and made again
//! from them as a stream.

use std::ffi::c_void;
#[cfg(feature = "diagnostics")]
use std::ffi::CString;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
#[cfg(feature = "diagnostics")]
use windows::core::{Interface, PCSTR};

use super::wire::{Blob, Part};

/// What a subobject holds, by its type: bytes, and whether it starts with a
/// pointer (aligned to 8).
enum Holds {
    Root,
    Code,
    Layout,
    /// Pointers the recorder does not follow.
    Pointers(usize),
    Plain(usize),
}

fn holds(kind: i32) -> Option<Holds> {
    Some(match kind {
        0 => Holds::Root,
        1..=6 | 24 | 25 => Holds::Code,
        7 => Holds::Pointers(size_of::<D3D12_STREAM_OUTPUT_DESC>()),
        8 => Holds::Plain(size_of::<D3D12_BLEND_DESC>()),
        9 | 13 | 14 | 16 | 18 | 20 => Holds::Plain(4),
        10 => Holds::Plain(size_of::<D3D12_RASTERIZER_DESC>()),
        11 => Holds::Plain(size_of::<D3D12_DEPTH_STENCIL_DESC>()),
        12 => Holds::Layout,
        15 => Holds::Plain(size_of::<D3D12_RT_FORMAT_ARRAY>()),
        17 => Holds::Plain(size_of::<DXGI_SAMPLE_DESC>()),
        19 => Holds::Pointers(size_of::<D3D12_CACHED_PIPELINE_STATE>()),
        21 => Holds::Plain(size_of::<D3D12_DEPTH_STENCIL_DESC1>()),
        22 => Holds::Pointers(size_of::<D3D12_VIEW_INSTANCING_DESC>()),
        26 => Holds::Plain(size_of::<D3D12_DEPTH_STENCIL_DESC2>()),
        27 => Holds::Plain(size_of::<D3D12_RASTERIZER_DESC1>()),
        28 => Holds::Plain(size_of::<D3D12_RASTERIZER_DESC2>()),
        _ => return None,
    })
}

/// What the parts need from the recorder.
pub(super) trait Keep {
    fn root(&mut self, root: *mut c_void) -> u32;
    fn code(&mut self, code: &[u8]) -> u32;
    /// Something in a description that is not kept.
    fn lost(&mut self, what: &str);
}

/// # Safety
/// `at` points at a value of `size` bytes.
unsafe fn plain(kind: i32, at: *const c_void, size: usize) -> Part {
    // SAFETY: the caller's.
    Part::Plain {
        kind,
        data: Blob(unsafe { std::slice::from_raw_parts(at.cast::<u8>(), size) }.to_vec()),
    }
}

unsafe fn code(kind: i32, c: &D3D12_SHADER_BYTECODE, keep: &mut dyn Keep) -> Option<Part> {
    if c.pShaderBytecode.is_null() || c.BytecodeLength == 0 {
        return None;
    }
    // SAFETY: the description's own code.
    let bytes =
        unsafe { std::slice::from_raw_parts(c.pShaderBytecode.cast::<u8>(), c.BytecodeLength) };
    Some(Part::Code {
        kind,
        blob: keep.code(bytes),
    })
}

unsafe fn layout(l: &D3D12_INPUT_LAYOUT_DESC) -> Option<Part> {
    if l.pInputElementDescs.is_null() || l.NumElements == 0 {
        return None;
    }
    // SAFETY: the description's own elements, with their names.
    let elements =
        unsafe { std::slice::from_raw_parts(l.pInputElementDescs, l.NumElements as usize) }
            .iter()
            .map(|e| {
                // SAFETY: as above.
                let name = unsafe { e.SemanticName.to_string() }.unwrap_or_default();
                let rest = [
                    e.SemanticIndex,
                    e.Format.0 as u32,
                    e.InputSlot,
                    e.AlignedByteOffset,
                    e.InputSlotClass.0 as u32,
                    e.InstanceDataStepRate,
                ];
                (name, rest)
            })
            .collect();
    Some(Part::Layout { elements })
}

/// # Safety
/// A valid description.
pub(super) unsafe fn compute(
    d: &D3D12_COMPUTE_PIPELINE_STATE_DESC,
    keep: &mut dyn Keep,
) -> Vec<Part> {
    // SAFETY: the caller's description.
    unsafe {
        let mut parts = vec![Part::Root {
            root: keep.root(std::mem::transmute_copy(&d.pRootSignature)),
        }];
        parts.extend(code(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS.0, &d.CS, keep));
        if d.Flags.0 != 0 {
            parts.push(plain(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS.0,
                (&raw const d.Flags).cast(),
                4,
            ));
        }
        parts
    }
}

/// # Safety
/// A valid description.
pub(super) unsafe fn graphics(
    d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    keep: &mut dyn Keep,
) -> Vec<Part> {
    // SAFETY: the caller's description.
    unsafe {
        let mut parts = vec![Part::Root {
            root: keep.root(std::mem::transmute_copy(&d.pRootSignature)),
        }];
        for (kind, c) in [(1, &d.VS), (2, &d.PS), (3, &d.DS), (4, &d.HS), (5, &d.GS)] {
            parts.extend(code(kind, c, keep));
        }
        if d.StreamOutput.NumEntries != 0 {
            keep.lost("a pipeline's stream output");
        }
        parts.push(plain(
            8,
            (&raw const d.BlendState).cast(),
            size_of::<D3D12_BLEND_DESC>(),
        ));
        parts.push(plain(9, (&raw const d.SampleMask).cast(), 4));
        parts.push(plain(
            10,
            (&raw const d.RasterizerState).cast(),
            size_of::<D3D12_RASTERIZER_DESC>(),
        ));
        parts.push(plain(
            11,
            (&raw const d.DepthStencilState).cast(),
            size_of::<D3D12_DEPTH_STENCIL_DESC>(),
        ));
        parts.extend(layout(&d.InputLayout));
        parts.push(plain(13, (&raw const d.IBStripCutValue).cast(), 4));
        parts.push(plain(14, (&raw const d.PrimitiveTopologyType).cast(), 4));
        let targets = D3D12_RT_FORMAT_ARRAY {
            RTFormats: d.RTVFormats,
            NumRenderTargets: d.NumRenderTargets,
        };
        parts.push(plain(
            15,
            (&raw const targets).cast(),
            size_of::<D3D12_RT_FORMAT_ARRAY>(),
        ));
        parts.push(plain(16, (&raw const d.DSVFormat).cast(), 4));
        parts.push(plain(
            17,
            (&raw const d.SampleDesc).cast(),
            size_of::<DXGI_SAMPLE_DESC>(),
        ));
        if d.Flags.0 != 0 {
            parts.push(plain(20, (&raw const d.Flags).cast(), 4));
        }
        parts
    }
}

/// Returns the payload offset and aligned advance, if the payload fits.
/// The aligned advance may exceed `stream_size` after a final unpadded value.
fn subobject_bounds(
    at: usize,
    from: usize,
    size: usize,
    stream_size: usize,
) -> Option<(usize, usize)> {
    let value = at.checked_add(from)?;
    let end = value.checked_add(size)?;
    let next = end.checked_add(7)? & !7;
    (end <= stream_size).then_some((value, next))
}

/// # Safety
/// A valid description.
pub(super) unsafe fn stream(
    d: &D3D12_PIPELINE_STATE_STREAM_DESC,
    keep: &mut dyn Keep,
) -> Vec<Part> {
    let base = d.pPipelineStateSubobjectStream.cast::<u8>().cast_const();
    let mut parts = Vec::new();
    let mut at = 0usize;
    while at.checked_add(4).is_some_and(|end| end <= d.SizeInBytes) {
        // SAFETY: the caller's stream is readable for SizeInBytes; each
        // subobject starts at a multiple of the size of a pointer.
        unsafe {
            let kind = base.add(at).cast::<i32>().read();
            let Some(h) = holds(kind) else {
                keep.lost(&format!(
                    "a pipeline stream's subobject of type {kind}, and those after it"
                ));
                break;
            };
            let (from, size) = match h {
                Holds::Root => (8, 8),
                Holds::Code | Holds::Layout => (8, 16),
                Holds::Pointers(n) => (8, n),
                Holds::Plain(n) => (4, n),
            };
            let Some((value_at, next)) = subobject_bounds(at, from, size, d.SizeInBytes) else {
                keep.lost(&format!(
                    "a truncated pipeline stream's subobject of type {kind}, and those after it"
                ));
                break;
            };
            let value = base.add(value_at);
            match h {
                Holds::Root => parts.push(Part::Root {
                    root: keep.root(value.cast::<*mut c_void>().read()),
                }),
                Holds::Code => parts.extend(code(kind, &*value.cast(), keep)),
                Holds::Layout => parts.extend(layout(&*value.cast())),
                Holds::Pointers(_) => {
                    // A cached blob is only a shortcut.
                    let empty = std::slice::from_raw_parts(value, size)
                        .iter()
                        .all(|&b| b == 0);
                    if kind != D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO.0 && !empty {
                        keep.lost(&format!("a pipeline stream's subobject of type {kind}"));
                    }
                }
                Holds::Plain(n) => parts.push(plain(kind, value.cast(), n)),
            }
            at = next;
        }
    }
    parts
}

/// Pipelines a replay made, kept on disk beside the capture (`pipelines.lib`), so that the
/// next replay of it loads them instead of having the driver compile all of them again: on an
/// Arc A770 making the cell frame's 1,077 pipelines took 184 s of a 192 s load, every replay.
/// Each is named by a hash of all its stream holds (the shaders' bytes as used, so shaders of
/// `--shaders` get entries of their own); the driver refuses a library of another adapter or
/// driver version (then an empty one is made, and saved over it) and an entry whose
/// description differs (then the pipeline is made). `DARNER_REPLAY_LIBRARY=0`: none.
#[cfg(feature = "diagnostics")]
pub(super) struct Library {
    library: ID3D12PipelineLibrary1,
    path: std::path::PathBuf,
    /// What the library was made from: the driver keeps pointing into it.
    _bytes: Vec<u8>,
    stored: std::sync::atomic::AtomicUsize,
    loaded: std::sync::atomic::AtomicUsize,
}

#[cfg(feature = "diagnostics")]
// SAFETY: the driver documents a pipeline library as safe to use from several threads ("will
// internally synchronize as necessary", `CreatePipelineLibrary`); the bytes are never written.
unsafe impl Send for Library {}
#[cfg(feature = "diagnostics")]
// SAFETY: as above.
unsafe impl Sync for Library {}

#[cfg(feature = "diagnostics")]
impl Library {
    /// The library kept in `folder`, or a new empty one; none when switched off or the
    /// device has none.
    pub(super) fn open(device: &ID3D12Device2, folder: &std::path::Path) -> Option<Self> {
        if std::env::var_os("DARNER_REPLAY_LIBRARY").is_some_and(|v| v == "0") {
            return None;
        }
        let device1: ID3D12Device1 = device.cast().ok()?;
        let path = folder.join("pipelines.lib");
        let make = |bytes: &[u8]| -> Option<ID3D12PipelineLibrary1> {
            let mut library: Option<ID3D12PipelineLibrary> = None;
            let pointer = if bytes.is_empty() { std::ptr::null() } else { bytes.as_ptr().cast() };
            // SAFETY: the bytes are kept beside the library for as long as it lives.
            let made = unsafe {
                (Interface::vtable(&device1).CreatePipelineLibrary)(
                    Interface::as_raw(&device1),
                    pointer,
                    bytes.len(),
                    &ID3D12PipelineLibrary::IID,
                    (&raw mut library).cast(),
                )
            };
            made.ok().ok()?;
            library?.cast().ok()
        };
        let bytes = std::fs::read(&path).unwrap_or_default();
        let (library, bytes) = match make(&bytes) {
            Some(library) => (library, bytes),
            // another adapter or driver, or damaged: start again
            None => (make(&[])?, Vec::new()),
        };
        Some(Self {
            library,
            path,
            _bytes: bytes,
            stored: 0.into(),
            loaded: 0.into(),
        })
    }

    /// Pipelines loaded from the library, and made and put into it, so far.
    pub(super) fn counts(&self) -> (usize, usize) {
        use std::sync::atomic::Ordering::Relaxed;
        (self.loaded.load(Relaxed), self.stored.load(Relaxed))
    }

    /// Writes the library over its file if anything was put into it (a new file, then
    /// renamed over the old one).
    pub(super) fn save(&self) -> Result<(), String> {
        if self.counts().1 == 0 {
            return Ok(());
        }
        // SAFETY: a plain query of a live library.
        let size = unsafe { self.library.GetSerializedSize() };
        let mut out = vec![0u8; size];
        // SAFETY: a buffer of the size the library asked for.
        unsafe { self.library.Serialize(&mut out) }.map_err(|e| e.to_string())?;
        let new = self.path.with_extension("lib.new");
        std::fs::write(&new, &out).map_err(|e| e.to_string())?;
        std::fs::rename(&new, &self.path).map_err(|e| e.to_string())
    }
}

/// Pipelines made from a cached blob and blobs written ([`blobs_dir`]).
#[cfg(feature = "diagnostics")]
pub(super) static BLOBS: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];

/// `DARNER_REPLAY_BLOBS=<folder>`: where each pipeline's cached blob is kept.
#[cfg(feature = "diagnostics")]
fn blobs_dir() -> Option<&'static std::path::Path> {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let d = std::path::PathBuf::from(std::env::var_os("DARNER_REPLAY_BLOBS")?);
        std::fs::create_dir_all(&d).ok()?;
        Some(d)
    })
    .as_deref()
}

/// Whether a pipeline of this kind is taken from the library when it is there
/// (`DARNER_REPLAY_LIBRARY=compute` or `=graphics`: only that kind; the other is made
/// each run). Loaded from a library, the cell frame ran 20% slower on an Arc A770
/// than made (about 900 against 720 ms, 2026-12-02).
#[cfg(feature = "diagnostics")]
fn loads_kind(compute: bool) -> bool {
    static ONLY: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let only = ONLY.get_or_init(|| match std::env::var("DARNER_REPLAY_LIBRARY").ok().as_deref().map(str::trim) {
        Some("compute") => Some(true),
        Some("graphics") => Some(false),
        _ => None,
    });
    only.is_none_or(|c| c == compute)
}

/// A pipeline made again (or, with a library, loaded from it).
#[cfg(feature = "diagnostics")]
pub(super) fn make(
    device: &ID3D12Device2,
    parts: &[Part],
    root: impl Fn(u32) -> Option<ID3D12RootSignature>,
    library: Option<&Library>,
    code: impl Fn(u32) -> Option<Vec<u8>>,
) -> Result<ID3D12PipelineState, String> {
    // The library's name for it: everything the stream holds, shaders by their bytes.
    let mut key = blake3::Hasher::new();
    // Everything the stream points at, kept until the pipeline is made.
    let mut codes: Vec<Vec<u8>> = Vec::new();
    let mut names: Vec<CString> = Vec::new();
    let mut elements: Vec<Vec<D3D12_INPUT_ELEMENT_DESC>> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    let mut roots = Vec::new();
    for part in parts {
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        match part {
            Part::Root { root: 0 } => {}
            Part::Root { root: id } => {
                let r = root(*id)
                    .ok_or_else(|| format!("root signature {id} is not in the capture"))?;
                key.update(b"root");
                key.update(&id.to_le_bytes());
                bytes.extend([0u8; 8]);
                bytes.extend((r.as_raw() as usize).to_le_bytes());
                roots.push(r);
            }
            Part::Code { kind, blob } => {
                let c =
                    code(*blob).ok_or_else(|| format!("shader {blob} is not in the capture"))?;
                key.update(&kind.to_le_bytes());
                key.update(&(c.len() as u64).to_le_bytes());
                key.update(&c);
                bytes.extend(kind.to_le_bytes());
                bytes.extend([0u8; 4]);
                bytes.extend((c.as_ptr() as usize).to_le_bytes());
                bytes.extend(c.len().to_le_bytes());
                codes.push(c);
            }
            Part::Plain { kind, data } => {
                key.update(&kind.to_le_bytes());
                key.update(&data.0);
                bytes.extend(kind.to_le_bytes());
                bytes.extend_from_slice(&data.0);
            }
            Part::Layout { elements: all } => {
                key.update(b"layout");
                for (name, r) in all {
                    key.update(name.as_bytes());
                    key.update(&[0]);
                    for v in r {
                        key.update(&v.to_le_bytes());
                    }
                }
                let made: Vec<D3D12_INPUT_ELEMENT_DESC> = all
                    .iter()
                    .map(|(name, r)| {
                        names.push(CString::new(name.as_str()).unwrap_or_default());
                        D3D12_INPUT_ELEMENT_DESC {
                            SemanticName: PCSTR(
                                names.last().map_or(std::ptr::null(), |n| n.as_ptr().cast()),
                            ),
                            SemanticIndex: r[0],
                            Format: DXGI_FORMAT(r[1] as i32),
                            InputSlot: r[2],
                            AlignedByteOffset: r[3],
                            InputSlotClass: D3D12_INPUT_CLASSIFICATION(r[4] as i32),
                            InstanceDataStepRate: r[5],
                        }
                    })
                    .collect();
                bytes.extend(
                    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT
                        .0
                        .to_le_bytes(),
                );
                bytes.extend([0u8; 4]);
                bytes.extend((made.as_ptr() as usize).to_le_bytes());
                bytes.extend((made.len() as u64).to_le_bytes());
                elements.push(made);
            }
        }
    }
    // `DARNER_REPLAY_BLOBS=<folder>`: the driver's cached blob of each pipeline kept there
    // by name (`GetCachedBlob`) and given back when it is made (`CachedPSO`), instead of
    // a pipeline library: whether a pipeline restored that way draws as fast as one made
    // (graphics pipelines loaded from a library drew a third slower on an Arc A770).
    let blob_path = blobs_dir().map(|d| d.join(format!("{}.bin", &key.clone().finalize().to_hex()[..32])));
    let cached: Option<Vec<u8>> = blob_path.as_ref().and_then(|p| std::fs::read(p).ok());
    let plain_len = bytes.len();
    if let Some(c) = &cached {
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        bytes.extend(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO.0.to_le_bytes());
        bytes.extend([0u8; 4]);
        bytes.extend((c.as_ptr() as usize).to_le_bytes());
        bytes.extend(c.len().to_le_bytes());
    }
    bytes.resize(bytes.len().next_multiple_of(8), 0);
    // Aligned for the pointers in it.
    let mut words: Vec<u64> = bytes
        .chunks_exact(8)
        .map(|c| u64::from_le_bytes(c.try_into().unwrap_or_default()))
        .collect();
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: words.len() * 8,
        pPipelineStateSubobjectStream: words.as_mut_ptr().cast(),
    };
    let name: Vec<u16> = key.finalize().to_hex()[..32].encode_utf16().chain([0]).collect();
    let name = windows::core::PCWSTR(name.as_ptr());
    let compute = parts.iter().any(|p| matches!(p, Part::Code { kind, .. } if *kind == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS.0));
    if let Some(library) = library
        && loads_kind(compute)
    {
        // SAFETY: as below; a name that lives through the call.
        let loaded: windows::core::Result<ID3D12PipelineState> = unsafe { library.library.LoadPipeline(name, &desc) };
        if let Ok(made) = loaded {
            library.loaded.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Ok(made);
        }
    }
    // SAFETY: a stream of whole subobjects; all it points at is alive.
    let mut made: windows::core::Result<ID3D12PipelineState> =
        unsafe { device.CreatePipelineState(&desc) };
    if cached.is_some() {
        if made.is_ok() {
            BLOBS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else {
            // a blob the driver refuses: made without it
            let mut plain: Vec<u64> = {
                let mut b = bytes[..plain_len].to_vec();
                b.resize(b.len().next_multiple_of(8), 0);
                b.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap_or_default())).collect()
            };
            let again = D3D12_PIPELINE_STATE_STREAM_DESC {
                SizeInBytes: plain.len() * 8,
                pPipelineStateSubobjectStream: plain.as_mut_ptr().cast(),
            };
            // SAFETY: as above, without the cached blob.
            made = unsafe { device.CreatePipelineState(&again) };
        }
    }
    let made = made.map_err(|e| e.to_string())?;
    if cached.is_none()
        && let Some(path) = &blob_path
        // SAFETY: a live pipeline; the blob is read while held.
        && let Ok(blob) = unsafe { made.GetCachedBlob() }
    {
        // SAFETY: the blob's own pointer and size.
        let data = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        if std::fs::write(path, data).is_ok() {
            BLOBS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    if let Some(library) = library {
        // (The same pipeline made twice at once: the second store is refused, and harmless.)
        // SAFETY: a live pipeline and a name that lives through the call.
        if unsafe { library.library.StorePipeline(name, &made) }.is_ok() {
            library.stored.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Kept {
        codes: Vec<Vec<u8>>,
        lost: Vec<String>,
    }

    impl Keep for Kept {
        fn root(&mut self, root: *mut c_void) -> u32 {
            root as usize as u32
        }
        fn code(&mut self, code: &[u8]) -> u32 {
            self.codes.push(code.to_vec());
            self.codes.len() as u32 - 1
        }
        fn lost(&mut self, what: &str) {
            self.lost.push(what.into());
        }
    }

    #[test]
    fn a_stream_is_taken_apart() {
        #[repr(C, align(8))]
        struct Sub<T>(i32, T);
        #[repr(C)]
        struct Stream {
            root: Sub<usize>,
            ms: Sub<D3D12_SHADER_BYTECODE>,
            blend: Sub<D3D12_BLEND_DESC>,
            mask: Sub<u32>,
            raster: Sub<D3D12_RASTERIZER_DESC>,
            depth: Sub<D3D12_DEPTH_STENCIL_DESC>,
            targets: Sub<D3D12_RT_FORMAT_ARRAY>,
            dsv: Sub<DXGI_FORMAT>,
            samples: Sub<DXGI_SAMPLE_DESC>,
            unknown: Sub<u32>,
        }
        let bytes = [1u8, 2, 3];
        let mut s = Stream {
            root: Sub(0, 77),
            ms: Sub(
                25,
                D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bytes.as_ptr().cast(),
                    BytecodeLength: 3,
                },
            ),
            blend: Sub(8, D3D12_BLEND_DESC::default()),
            mask: Sub(9, 5),
            raster: Sub(
                10,
                D3D12_RASTERIZER_DESC {
                    DepthBias: 6,
                    ..Default::default()
                },
            ),
            depth: Sub(11, D3D12_DEPTH_STENCIL_DESC::default()),
            targets: Sub(
                15,
                D3D12_RT_FORMAT_ARRAY {
                    NumRenderTargets: 3,
                    ..Default::default()
                },
            ),
            dsv: Sub(16, DXGI_FORMAT(40)),
            samples: Sub(
                17,
                DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
            ),
            unknown: Sub(99, 0),
        };
        let d = D3D12_PIPELINE_STATE_STREAM_DESC {
            SizeInBytes: size_of::<Stream>(),
            pPipelineStateSubobjectStream: (&raw mut s).cast(),
        };
        let mut kept = Kept::default();
        // SAFETY: the stream above.
        let parts = unsafe { stream(&d, &mut kept) };
        assert_eq!(kept.codes, [vec![1, 2, 3]]);
        assert_eq!(kept.lost.len(), 1, "the unknown subobject is reported");
        assert_eq!(parts.len(), 9);
        assert_eq!(parts[0], Part::Root { root: 77 });
        assert_eq!(parts[1], Part::Code { kind: 25, blob: 0 });
        assert_eq!(
            parts[3],
            Part::Plain {
                kind: 9,
                data: Blob(5u32.to_le_bytes().to_vec())
            }
        );
        let Part::Plain { kind: 10, data } = &parts[4] else {
            panic!("{:?}", parts[4])
        };
        assert_eq!(data.0.len(), size_of::<D3D12_RASTERIZER_DESC>());
        assert_eq!(
            parts[7],
            Part::Plain {
                kind: 16,
                data: Blob(40u32.to_le_bytes().to_vec())
            }
        );
    }

    #[test]
    fn a_truncated_stream_subobject_is_lost() {
        #[repr(C, align(8))]
        struct Sub<T>(i32, T);
        let mut s = Sub(9, 5u32);
        let d = D3D12_PIPELINE_STATE_STREAM_DESC {
            SizeInBytes: 4,
            pPipelineStateSubobjectStream: (&raw mut s).cast(),
        };
        let mut kept = Kept::default();
        // SAFETY: the allocation holds the payload, but the declared stream
        // ends after the subobject's kind.
        let parts = unsafe { stream(&d, &mut kept) };
        assert!(parts.is_empty());
        assert_eq!(
            kept.lost,
            ["a truncated pipeline stream's subobject of type 9, and those after it"]
        );
    }

    #[test]
    fn a_complete_unpadded_final_subobject_is_taken() {
        #[repr(C, align(8))]
        struct Sub<T>(i32, T);
        let mut s = Sub(
            17,
            DXGI_SAMPLE_DESC {
                Count: 4,
                Quality: 7,
            },
        );
        let d = D3D12_PIPELINE_STATE_STREAM_DESC {
            SizeInBytes: 12,
            pPipelineStateSubobjectStream: (&raw mut s).cast(),
        };
        let mut kept = Kept::default();
        // SAFETY: the declared stream covers the kind and complete payload,
        // but not the allocation's trailing alignment padding.
        let parts = unsafe { stream(&d, &mut kept) };
        assert_eq!(
            parts,
            [Part::Plain {
                kind: 17,
                data: Blob([4u32.to_le_bytes(), 7u32.to_le_bytes()].concat()),
            }]
        );
        assert!(kept.lost.is_empty());
    }

    #[test]
    fn stream_subobject_bounds_reject_truncation_and_overflow() {
        assert_eq!(subobject_bounds(0, 4, 4, 8), Some((4, 8)));
        assert_eq!(subobject_bounds(0, 4, 8, 12), Some((4, 16)));
        assert_eq!(subobject_bounds(0, 4, 4, 7), None);
        assert_eq!(
            subobject_bounds(usize::MAX - 3, 8, 16, usize::MAX),
            None
        );
        assert_eq!(
            subobject_bounds(0, usize::MAX - 3, 16, usize::MAX),
            None
        );
        assert_eq!(
            subobject_bounds(usize::MAX - 14, 0, 8, usize::MAX),
            None
        );
    }
}
