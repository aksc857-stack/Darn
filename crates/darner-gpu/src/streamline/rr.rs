//! DLSS Ray Reconstruction runs at the title's FidelityFX dispatch.
//! The guide pass reads the G-buffer associated with the dispatch depth.
//! The velocity pass supplies the camera. The opaque reflection tiles supply hit distance.

mod convert;
#[cfg(feature = "diagnostics")]
pub(crate) mod native_history;
pub(super) mod specular_motion;
pub(crate) mod gbuffer;
pub(crate) mod hit;
pub(crate) mod object_motion;
pub(crate) mod energy;
pub(crate) mod glass;
pub(crate) mod water;

use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::*};
use std::sync::{Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32G8X24_TYPELESS, DXGI_FORMAT_R32_UINT};
use windows::core::Interface;

use super::{Sl, abi, plan};

/// `DARNER_RR=1`: Ray Reconstruction is asked for (on only when the value is `1`).
pub(crate) fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var_os("DARNER_RR").is_some_and(|v| v == "1"))
}

/// The two files Streamline's Ray Reconstruction loads from the plugin folder.
pub const FILES: [&str; 2] = ["sl.dlss_d.dll", "nvngx_dlssd.dll"];

/// Where roughness is: the normals' alpha, the red channel of a texture of its own, or gloss
/// (smoothness) in a red channel, roughness being one minus it (`roughness:<n>gloss`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Roughness {
    Packed,
    Slot(usize),
    Gloss(usize),
}

/// How the normals' slot holds the normal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Normals {
    /// As NVIDIA takes them: RGB16F or RGB32F (RGBA16F with roughness in alpha).
    Plain,
    /// `normals:<n>oct24`: an octahedral normal of two 12-bit numbers in the green, blue and
    /// alpha bytes of an 8-bit target, read as one 24-bit number `g | b << 8 | a << 16` whose
    /// upper 12 bits are x and lower 12 bits y, each `q / 2047.5 - 1` ([`convert`]). The red
    /// channel is free for something else (GTA VI keeps gloss there).
    Oct24,
}

/// What the specular slot holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Specular {
    /// Specular albedo as NVIDIA takes it (the guide's 4.2.1, already integrated).
    Albedo,
    /// `specular:<n>f0`: the reflectance at normal incidence (F0), linear; the pass makes the
    /// specular albedo of it ([`convert`]).
    F0,
    /// `specular:<n>f0sq`: F0 kept as `x` with `F0 = 1 - (1 - x²)² = x²(2 - x²)`, which spends
    /// the 8 bits where dielectrics are (F0 0.04 is stored as 0.14).
    F0Squared,
}

/// `DARNER_RR_GBUFFER`: the G-buffer pass and its guides, as
/// `pass:<f0>/<f1>/...,albedo:<slot>,specular:<slot>[f0|f0sq],normals:<slot>[oct24],roughness:<slot>[a|gloss][,specmv:<slot>]`.
/// The formats are the DXGI numbers of the pass's render target views in slot order (`_` for a
/// slot bound with a null view), exactly as `DARNER_RR_PROBE` prints them; `roughness:<n>a`
/// (the normals' slot) is roughness in the normals' alpha, `roughness:<n>gloss` one minus the
/// red channel. Unset: [`BUILT_IN`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Map {
    pub pass: Vec<u32>,
    pub albedo: usize,
    pub specular: usize,
    pub specular_kind: Specular,
    pub normals: usize,
    pub normals_kind: Normals,
    pub roughness: Roughness,
    pub specular_motion: Option<usize>,
}

/// The G-buffer of GTA VI's Xbox Series build (`game_scarlett_master.exe` of 2026-11), read from
/// the title's own shaders, not guessed from pictures (2026-11-29; the shaders themselves stay
/// outside the repository). The pass is the one `DARNER_RR_PROBE` found first in the frame at
/// the render size (1706x960 for 2560x1440), six targets with depth f19:
///
/// - slot 0, an sRGB view (f29) of a typeless f27 texture: diffuse albedo. The G-buffer pixel
///   shaders (`PS_DeferredTextured`, `PS_Cable_Deferred`, `PS_DeferredPedTexturedNC`) export
///   base colour times one minus metalness (read in full in the cable's export); the sRGB view
///   makes it linear when read.
/// - slot 1, f28: red is gloss with the shaders' specular anti-aliasing in it; green, blue and
///   alpha the world-space normal, octahedral, 12+12 bits (the export packs
///   `x * 2047.5 + 2047.5` and `y` the same way into 24 bits). The tiled lighting
///   (`TL_PS_PBR_MATERIAL_*`, every variant read) unpacks those 24 bits with `& 0xfff` and
///   `bfe 12, 12`, scales by `1 / 2047.5`, unfolds the octahedron and takes `1 - red` as the
///   roughness. The normal is world space: the same lighting builds the world position from
///   depth with three affine rays and compares its height with a water level, and the normal is
///   used with it unchanged; NVIDIA takes world or view space (guide 4.1.3).
/// - slot 2, f28: F0, encoded `x = sqrt(1 - sqrt(1 - F0))` per channel (the export:
///   `F0 = lerp(0.04 * k, base, metal)`, then the root twice); the lighting reads
///   `x² (2 - x²)`. A dielectric's 0.04 is stored as 0.14, the 0.13 to 0.14 the pictures showed.
/// - slot 3, f28: material parameters per shader (the cable writes 0.5 plus dither, its dither,
///   1, 1); not a guide.
/// - slot 4, RG16F: the title's own motion vectors (the export is current minus previous
///   screen position plus the jitter; TAA's `CS_Disocclusion` and `CS_ReconstructSurfaces`
///   read it). Camera and object motion, not the specular motion vectors of `specmv`.
/// - slot 5, f28: written by some shaders only (nearly black); not a guide.
///
/// shortcut: two passes of fewer targets on the same textures (`pass:29/28/34`: impostor trees
/// `PS_Octa`, `PS_PropFoliageDeferredTo_GBuffer`) write slot 1 with an 8-bit octahedral normal
/// in red and green instead. The lighting reads every pixel as 24 bits, so either their
/// pixels are told apart elsewhere (stencil) or they come out wrong there too; here they come
/// out as the 24-bit reading says. Measured on the target pictures of 2026-11-29 (frame 9446,
/// every other texel, red, green and blue only): of 90,155 written texels the 27,266 with
/// vegetation's F0 (24 of 255) hold a 12-bit y that is an 8-bit number widened (times 4095/255,
/// its top four bits again as the low four) in 99.9%, against 9.6% of the 50,800 with F0 36
/// (6% by chance): 8-bit normals, but in the same 24-bit packing, which this reading takes
/// rightly. Only 44 texels had a normal without albedo and F0 (written by a pass without those
/// slots). A frame with impostors in view, and the alpha byte, are not measured yet.
///
/// A texel nothing wrote (the sky) is zero in every slot and gets NVIDIA's values for it
/// ([`convert`]).
pub(crate) const BUILT_IN: &str = "pass:29/28/28/28/34/28,albedo:0,specular:2f0sq,normals:1oct24,roughness:1gloss";

/// A slot number and what follows it (`2f0sq`: 2, `f0sq`).
fn slot_and_suffix(key: &str, value: &str) -> Result<(usize, String), String> {
    let digits = value.chars().take_while(char::is_ascii_digit).count();
    let slot = value[..digits].parse::<usize>().map_err(|_| format!("{key}: `{value}` is not a slot number"))?;
    Ok((slot, value[digits..].trim().to_ascii_lowercase()))
}

impl Map {
    pub(crate) fn parse(spec: &str) -> Result<Map, String> {
        let mut pass = None;
        let (mut albedo, mut specular, mut normals, mut roughness, mut specular_motion) = (None, None, None, None, None);
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = part.split_once(':').ok_or_else(|| format!("`{part}` is not key:value"))?;
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
            let plain = |v: &str| match slot_and_suffix(&key, v)? {
                (n, s) if s.is_empty() => Ok(n),
                (_, s) => Err(format!("{key}: `{s}` after the slot means nothing here")),
            };
            match key.as_str() {
                "pass" => {
                    let formats = value
                        .split('/')
                        .map(|f| match f.trim() {
                            "_" => Ok(0),
                            f => f.parse::<u32>().map_err(|_| format!("pass: `{f}` is not a format number")),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    pass = Some(formats);
                }
                "albedo" => albedo = Some(plain(value)?),
                "specular" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Specular::Albedo,
                        "f0" => Specular::F0,
                        "f0sq" => Specular::F0Squared,
                        _ => return Err(format!("specular: `{s}` is not f0 or f0sq")),
                    };
                    specular = Some((n, kind));
                }
                "normals" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Normals::Plain,
                        "oct24" => Normals::Oct24,
                        _ => return Err(format!("normals: `{s}` is not oct24")),
                    };
                    normals = Some((n, kind));
                }
                "roughness" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    if !matches!(s.as_str(), "" | "a" | "gloss") {
                        return Err(format!("roughness: `{s}` is not a or gloss"));
                    }
                    roughness = Some((n, s));
                }
                "specmv" => specular_motion = Some(plain(value)?),
                _ => return Err(format!("unknown key `{key}` (pass, albedo, specular, normals, roughness, specmv)")),
            }
        }
        let missing = |name: &str| format!("no {name} (needs pass, albedo, specular, normals, roughness)");
        let pass = pass.ok_or_else(|| missing("pass"))?;
        let albedo = albedo.ok_or_else(|| missing("albedo"))?;
        let (specular, specular_kind) = specular.ok_or_else(|| missing("specular"))?;
        let (normals, normals_kind) = normals.ok_or_else(|| missing("normals"))?;
        let (rough_slot, how) = roughness.ok_or_else(|| missing("roughness"))?;
        let red_free = normals_kind == Normals::Oct24;
        let roughness = match (how.as_str(), rough_slot == normals) {
            ("a", true) if red_free => {
                return Err(format!("roughness:{rough_slot}a: with normals:{normals}oct24 the alpha holds part of the normal"));
            }
            ("a", true) => Roughness::Packed,
            ("a", false) => {
                return Err(format!(
                    "roughness:{rough_slot}a: roughness in an alpha channel is taken only from the normals' slot ({normals}); a texture of its own is read in red"
                ));
            }
            (_, true) if !red_free => {
                return Err(format!("roughness:{rough_slot} is the normals' slot: write roughness:{rough_slot}a for its alpha"));
            }
            ("gloss", _) => Roughness::Gloss(rough_slot),
            _ => Roughness::Slot(rough_slot),
        };
        let map = Map { pass, albedo, specular, specular_kind, normals, normals_kind, roughness, specular_motion };
        for (name, slot) in map.slots() {
            match map.pass.get(slot) {
                None => return Err(format!("{name}:{slot}: the pass has {} slots", map.pass.len())),
                Some(0) => return Err(format!("{name}:{slot}: that slot is bound with a null view")),
                Some(_) => {}
            }
        }
        Ok(map)
    }

    /// Each guide and its slot.
    fn slots(&self) -> Vec<(&'static str, usize)> {
        let mut slots = vec![("albedo", self.albedo), ("specular", self.specular), ("normals", self.normals)];
        if let Roughness::Slot(s) | Roughness::Gloss(s) = self.roughness {
            slots.push(("roughness", s));
        }
        if let Some(s) = self.specular_motion {
            slots.push(("specmv", s));
        }
        slots
    }

    /// The slot roughness is read from.
    fn roughness_slot(&self) -> usize {
        match self.roughness {
            Roughness::Packed => self.normals,
            Roughness::Slot(s) | Roughness::Gloss(s) => s,
        }
    }

    /// Whether the guides are made by [`convert`]'s pass: some guide is not as NVIDIA takes it
    /// (an encoding, gloss, F0 in place of specular albedo, an sRGB albedo, roughness in the red
    /// channel of the normals' slot). Otherwise the title's textures are tagged as they are.
    pub(crate) fn converts(&self) -> bool {
        self.normals_kind != Normals::Plain
            || self.specular_kind != Specular::Albedo
            || matches!(self.roughness, Roughness::Gloss(_))
            || self.roughness_slot() == self.normals && self.roughness != Roughness::Packed
            || self.pass.get(self.albedo).is_some_and(|&f| srgb(f))
    }

    /// Why [`convert`]'s pass cannot read the normals from a slot it reads as `format`, if it
    /// cannot: normals kept as NVIDIA takes them (`normals:<n>` without an encoding) are read
    /// as they are, and only the float formats hold a signed normal. The same check the slot
    /// gets when it is tagged as it is ([`refuse`]); a map that goes through the pass for
    /// another reason (an sRGB albedo, F0) skipped it, and 8-bit or 10:10:10:2 normals came out
    /// as their unsigned bytes.
    fn plain_normals_refused(&self, format: u32) -> Option<String> {
        if self.normals_kind != Normals::Plain {
            return None;
        }
        let check = if self.roughness == Roughness::Packed { Check::NormalRoughness } else { Check::Normals };
        refuse(check, format)
    }

    /// Each guide's slot, the Streamline buffer it is tagged as, and the format check it gets
    /// (the title's textures tagged as they are, when nothing [`converts`](Map::converts)).
    fn guides(&self) -> Vec<(usize, u32, Check)> {
        let normals = match self.roughness {
            Roughness::Packed => (self.normals, abi::BUFFER_NORMAL_ROUGHNESS, Check::NormalRoughness),
            _ => (self.normals, abi::BUFFER_NORMALS, Check::Normals),
        };
        let mut guides = vec![
            (self.albedo, abi::BUFFER_ALBEDO, Check::Albedo),
            (self.specular, abi::BUFFER_SPECULAR_ALBEDO, Check::Albedo),
            normals,
        ];
        if let Roughness::Slot(s) | Roughness::Gloss(s) = self.roughness {
            guides.push((s, abi::BUFFER_ROUGHNESS, Check::Any));
        }
        if let Some(s) = self.specular_motion {
            guides.push((s, abi::BUFFER_SPECULAR_MOTION_VECTORS, Check::Motion));
        }
        guides
    }
}

/// The G-buffer map, parsed once: `DARNER_RR_GBUFFER`, else [`BUILT_IN`]; `None` for
/// `DARNER_RR_GBUFFER=none` (Ray Reconstruction then never finds its guides).
pub(crate) fn map() -> Option<&'static Result<Map, String>> {
    static MAP: OnceLock<Option<Result<Map, String>>> = OnceLock::new();
    MAP.get_or_init(|| match std::env::var("DARNER_RR_GBUFFER").ok().map(|v| v.trim().to_owned()) {
        Some(v) if v.eq_ignore_ascii_case("none") => None,
        Some(v) if !v.is_empty() => Some(Map::parse(&v)),
        _ => Some(Map::parse(BUILT_IN)),
    })
    .as_ref()
}

fn built_in() -> bool {
    static BUILT_IN_MAP: OnceLock<bool> = OnceLock::new();
    *BUILT_IN_MAP.get_or_init(|| std::env::var("DARNER_RR_GBUFFER").map_or(true, |v| v.trim().is_empty()))
}

/// What a guide's texture format must be (`ProgrammingGuideDLSS_RR.md`, 4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Check {
    /// Linear colour: not sRGB, not typeless.
    Albedo,
    /// RGB16F or RGB32F (signed: a normal has negative parts).
    Normals,
    /// Normals with roughness in alpha: RGBA16F or RGBA32F.
    NormalRoughness,
    /// RG16F or RG32F, as the motion vectors.
    Motion,
    /// Anything a shader reads (not typeless).
    Any,
}

/// DXGI typeless formats: Streamline makes its views in the resource's own format.
fn typeless(format: u32) -> bool {
    matches!(format, 1 | 5 | 9 | 15 | 19 | 22 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97)
}

fn srgb(format: u32) -> bool {
    matches!(format, 29 | 72 | 75 | 78 | 91 | 93 | 99)
}

/// Why `format` cannot be the guide `check` is for, if it cannot.
fn refuse(check: Check, format: u32) -> Option<String> {
    if typeless(format) {
        return Some(format!("its texture is typeless (format {format})"));
    }
    match check {
        Check::Albedo if srgb(format) => Some(format!("it is sRGB (format {format}); NVIDIA takes linear albedo only")),
        Check::Normals if !matches!(format, 2 | 6 | 10) => Some(format!(
            "it is format {format}, not RGB16F or RGB32F; turning other normal encodings into those needs a pass that is not built"
        )),
        Check::NormalRoughness if !matches!(format, 2 | 10) => Some(format!(
            "it is format {format}, not RGBA16F or RGBA32F with roughness in alpha; a conversion pass is not built"
        )),
        Check::Motion if !matches!(format, 16 | 34) => Some(format!("it is format {format}, not RG16F or RG32F")),
        _ => None,
    }
}

fn input_region(texture: &D3D12_RESOURCE_DESC, [width, height]: [u32; 2]) -> bool {
    width > 0 && height > 0
        && texture.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && texture.DepthOrArraySize == 1 && texture.SampleDesc.Count == 1
        && texture.Width >= u64::from(width) && texture.Height >= height
}

fn primary_motion_error(camera: &plan::Camera, motion: &D3D12_RESOURCE_DESC, multiplier: [f32; 2]) -> Option<String> {
    let [width, height] = camera.render;
    if camera.motion_size() != camera.render || !input_region(motion, camera.render) {
        return Some(format!("primary motion vectors need a single-sample 2D {width}x{height} input region"));
    }
    if camera.mvec_scale(multiplier).into_iter().any(|scale| !scale.is_finite() || scale == 0.0) {
        return Some("primary motion vectors need finite, nonzero scale factors".into());
    }
    refuse(Check::Motion, motion.Format.0 as u32).map(|why| format!("primary motion vectors: {why}"))
}

fn buffer_name(kind: u32) -> &'static str {
    match kind {
        abi::BUFFER_ALBEDO => "diffuse albedo",
        abi::BUFFER_SPECULAR_ALBEDO => "specular albedo",
        abi::BUFFER_NORMALS => "normals",
        abi::BUFFER_ROUGHNESS => "roughness",
        abi::BUFFER_NORMAL_ROUGHNESS => "normals with roughness",
        abi::BUFFER_SPECULAR_MOTION_VECTORS => "specular motion vectors",
        abi::BUFFER_SPECULAR_HIT_DISTANCE => "specular hit distance",
        abi::BUFFER_DEPTH => "depth",
        abi::BUFFER_MOTION_VECTORS => "motion vectors",
        abi::BUFFER_SCALING_INPUT_COLOR => "colour",
        abi::BUFFER_SCALING_OUTPUT_COLOR => "output",
        abi::BUFFER_EXPOSURE => "exposure",
        abi::BUFFER_HUDLESS_COLOR => "colour without the interface",
        abi::BUFFER_BIAS_CURRENT_COLOR_HINT => "bias hint",
        _ => "another buffer",
    }
}

/// Ray Reconstruction's functions, once the device is set and the feature is supported.
struct Functions {
    optimal: abi::SlDlssdGetOptimalSettings,
    set_options: abi::SlDlssdSetOptions,
}

static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
/// Supported by the driver and the card (`slIsFeatureSupported`).
static SUPPORTED: AtomicBool = AtomicBool::new(false);
/// Given up for the run: Streamline refused [`GIVE_UP_AFTER`] evaluations in a row.
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static FAILED_IN_A_ROW: AtomicU64 = AtomicU64::new(0);
const GIVE_UP_AFTER: u64 = 30;
/// Upscalings done by Ray Reconstruction, and by SR because it could not, in the whole run.
static USED: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);

/// Which upscaler took the last upscaling: 0 none yet, 1 DLSS SR, 2 Ray Reconstruction.
static LAST_TAKEN: AtomicU8 = AtomicU8::new(0);
/// Changes between the two in the run, for the log.
static SWITCHES: AtomicU64 = AtomicU64::new(0);

fn taken_code(by_rr: bool) -> u8 {
    if by_rr { 2 } else { 1 }
}

/// Whether an upscaling by Ray Reconstruction (`by_rr`) or SR follows one by the other: its
/// history is then of another time, and the frame's constants say to start anew (Fable's review
/// of 2026-11-29: a frame going back to SR after minutes of Ray Reconstruction blended the
/// first frames with what SR had seen when it last ran).
pub(super) fn switching(by_rr: bool) -> bool {
    let last = LAST_TAKEN.load(Relaxed);
    last != 0 && last != taken_code(by_rr)
}

/// The upscaling was recorded by Ray Reconstruction (`by_rr`) or SR.
pub(super) fn took(by_rr: bool) {
    let before = LAST_TAKEN.swap(taken_code(by_rr), Relaxed);
    if before != 0 && before != taken_code(by_rr) {
        let switches = SWITCHES.fetch_add(1, Relaxed) + 1;
        // Every change up to 20, then every 100th: a G-buffer seen only in some frames flips often.
        if switches <= 20 || switches.is_multiple_of(100) {
            tracing::info!(
                switches,
                to = if by_rr { "Ray Reconstruction" } else { "DLSS SR" },
                "DLSS: the upscaler changed; its history starts anew (reset in this frame's constants)"
            );
        }
    }
}

/// The title's camera-relative view and right-handed projection from the fullscreen velocity pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub world_to_view: [[f32; 4]; 4],
    pub view_to_world: [[f32; 4]; 4],
    /// Title origin offset in world axes. The capture records these raw values.
    pub position: [f32; 3],
    pub scale: [f32; 2],
    pub jitter: [f32; 2],
    pub projection: abi::Float4x4,
    pub inverse_projection: abi::Float4x4,
}

struct RecordedView {
    frame: u64,
    viewport: [f32; 2],
    depth: u64,
    view: View,
    prepass: bool,
    consumed: bool,
}

impl RecordedView {
    fn push(views: &mut std::collections::VecDeque<Self>, mut observation: Self) {
        views.retain(|sample| sample.frame >= observation.frame.saturating_sub(FRESH_FRAMES));
        for sample in views.iter() {
            if sample.depth == observation.depth && sample.viewport == observation.viewport
                && sample.view.jitter == observation.view.jitter
            {
                if sample.frame == observation.frame && sample.prepass == observation.prepass && sample.view == observation.view {
                    return;
                }
                if sample.consumed && sample.frame.abs_diff(observation.frame) <= 1 {
                    observation.consumed = true;
                }
            }
        }
        if views.len() == 64 {
            views.pop_front();
        }
        views.push_back(observation);
    }

    /// Whether this is a view of the upscaling with `camera` at present `frame`, over depth texture `depth`.
    fn fits(&self, camera: &plan::Camera, frame: u64, depth: u64) -> bool {
        (frame.saturating_sub(2)..=frame.saturating_add(1)).contains(&self.frame) && self.depth == depth && (0..2).all(|i| {
            let extent = camera.render[i] as f32;
            let jitter = self.view.jitter[i] * extent * [-0.5, 0.5][i];
            (self.viewport[i] - extent).abs() < 0.5 && (jitter - camera.jitter[i]).abs() < 0.015
        })
    }
}

static VIEWS: Mutex<std::collections::VecDeque<RecordedView>> = Mutex::new(std::collections::VecDeque::new());

/// Told at every view [`note_view`] records.
static VIEW_RECORDED: Condvar = Condvar::new();

/// Whether the upscaling before this one had its title camera.
static CAMERA_MATCHED: AtomicBool = AtomicBool::new(false);

/// The longest an upscaling waits for its title camera ([`gather`]).
const CAMERA_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

struct ReflectionHold {
    view: View,
    viewport: [f32; 2],
    present: u64,
    jitter: [f32; 2],
    observations: u8,
}

impl ReflectionHold {
    fn permits_sparse_at(&self, frame: u64) -> bool {
        self.present <= frame && frame - self.present <= 2 && self.observations >= 5
    }

    fn observe(state: &mut Option<Self>, frame: u64, viewport: [f32; 2], view: View) {
        let stable = state.as_ref().is_some_and(|hold| {
            hold.present <= frame && frame - hold.present <= 2 && hold.viewport == viewport
                && hold.view.scale.iter().zip(view.scale).all(|(a, b)| (a - b).abs() < 0.00001)
                && hold.view.position.iter().zip(view.position).all(|(a, b)| (a - b).abs() < 0.001)
                && hold.view.view_to_world[..3].iter().flatten().zip(view.view_to_world[..3].iter().flatten())
                    .all(|(a, b)| (a - b).abs() < 0.0001)
        });
        match state.as_mut() {
            Some(hold) if stable => {
                if hold.present != frame || hold.jitter != view.jitter {
                    hold.observations = hold.observations.saturating_add(1);
                }
                hold.present = frame;
                hold.jitter = view.jitter;
            }
            _ => *state = Some(Self { view, viewport, present: frame, jitter: view.jitter, observations: 1 }),
        }
    }
}

static REFLECTION_HOLD: Mutex<Option<ReflectionHold>> = Mutex::new(None);

fn adaptive_sampling() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("DARNER_RR_HW_SAMPLE_RATE").is_some_and(|v| v == "adaptive"))
}

pub(crate) fn reflection_sample_frame() -> u32 {
    let frame = crate::queue::presented() + 1;
    let mut phase = frame as u32 & darner_shader::emit::REFLECTION_FRAME_COUNT;
    // Mirror rays in alternate windows of 24 presents, for a same-run comparison with sampled rays.
    if crate::asked_for!("DARNER_DIAG_RR_MIRROR_RAYS") && (frame / 24) % 2 == 1 {
        phase |= darner_shader::emit::REFLECTION_FRAME_MIRROR;
    }
    // The title's reflection dither in alternate windows of 8 presents, for a same-run comparison.
    if crate::asked_for!("DARNER_DIAG_RR_DITHER_TOGGLE") && (frame / 8) % 2 == 1 {
        phase |= darner_shader::emit::REFLECTION_FRAME_DITHER;
    }
    if adaptive_sampling() {
        let state = REFLECTION_HOLD.lock().unwrap_or_else(|e| e.into_inner());
        if !state.as_ref().is_some_and(|hold| hold.permits_sparse_at(frame)) {
            return phase | 0x8000_0000;
        }
    }
    phase
}

impl View {
    /// The view in the title's per-view constants, if their first block is a rotation (rows of
    /// unit length at right angles, the fourth row and column those of no translation) and its
    /// inverse is its transpose.
    pub(crate) fn of_constants(bytes: &[u8; 480]) -> Option<View> {
        let word = |i: usize| f32::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]]);
        let block = |at: usize| -> [[f32; 4]; 4] { std::array::from_fn(|r| std::array::from_fn(|c| word(at + r * 4 + c))) };
        let (rotation, inverse) = (block(0), block(32));
        let dot = |a: &[f32; 4], b: &[f32; 4]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let rotation_rows = (0..3).all(|i| {
            (0..3).all(|j| (dot(&rotation[i], &rotation[j]) - f32::from(u8::from(i == j))).abs() < 1e-3) && rotation[i][3] == 0.0
        });
        let no_translation = rotation[3] == [0.0, 0.0, 0.0, 1.0] && inverse[3] == [0.0, 0.0, 0.0, 1.0];
        let transposed = (0..3).all(|i| (0..3).all(|j| (rotation[i][j] - inverse[j][i]).abs() < 1e-4));
        let position = [word(48), word(49), word(50)];
        let mut projection = block(16);
        let scale = [word(16), word(21)];
        if !(rotation_rows && no_translation && transposed && position.iter().all(|v| v.is_finite())
            && projection.iter().flatten().all(|v| v.is_finite()) && scale.iter().all(|&v| v > 0.0)
            && projection[2][3] == -1.0 && projection[3][3] == 0.0)
        {
            return None;
        }
        let jitter = [projection[2][0], projection[2][1]];
        projection[2][0] = 0.0;
        projection[2][1] = 0.0;
        let inverse_projection = plan::invert(&projection)?;
        Some(View { world_to_view: rotation, view_to_world: inverse, position, scale, jitter, projection, inverse_projection })
    }

    pub(super) fn eye_position(&self) -> [f32; 3] {
        self.position.map(|offset| -offset)
    }

    pub(super) fn clip_to_previous(&self, previous: &View) -> abi::Float4x4 {
        let multiply = |left: &abi::Float4x4, right: &abi::Float4x4| {
            std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| left[r][k] * right[k][c]).sum()))
        };
        let mut relative = multiply(&self.view_to_world, &previous.world_to_view);
        let current_eye = self.eye_position();
        let previous_eye = previous.eye_position();
        for (axis, out) in relative[3][..3].iter_mut().enumerate() {
            *out = (0..3).map(|i| (current_eye[i] - previous_eye[i]) * previous.world_to_view[i][axis]).sum();
        }
        multiply(&multiply(&self.inverse_projection, &relative), &previous.projection)
    }
}

pub(crate) fn note_view(bytes: &[u8; 480], viewport: Option<[f32; 2]>, depth: usize) {
    if let Some(view) = View::of_constants(bytes) {
        let frame = crate::queue::presented() + 1;
        #[cfg(feature = "diagnostics")]
        if let Some(viewport) = viewport {
            super::replay_pose::record(frame, viewport, &view);
        }
        let Some(depth) = crate::resource::made_copy(depth as crate::object::This) else { return };
        let prepass = viewport.is_none();
        let viewport = if let Some(viewport) = viewport {
            viewport
        } else {
            // SAFETY: the title's bound depth texture has a live host copy.
            let desc = unsafe { depth.texture.GetDesc() };
            if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.Format != DXGI_FORMAT_R32G8X24_TYPELESS
                || desc.SampleDesc.Count != 1 || desc.DepthOrArraySize != 1
            {
                return;
            }
            [desc.Width as f32, desc.Height as f32]
        };
        if prepass && adaptive_sampling() {
            let mut state = REFLECTION_HOLD.lock().unwrap_or_else(|e| e.into_inner());
            ReflectionHold::observe(&mut state, frame, viewport, view);
        }
        let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
        RecordedView::push(&mut views, RecordedView { frame, viewport, depth: depth.serial, view, prepass, consumed: false });
        VIEW_RECORDED.notify_all();
    }
}

#[cfg(any(feature = "diagnostics", test))]
pub(super) fn velocity_view(camera: &plan::Camera, frame: u64, depth: u64, consume: bool) -> Option<View> {
    associate_view(camera, frame, depth, consume).ok().flatten()
}

fn associate_view(camera: &plan::Camera, frame: u64, depth: u64, consume: bool) -> Result<Option<View>, ()> {
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    views.retain(|v| v.frame >= frame.saturating_sub(FRESH_FRAMES));
    let matches = |sample: &RecordedView| sample.fits(camera, frame, depth);
    let available = |sample: &RecordedView| !sample.consumed && matches(sample);
    let selected = views.iter().rev().find(|sample| !sample.prepass && available(sample))
        .or_else(|| views.iter().rev().find(|sample| available(sample)));
    let Some(selected) = selected else {
        return if views.iter().any(matches) { Err(()) } else { Ok(None) };
    };
    let view = selected.view;
    let prepass = selected.prepass;
    if views.iter().any(|sample| available(sample) && sample.prepass == prepass && sample.view != view) {
        return Err(());
    }
    if prepass {
        tracing::trace!(frame, depth, "Ray Reconstruction: camera from the opaque reflection prepass");
    }
    if consume {
        for sample in views.iter_mut().filter(|sample| matches(sample)) {
            sample.consumed = true;
        }
    }
    Ok(Some(view))
}

/// Whether the feature is loaded (`load_and_init`): asked, with DLSS, and its files in `dir`.
/// Says why not.
pub(super) fn loads(dlss: bool, dir: &std::path::Path) -> bool {
    if !asked() {
        return false;
    }
    if !dlss {
        tracing::warn!("Ray Reconstruction (DARNER_RR=1) stays off: it is a mode of DLSS, and DLSS is off (F1 > DLSS)");
        return false;
    }
    for file in FILES {
        let path = dir.join(file);
        if !path.is_file() {
            tracing::warn!(
                folder = %dir.display(),
                "Ray Reconstruction needs {file} in DARNER_STREAMLINE_DIR; run darner get-dlss to download the SDK"
            );
            return false;
        }
        if let Err(why) = super::verify_signature(&path) {
            tracing::warn!(file = %path.display(), "Ray Reconstruction stays off: {why}");
            return false;
        }
    }
    match map() {
        None => tracing::warn!(
            "Ray Reconstruction is loaded, but DARNER_RR_GBUFFER=none names no G-buffer: DLSS SR upscales (DARNER_RR_PROBE finds it)"
        ),
        Some(Err(why)) => tracing::warn!("Ray Reconstruction: DARNER_RR_GBUFFER: {why}; DLSS SR upscales"),
        Some(Ok(map)) => tracing::info!(
            ?map,
            built_in = built_in(),
            converted = map.converts(),
            "Ray Reconstruction: the G-buffer (DARNER_RR_GBUFFER, else the built-in map of GTA VI's Xbox build); converted: a pass of ours makes the guides of it"
        ),
    }
    true
}

/// After `slInit`: whether the driver supports the feature (logged with its requirements, and
/// the tags Streamline itself lists as required).
pub(super) fn check(sl: &Sl, supported: Result<(), Option<i32>>) -> bool {
    let ok = super::report("DLSS Ray Reconstruction", abi::FEATURE_DLSS_RR, supported, sl).is_ok();
    let mut requirements = super::unsafe_zeroed_requirements();
    // SAFETY: a structure to fill; the tag list it points at belongs to the plugin, which stays loaded.
    let code = unsafe { (sl.get_feature_requirements)(abi::FEATURE_DLSS_RR, &mut requirements) };
    if code == abi::RESULT_OK && !requirements.required_tags.is_null() {
        // SAFETY: `num_required_tags` entries, as the plugin filled them.
        let tags = unsafe { std::slice::from_raw_parts(requirements.required_tags, requirements.num_required_tags as usize) };
        let named: Vec<String> = tags.iter().map(|&t| format!("{t} {}", buffer_name(t))).collect();
        tracing::info!(required = ?named, "DLSS Ray Reconstruction: the tags Streamline says it requires");
    }
    SUPPORTED.store(ok, Release);
    ok && map().is_some_and(Result::is_ok)
}

/// With the device set: the feature's functions (`slDLSSDGetOptimalSettings`, `slDLSSDSetOptions`).
pub(super) fn fetch(sl: &Sl, function: &dyn Fn(u32, &CStr) -> Option<*mut c_void>) {
    if !SUPPORTED.load(Acquire) {
        return;
    }
    let optimal = function(abi::FEATURE_DLSS_RR, c"slDLSSDGetOptimalSettings");
    let set_options = function(abi::FEATURE_DLSS_RR, c"slDLSSDSetOptions");
    super::log_version(sl, abi::FEATURE_DLSS_RR, "DLSS Ray Reconstruction");
    if let (Some(optimal), Some(set_options)) = (optimal, set_options) {
        // SAFETY: the functions of those names have the header's signatures (`sl_dlss_d.h`).
        let functions = unsafe {
            Functions {
                optimal: std::mem::transmute::<*mut c_void, abi::SlDlssdGetOptimalSettings>(optimal),
                set_options: std::mem::transmute::<*mut c_void, abi::SlDlssdSetOptions>(set_options),
            }
        };
        let _ = FUNCTIONS.set(functions);
        tracing::info!("DLSS Ray Reconstruction is ready: it takes the upscalings whose G-buffer guides are all found");
    } else {
        tracing::warn!("DLSS Ray Reconstruction stays off: Streamline gave not both of its functions");
    }
}

/// Ready to be tried on an upscaling.
pub(super) fn ready() -> bool {
    FUNCTIONS.get().is_some() && !GIVEN_UP.load(Relaxed)
}

/// The state of the textures [`convert`] makes.
pub(super) const GUIDE_STATE: u32 = convert::STATE;

/// The guides of one upscaling, as host textures in the states Streamline is told.
pub(super) struct Guides {
    pub(super) view: Option<View>,
    pub(super) textures: Vec<(ID3D12Resource, u32, u32)>,
    /// The depth the specular motion pass starts its virtual point at, where it differs from the
    /// upscale's depth: the glass in front of the room ([`glass::apply`]), in [`GUIDE_STATE`].
    pub(super) reflector_depth: Option<ID3D12Resource>,
    /// The title's texture of the reflection hits' owners, where the hit distance is the opaque trace's.
    pub(super) hit_owners: Option<usize>,
    #[cfg(feature = "diagnostics")]
    pub(super) motion_source: Option<ID3D12Resource>,
    #[cfg(feature = "diagnostics")]
    pub(super) depth_serial: Option<u64>,
    #[cfg(feature = "diagnostics")]
    pub(super) native_hits: Option<[ID3D12Resource; 2]>,
    /// The hit distance the specular motion vectors were made from, for the sequence capture.
    #[cfg(feature = "diagnostics")]
    pub(super) hit_distance: Option<(ID3D12Resource, u32)>,
    packed: bool,
    /// [`convert`]'s pass was recorded into the list: the title's state is set again after
    /// the upscaling even when nothing else is recorded ([`Guides::recorded_work`]).
    converted: bool,
    /// The title's textures, held until the upscaling is recorded ([`gather`]).
    _held: Vec<crate::resource::Held>,
}

impl Guides {
    /// Whether gathering recorded work of its own into the list (the conversion pass: it sets
    /// its own pipeline, root signature and descriptor heap).
    pub(super) fn recorded_work(&self) -> bool {
        self.converted
    }
}

/// How many frames old the last binding of the G-buffer pass may be.
const FRESH_FRAMES: u64 = 4;

/// A title texture of the bound G-buffer pass, pinned and prepared as a shader's input in
/// `host`: the host texture and the state it is in. `Err`: why not.
fn prepared(
    host: &crate::host::HostList,
    bound: &gbuffer::Bound,
    slot: usize,
    name: &str,
    held: &mut Vec<crate::resource::Held>,
    render: [u32; 2],
) -> Result<(ID3D12Resource, u32), String> {
    let Some(source) = bound.slots.get(slot) else {
        return Err(format!("{name}: slot {slot} is not in the bound pass"));
    };
    let prepared = prepared_texture(host, source.resource, &format!("{name} (slot {slot})"), held, render)?;
    if crate::resource::made_copy(source.resource as crate::object::This)
        .is_none_or(|texture| texture.serial != source.serial)
    {
        return Err(format!("{name} (slot {slot}): its G-buffer texture changed"));
    }
    Ok(prepared)
}

/// A title texture pinned and prepared as a shader's input in `host`, at least `least` in size:
/// the host texture and its state. `Err`: why not.
fn prepared_texture(
    host: &crate::host::HostList,
    resource: usize,
    name: &str,
    held: &mut Vec<crate::resource::Held>,
    least: [u32; 2],
) -> Result<(ID3D12Resource, u32), String> {
    // The address is as old as the binding (up to `FRESH_FRAMES` frames, and a list
    // recorded on another thread may reach its upscaling before this frame's G-buffer
    // pass is bound): the title may have released the texture since, and its memory is
    // freed with the last reference. Pinned before anything reads it.
    let Some(pinned) = crate::resource::held_texture(resource) else {
        return Err(format!("{name}: its texture is gone"));
    };
    let resource = pinned.get();
    held.push(pinned);
    if crate::external::prepare_input(host, resource).is_none() {
        return Err(format!("{name}: its texture has no host copy"));
    }
    let wanted = plan::input_state(0xc);
    let Some((texture, legal)) = crate::external::host_texture(host, resource, wanted) else {
        return Err(format!("{name}: its texture has no host copy"));
    };
    if legal != wanted {
        return Err(format!("{name}: its texture cannot be read by a shader"));
    }
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    if !input_region(&desc, least) {
        return Err(format!("{name} needs a single-sample 2D {}x{} input region", least[0], least[1]));
    }
    Ok((texture, legal))
}

/// The guides for an upscaling recorded into `host`, prepared as inputs; `None` (said by
/// [`fallback`]) when one is missing, so the upscaling goes to SR. `None` unsaid when Ray
/// Reconstruction is not ready.
pub(super) fn gather(
    host: &crate::host::HostList,
    camera: &plan::Camera,
    depth: usize,
    primary_depth: Option<&(ID3D12Resource, u32)>,
    motion: Option<&ID3D12Resource>,
    mvec_multiplier: [f32; 2],
) -> Option<Guides> {
    if !ready() {
        return None;
    }
    let map = match map() {
        None => return fallback("DARNER_RR_GBUFFER=none names no G-buffer (albedo, specular albedo, normals, roughness are unknown); DARNER_RR_PROBE finds it"),
        Some(Err(why)) => return fallback(&format!("DARNER_RR_GBUFFER: {why}")),
        Some(Ok(map)) => map,
    };
    if camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE == 0 {
        return fallback("the title's colour is not HDR, and Ray Reconstruction takes HDR colour only");
    }
    let Some((primary_depth, depth_state)) = primary_depth else {
        return fallback("Ray Reconstruction needs primary depth");
    };
    // SAFETY: the upscale holds the depth texture.
    if !input_region(&unsafe { primary_depth.GetDesc() }, camera.render) {
        return fallback("primary depth needs a single-sample 2D region at render resolution");
    }
    let Some(motion) = motion else {
        return fallback("Ray Reconstruction needs primary motion vectors");
    };
    // SAFETY: the upscale holds the motion texture.
    let motion = unsafe { motion.GetDesc() };
    if let Some(why) = primary_motion_error(camera, &motion, mvec_multiplier) {
        return fallback(&why);
    }
    let camera_requested = crate::toggled!("DARNER_RR_CAMERA");
    let depth_serial = camera_requested.then(|| crate::resource::made_copy(depth as crate::object::This).map(|d| d.serial)).flatten();
    // The threads that translate the title's lists (`DARNER_THIN=1`) record the frame's camera (the velocity
    // pass, the reflection prepass) and this upscaling in any order: an upscaling behind one that had its
    // camera waits for its own.
    if built_in() && crate::list::thin::on() && CAMERA_MATCHED.load(Relaxed) && let Some(serial) = depth_serial {
        let deadline = std::time::Instant::now() + CAMERA_WAIT;
        let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
        while !views.iter().any(|sample| !sample.consumed && sample.fits(camera, crate::queue::presented() + 1, serial)) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            views = VIEW_RECORDED.wait_timeout(views, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    let now = crate::queue::presented() + 1;
    let Some(bound) = gbuffer::latest(depth) else {
        return fallback(&format!(
            "the G-buffer pass {} needs the upscale's depth texture",
            gbuffer::pass_key(&map.pass)
        ));
    };
    if !(now.saturating_sub(FRESH_FRAMES)..=now).contains(&bound.frame) {
        return fallback(&format!(
            "the G-buffer pass {} needs a binding within {FRESH_FRAMES} frames of the upscale",
            gbuffer::pass_key(&map.pass)
        ));
    }
    if bound.size != camera.render {
        return fallback(&format!(
            "the G-buffer pass last bound is {}x{}, not the {}x{} render",
            bound.size[0], bound.size[1], camera.render[0], camera.render[1]
        ));
    }
    let reflection = if hit::requested() && map.converts() && map.specular_motion.is_none() {
        hit::take(host, now, depth, camera.jitter, camera.render)
    } else {
        None
    };
    let view = camera_requested.then(|| {
        let camera_view = depth_serial.map_or(Ok(None), |serial| associate_view(camera, now, serial, true));
        match camera_view {
            Ok(Some(view)) => Some(view),
            Ok(None) => reflection.as_ref().and_then(|hit| hit.view),
            Err(()) => None,
        }
    }).flatten();
    CAMERA_MATCHED.store(view.is_some(), Relaxed);
    if built_in() && camera_requested && view.is_none() {
        return fallback("the title camera does not match the upscale jitter and viewport");
    }
    let mut held = Vec::new();
    let mut hit_distance = None;
    let hit_owners = reflection.as_ref().map(|hit| hit.resources[1].get() as usize);
    if hit::requested() && map.converts() && map.specular_motion.is_none() {
        let name = buffer_name(abi::BUFFER_SPECULAR_HIT_DISTANCE);
        let found = match reflection {
            Some(hit::Matched { resources: [distance, owners], stamp, trace, .. }) if view.is_some() => (|| {
                let half = camera.render.map(|pixels| pixels.div_ceil(2));
                let validate = |texture: &ID3D12Resource, format, size: [u32; 2]| {
                    // SAFETY: a live texture.
                    let desc = unsafe { texture.GetDesc() };
                    if desc.Format != format || desc.Width != u64::from(size[0]) || desc.Height != size[1]
                        || desc.SampleDesc.Count != 1 || desc.DepthOrArraySize != 1
                        || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                    {
                        return Err(format!("{name}: unexpected tile input {}x{} format {}", desc.Width, desc.Height, desc.Format.0));
                    }
                    Ok(())
                };
                if depth_state & D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32 == 0 {
                    return Err(format!("{name}: primary depth does not permit compute reads"));
                }
                validate(primary_depth, DXGI_FORMAT_R32G8X24_TYPELESS, camera.render)?;
                let (distance, _) = prepared_texture(host, distance.get() as usize, name, &mut held, half)?;
                // SAFETY: the command list holds the distance texture.
                let desc = unsafe { distance.GetDesc() };
                let grid = if desc.Width == u64::from(camera.render[0]) && desc.Height == camera.render[1] { camera.render } else { half };
                validate(&distance, DXGI_FORMAT_R16G16_FLOAT, grid)?;
                let (owners, _) = prepared_texture(host, owners.get() as usize, name, &mut held, grid)?;
                validate(&owners, DXGI_FORMAT_R32_UINT, grid)?;
                let trace = trace.filter(|_| grid == camera.render).and_then(|(trace, serial)| {
                    let (texture, _) = prepared_texture(host, trace.get() as usize, name, &mut held, grid).ok()?;
                    validate(&texture, DXGI_FORMAT_R11G11B10_FLOAT, grid).ok()?;
                    Some((texture, serial))
                });
                Ok(convert::HitInputs {
                    textures: [distance, owners, primary_depth.clone()],
                    stamp,
                    trace,
                })
            })(),
            Some(_) => Err(format!("{name}: camera matrices are missing")),
            None => Err(format!("{name}: no reflection tile binding matches the upscale depth and size")),
        };
        match found {
            Ok(textures) => {
                once!(info, "Ray Reconstruction: bound reflection tile hit distance");
                hit_distance = Some(textures);
            }
            Err(why) if built_in() && camera_requested => return fallback(&why),
            Err(why) => once!(warn, "Ray Reconstruction: {why}"),
        }
    }
    if map.converts() {
        // Each slot prepared once (GTA VI's normals and roughness share one).
        let mut done: Vec<(usize, ID3D12Resource)> = Vec::new();
        let mut input = |slot: usize, name: &str| -> Result<convert::Input, String> {
            let texture = match done.iter().find(|d| d.0 == slot) {
                Some((_, texture)) => texture.clone(),
                None => {
                    let (texture, _) = prepared(host, &bound, slot, name, &mut held, camera.render)?;
                    done.push((slot, texture.clone()));
                    texture
                }
            };
            Ok(convert::Input { texture, view_format: map.pass[slot] })
        };
        let inputs = (|| -> Result<_, String> {
            Ok([
                input(map.albedo, "diffuse albedo")?,
                input(map.normals, "normals")?,
                input(map.roughness_slot(), "roughness")?,
                input(map.specular, "specular")?,
            ])
        })();
        let inputs = match inputs {
            Ok(inputs) => inputs,
            Err(why) => return fallback(&why),
        };
        if let Some(why) = map.plain_normals_refused(convert::view_format(&inputs[1]).0 as u32) {
            return fallback(&format!("normals (slot {}): {why}", map.normals));
        }
        // Specular motion vectors are tagged as the title has them, beside what the pass makes;
        // prepared before the pass is recorded, so that nothing is refused after it.
        let mut specular_motion = None;
        if let Some(slot) = map.specular_motion {
            let name = buffer_name(abi::BUFFER_SPECULAR_MOTION_VECTORS);
            let (texture, legal) = match prepared(host, &bound, slot, name, &mut held, camera.render) {
                Ok(prepared) => prepared,
                Err(why) => return fallback(&why),
            };
            // SAFETY: a live texture.
            let desc = unsafe { texture.GetDesc() };
            if let Some(why) = refuse(Check::Motion, desc.Format.0 as u32) {
                return fallback(&format!("{name} (slot {slot}): {why}"));
            }
            specular_motion = Some((texture, legal, abi::BUFFER_SPECULAR_MOTION_VECTORS));
        }
        let made = match convert::record(host, camera.render, camera.jitter, convert::Kinds::of(map), &inputs, hit_distance.as_ref(), view) {
            Ok(made) => made,
            Err(why) => return fallback(&format!("the conversion pass: {why}")),
        };
        if water::requested() && hit_distance.is_some() {
            match water::apply(host, camera.render, &made, view, primary_depth, &mut held, FRESH_FRAMES) {
                Ok(true) => once!(info, "Ray Reconstruction: guides of the water surface"),
                Ok(false) => {}
                Err(why) => once!(warn, "Ray Reconstruction: {why}"),
            }
        }
        let mut reflector_depth = None;
        if glass::requested() && hit_distance.is_some() {
            match glass::apply(host, camera.render, &made, view, primary_depth, &mut held, FRESH_FRAMES) {
                Ok(Some(depth)) => {
                    once!(info, "Ray Reconstruction: guides of glass");
                    reflector_depth = Some(depth);
                }
                Ok(None) => {}
                Err(why) => once!(warn, "Ray Reconstruction: {why}"),
            }
        }
        let kinds = [abi::BUFFER_ALBEDO, abi::BUFFER_SPECULAR_ALBEDO, abi::BUFFER_NORMAL_ROUGHNESS, abi::BUFFER_SPECULAR_HIT_DISTANCE];
        let tagged = if hit_distance.is_some() { 4 } else { 3 };
        let mut textures: Vec<_> = made.into_iter().zip(kinds).take(tagged).map(|(t, kind)| (t, convert::STATE, kind)).collect();
        textures.extend(specular_motion);
        return Some(Guides { textures, view, reflector_depth, hit_owners, packed: true, converted: true, _held: held,
            #[cfg(feature = "diagnostics")] motion_source: None, #[cfg(feature = "diagnostics")] depth_serial,
            #[cfg(feature = "diagnostics")] native_hits: None, #[cfg(feature = "diagnostics")] hit_distance: None });
    }
    let mut textures = Vec::new();
    for (slot, kind, check) in map.guides() {
        let name = buffer_name(kind);
        let (texture, legal) = match prepared(host, &bound, slot, name, &mut held, camera.render) {
            Ok(prepared) => prepared,
            Err(why) => return fallback(&why),
        };
        // SAFETY: a live texture.
        let desc = unsafe { texture.GetDesc() };
        if let Some(why) = refuse(check, desc.Format.0 as u32) {
            return fallback(&format!("{name} (slot {slot}): {why}"));
        }
        textures.push((texture, legal, kind));
    }
    Some(Guides { textures, view, reflector_depth: None, hit_owners: None, packed: map.roughness == Roughness::Packed, converted: false, _held: held,
        #[cfg(feature = "diagnostics")] motion_source: None, #[cfg(feature = "diagnostics")] depth_serial,
        #[cfg(feature = "diagnostics")] native_hits: None, #[cfg(feature = "diagnostics")] hit_distance: None })
}

/// Says (once per change of reason) why this upscaling goes to SR; always `None`.
fn fallback(why: &str) -> Option<Guides> {
    FELL_BACK.fetch_add(1, Relaxed);
    static LAST: Mutex<String> = Mutex::new(String::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != why {
        tracing::warn!(
            used = USED.load(Relaxed),
            fell_back = FELL_BACK.load(Relaxed),
            "Ray Reconstruction: {why}; DLSS Super Resolution upscales this frame"
        );
        why.clone_into(&mut last);
    }
    None
}

/// An evaluation Streamline refused: SR takes the frame, and after [`GIVE_UP_AFTER`] in a row
/// Ray Reconstruction is off for the run.
pub(super) fn failed(why: &str) {
    let _ = fallback(&format!("Streamline refused it: {why}"));
    if FAILED_IN_A_ROW.fetch_add(1, Relaxed) + 1 >= GIVE_UP_AFTER && !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!("Ray Reconstruction: {GIVE_UP_AFTER} evaluations in a row refused; off for this run, DLSS SR upscales");
    }
}

/// Evaluations of Ray Reconstruction the driver's NGX refused ([`refused_by_ngx`]), in the run.
static NGX_REFUSED: AtomicU64 = AtomicU64::new(0);

/// Whether a line of Streamline's log is NGX refusing an evaluation of Ray Reconstruction:
/// sl.common says `[sl.dlss_d] NGX evaluate feature failed 0x...`, with the plugin it ran for
/// (`evaluateNGXFeature`, `commonEntry.cpp` of 2.14.16).
pub(super) fn refusal_is_ours(text: &str) -> bool {
    text.contains("NGX evaluate feature failed") && text.contains("[sl.dlss_d]")
}

/// NGX refused an evaluation of Ray Reconstruction (said in Streamline's log, from its log
/// thread: [`refusal_is_ours`]). `slEvaluateFeature` answered ok all the same (sl.dlss_d drops
/// NGX's answer, `dlss_dEntry.cpp`), so [`evaluate`] took the frame as done and [`failed`] never
/// counted it, while the output kept what it had. Counted here instead, apart from DLSS SR's
/// own refusals (`super::ngx_evaluate_failed`, which gives up DLSS and frame generation for the
/// run once nearly every evaluation fails: with these counted there, a Ray Reconstruction the
/// driver refuses took DLSS SR and frame generation down with it after 90 black frames). After
/// [`GIVE_UP_AFTER`] of them Ray Reconstruction is off for the run and DLSS SR upscales. Not in
/// a row: an evaluation NGX took is not said, and the log comes later than the frame.
pub(super) fn refused_by_ngx(text: &str) {
    let refused = NGX_REFUSED.fetch_add(1, Relaxed) + 1;
    if refused >= GIVE_UP_AFTER && !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!(
            refused,
            used = USED.load(Relaxed),
            last = text,
            "Ray Reconstruction: the driver (NGX) refused {GIVE_UP_AFTER} of its evaluations, which leaves the picture as it was; off for this run, DLSS SR upscales"
        );
    }
}

/// What DLSS RR answered for a mode and output: its render range (`[optimal, min, max]`).
static OPTIMAL: Mutex<Vec<(u32, [u32; 2], Option<[[u32; 2]; 3]>)>> = Mutex::new(Vec::new());

/// Ray Reconstruction's options for an upscaling it is meant to take: those for `mode` (the one
/// SR picked for the render) are set, and what it refuses without an evaluation is refused here
/// (a render outside its range for the mode, options Streamline does not take).
///
/// Before the frame's constants are set, because they say whether the upscaler that takes the
/// frame starts anew ([`switching`]), and Streamline takes constants once a frame: other ones for
/// the same frame are answered "duplicated constants" (`super::constants_set_again`). A refusal
/// known here leaves the frame to SR with constants set once, for SR.
pub(super) fn prepare(
    viewport: &abi::ViewportHandle,
    mode: u32,
    camera: &plan::Camera,
    pre_exposure: f32,
    guides: &Guides,
) -> Result<(), String> {
    let functions = FUNCTIONS.get().ok_or("Ray Reconstruction is not ready")?;
    let normal_roughness =
        if guides.packed { abi::DLSSD_NORMAL_ROUGHNESS_PACKED } else { abi::DLSSD_NORMAL_ROUGHNESS_UNPACKED };
    let mut options = abi::DlssdOptions::new(mode, camera.output, normal_roughness);
    options.pre_exposure = pre_exposure;
    if let Some(v) = guides.view {
        let eye = v.eye_position();
        options.world_to_camera_view = v.world_to_view;
        options.camera_view_to_world = v.view_to_world;
        options.camera_view_to_world[3][..3].copy_from_slice(&eye);
        for (axis, offset) in options.world_to_camera_view[3][..3].iter_mut().enumerate() {
            *offset = -(0..3).map(|i| eye[i] * v.world_to_view[i][axis]).sum::<f32>();
        }
    }
    let range = {
        let mut optimal = OPTIMAL.lock().unwrap_or_else(|e| e.into_inner());
        match optimal.iter().find(|(m, o, _)| *m == mode && *o == camera.output) {
            Some(&(_, _, range)) => range,
            None => {
                let mut settings = abi::DlssOptimalSettings {
                    base: abi::BaseStructure::new(abi::DLSSD_OPTIMAL_SETTINGS, 1),
                    ..Default::default()
                };
                // SAFETY: filled options and a structure of `DLSSDOptimalSettings`' layout to fill.
                let code = unsafe { (functions.optimal)(&options, &mut settings) };
                let range = (code == 0 && settings.optimal_render_width > 0).then_some([
                    [settings.optimal_render_width, settings.optimal_render_height],
                    [settings.render_width_min, settings.render_height_min],
                    [settings.render_width_max, settings.render_height_max],
                ]);
                tracing::info!(
                    mode = plan::sl_mode_name(mode),
                    output = ?camera.output,
                    result = abi::result_name(code),
                    ?range,
                    "DLSS Ray Reconstruction: slDLSSDGetOptimalSettings ([optimal, min, max])"
                );
                optimal.push((mode, camera.output, range));
                range
            }
        }
    };
    let render = camera.render;
    if let Some([_, min, max]) = range
        && !(min[0] <= render[0] && min[1] <= render[1] && render[0] <= max[0] && render[1] <= max[1])
    {
        return Err(format!("a {render:?} render is outside its range {min:?}..{max:?} for this mode"));
    }
    // SAFETY: filled options for our viewport.
    let code = unsafe { (functions.set_options)(viewport, &options) };
    if code != 0 {
        return Err(format!("slDLSSDSetOptions: {} ({code})", abi::result_name(code)));
    }
    Ok(())
}

/// Ray Reconstruction recorded into `list` in place of SR, after [`prepare`] set its options
/// and the frame's constants are set: the evaluation of feature `kFeatureDLSS_RR` with SR's own
/// tags (`base`, the viewport first) and the guides. `Ok(true)` when the card's memory was past
/// its budget ([`super::evaluated`]).
pub(super) fn evaluate(
    sl: &Sl,
    token: *mut abi::FrameToken,
    list: *mut c_void,
    mode: u32,
    camera: &plan::Camera,
    base: &[*const abi::BaseStructure],
    guides: &Guides,
) -> Result<bool, String> {
    let render = camera.render;
    let mut resources: Vec<abi::Resource> =
        guides.textures.iter().map(|(t, state, _)| abi::Resource::texture(t.as_raw(), *state)).collect();
    let mut tags: Vec<abi::ResourceTag> = resources
        .iter_mut()
        .zip(&guides.textures)
        .map(|(r, (_, _, kind))| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_EVALUATE, abi::Extent::sized(render)))
        .collect();
    let mut inputs = base.to_vec();
    inputs.extend(tags.iter_mut().map(|t| std::ptr::from_ref(&t.base)));
    // SAFETY: an open command list; inputs (ours and the caller's) that live through the call.
    let code = unsafe { (sl.evaluate_feature)(abi::FEATURE_DLSS_RR, token, inputs.as_ptr(), inputs.len() as u32, list) };
    let over_budget = super::evaluated(code).ok_or_else(|| format!("slEvaluateFeature: {} ({code})", abi::result_name(code)))?;
    FAILED_IN_A_ROW.store(0, Relaxed);
    if USED.fetch_add(1, Relaxed) == 0 {
        let formats: Vec<(&str, i32)> = guides
            .textures
            .iter()
            // SAFETY: live textures.
            .map(|(t, _, kind)| (buffer_name(*kind), unsafe { t.GetDesc() }.Format.0))
            .collect();
        tracing::info!(
            mode = plan::sl_mode_name(mode),
            render = ?render,
            output = ?camera.output,
            packed_roughness = guides.packed,
            guides = ?formats,
            "DLSS Ray Reconstruction: first upscaling recorded in place of DLSS SR"
        );
    }
    Ok(over_budget)
}

/// The title's upscaler is gone: what Ray Reconstruction made for the viewport goes too.
pub(super) fn free(sl: &Sl, viewport: &abi::ViewportHandle) {
    if FUNCTIONS.get().is_none() {
        return;
    }
    // SAFETY: our viewport; nothing that names it is in flight (the caller waited).
    let code = unsafe { (sl.free_resources)(abi::FEATURE_DLSS_RR, viewport) };
    if code != 0 {
        tracing::debug!(code, "DLSS Ray Reconstruction: slFreeResources: {}", abi::result_name(code));
    }
    OPTIMAL.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_reflections_count_fresh_stable_observations() {
        let mut view = View {
            world_to_view: plan::IDENTITY,
            view_to_world: plan::IDENTITY,
            position: [1.0, 2.0, 3.0],
            scale: [1.0; 2],
            jitter: [0.0; 2],
            projection: plan::IDENTITY,
            inverse_projection: plan::IDENTITY,
        };
        let viewport = [1920.0, 1080.0];
        let mut hold = None;
        for frame in [40, 40, 41, 43, 44] {
            ReflectionHold::observe(&mut hold, frame, viewport, view);
            assert!(!hold.as_ref().unwrap().permits_sparse_at(frame));
        }
        view.jitter = [0.125, -0.25];
        ReflectionHold::observe(&mut hold, 44, viewport, view);
        assert!(hold.as_ref().unwrap().permits_sparse_at(44));
        assert!(hold.as_ref().unwrap().permits_sparse_at(46));
        assert!(!hold.as_ref().unwrap().permits_sparse_at(47));

        view.position[0] += 0.01;
        ReflectionHold::observe(&mut hold, 45, viewport, view);
        assert!(!hold.as_ref().unwrap().permits_sparse_at(45));
        for frame in 46..50 {
            ReflectionHold::observe(&mut hold, frame, viewport, view);
        }
        assert!(hold.as_ref().unwrap().permits_sparse_at(49));
        ReflectionHold::observe(&mut hold, 50, [1600.0, 900.0], view);
        assert!(!hold.as_ref().unwrap().permits_sparse_at(50));
    }

    #[test]
    fn a_full_map_parses_with_packed_roughness() {
        let err = Map::parse("pass:28/24/10/_/87, albedo:0, specular:1").unwrap_err();
        assert!(err.contains("no normals"), "{err}");
        let map = Map::parse("pass:28/24/10/_/87,albedo:0,specular:4,normals:2,roughness:2a,specmv:1").unwrap();
        assert_eq!(map.pass, vec![28, 24, 10, 0, 87]);
        assert_eq!((map.albedo, map.specular, map.normals), (0, 4, 2));
        assert_eq!(map.roughness, Roughness::Packed);
        assert_eq!(map.specular_motion, Some(1));
        let kinds: Vec<u32> = map.guides().iter().map(|g| g.1).collect();
        assert_eq!(
            kinds,
            [abi::BUFFER_ALBEDO, abi::BUFFER_SPECULAR_ALBEDO, abi::BUFFER_NORMAL_ROUGHNESS, abi::BUFFER_SPECULAR_MOTION_VECTORS]
        );
    }

    #[test]
    fn roughness_of_its_own_is_tagged_apart_from_the_normals() {
        let map = Map::parse("PASS:10/10/28/41,Albedo:2,specular:1,normals:0,roughness:3").unwrap();
        assert_eq!(map.roughness, Roughness::Slot(3));
        let guides = map.guides();
        assert_eq!(guides[2], (0, abi::BUFFER_NORMALS, Check::Normals));
        assert_eq!(guides[3], (3, abi::BUFFER_ROUGHNESS, Check::Any));
    }

    #[test]
    fn maps_that_cannot_be_right_are_refused_with_the_reason() {
        let err = |s: &str| Map::parse(s).unwrap_err();
        assert!(err("pass:10/28,albedo:1,specular:1,normals:0,roughness:1a").contains("only from the normals' slot"));
        assert!(err("pass:10/28,albedo:1,specular:1,normals:0,roughness:0").contains("write roughness:0a"));
        assert!(err("pass:10/28,albedo:5,specular:1,normals:0,roughness:0a").contains("the pass has 2 slots"));
        assert!(err("pass:10/_,albedo:1,specular:1,normals:0,roughness:0a").contains("null view"));
        assert!(err("pass:10/x,albedo:1").contains("not a format number"));
        assert!(err("albedo:1,specular:1,normals:0,roughness:0a").contains("no pass"));
        assert!(err("pass:10,colour:0").contains("unknown key"));
        assert!(err("pass").contains("not key:value"));
    }

    /// The built-in map is GTA VI's G-buffer, encodings and all, and it needs the pass.
    #[test]
    fn the_built_in_map_names_gta_vis_g_buffer() {
        let map = Map::parse(BUILT_IN).unwrap();
        assert_eq!(map.pass, vec![29, 28, 28, 28, 34, 28]);
        assert_eq!((map.albedo, map.specular, map.normals), (0, 2, 1));
        assert_eq!((map.normals_kind, map.specular_kind, map.roughness), (Normals::Oct24, Specular::F0Squared, Roughness::Gloss(1)));
        assert_eq!(map.specular_motion, None);
        assert!(map.converts());
        assert_eq!(map.roughness_slot(), 1);
    }

    #[test]
    fn encodings_parse_and_what_cannot_be_is_refused() {
        let map = Map::parse("pass:28/10/28,albedo:0,specular:2f0,normals:1,roughness:1a").unwrap();
        assert_eq!((map.specular_kind, map.roughness), (Specular::F0, Roughness::Packed));
        assert!(map.converts(), "F0 needs the pass");
        // As NVIDIA takes them: tagged as they are.
        let plain = Map::parse("pass:28/10/28,albedo:0,specular:2,normals:1,roughness:1a").unwrap();
        assert!(!plain.converts());
        // An sRGB albedo needs the pass even when nothing else does.
        assert!(Map::parse("pass:29/10/28,albedo:0,specular:2,normals:1,roughness:1a").unwrap().converts());
        // Red of the normals' slot is free only with oct24.
        assert_eq!(Map::parse("pass:28/28,albedo:0,specular:0,normals:1oct24,roughness:1").unwrap().roughness, Roughness::Slot(1));
        let err = |s: &str| Map::parse(s).unwrap_err();
        assert!(err("pass:28/28,albedo:0,specular:0,normals:1oct24,roughness:1a").contains("alpha holds part of the normal"));
        assert!(err("pass:28/10,albedo:0,specular:0,normals:1,roughness:1gloss").contains("write roughness:1a"));
        assert!(err("pass:28/28,albedo:0,specular:0x,normals:1,roughness:1a").contains("not f0 or f0sq"));
        assert!(err("pass:28/28,albedo:0,specular:0,normals:1oct12,roughness:1a").contains("not oct24"));
        assert!(err("pass:28/28,albedo:0,specular:0,normals:1,roughness:1b").contains("not a or gloss"));
        assert!(err("pass:28/28,albedo:0srgb,specular:0,normals:1,roughness:1a").contains("means nothing here"));
    }

    /// Normals kept plain that go through the pass for another reason (an sRGB albedo) get the
    /// format check tagged ones get; encoded normals are the pass's to decode.
    #[test]
    fn plain_normals_through_the_pass_are_checked_like_tagged_ones() {
        let map = Map::parse("pass:29/24/28,albedo:0,specular:2,normals:1,roughness:2").unwrap();
        assert!(map.converts());
        assert!(map.plain_normals_refused(24).unwrap().contains("not RGB16F or RGB32F"));
        assert_eq!(map.plain_normals_refused(10), None);
        let packed = Map::parse("pass:29/10/28,albedo:0,specular:2,normals:1,roughness:1a").unwrap();
        assert_eq!(packed.plain_normals_refused(10), None);
        assert!(packed.plain_normals_refused(6).is_some(), "RGB32F has no alpha for the roughness");
        assert_eq!(Map::parse(BUILT_IN).unwrap().plain_normals_refused(28), None);
    }

    /// Fable's review: going between Ray Reconstruction and SR starts the history anew, once.
    #[test]
    fn a_change_of_upscaler_is_a_reset_once() {
        LAST_TAKEN.store(0, Relaxed);
        assert!(!switching(true) && !switching(false), "nothing before the first");
        took(false);
        assert!(!switching(false));
        assert!(switching(true));
        took(true);
        assert!(!switching(true));
        assert!(switching(false));
        LAST_TAKEN.store(0, Relaxed);
    }

    #[test]
    fn formats_are_checked_as_nvidias_guide_asks() {
        // RGBA8 linear albedo is fine, its sRGB twin and its typeless parent are not.
        assert_eq!(refuse(Check::Albedo, 28), None);
        assert!(refuse(Check::Albedo, 29).unwrap().contains("sRGB"));
        assert!(refuse(Check::Albedo, 27).unwrap().contains("typeless"));
        // Normals: RGBA16F and RGB32F; 10:10:10:2 and RGBA8 SNORM need a conversion.
        assert_eq!(refuse(Check::Normals, 10), None);
        assert_eq!(refuse(Check::Normals, 6), None);
        assert!(refuse(Check::Normals, 24).unwrap().contains("not built"));
        assert!(refuse(Check::Normals, 31).unwrap().contains("not built"));
        // Packed roughness needs an alpha: RGB32F has none.
        assert!(refuse(Check::NormalRoughness, 6).is_some());
        assert_eq!(refuse(Check::NormalRoughness, 10), None);
        assert_eq!(refuse(Check::Motion, 34), None);
        assert!(refuse(Check::Motion, 10).is_some());
        assert_eq!(refuse(Check::Any, 61), None);
    }

    #[test]
    fn primary_motion_uses_a_render_sized_float_region() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32G32_FLOAT,
        };
        let render = [1920, 1080];
        let mut camera = plan::Camera {
            jitter: [0.0; 2], motion_scale: [1.0; 2], render, output: [3840, 2160],
            near: 0.1, far: 1000.0, fov_y: 1.0, reset: false, flags: 0,
        };
        let mut motion = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1920,
            Height: 1080,
            DepthOrArraySize: 1,
            Format: DXGI_FORMAT_R16G16_FLOAT,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let multiplier = [1.0; 2];
        assert!(primary_motion_error(&camera, &motion, multiplier).is_none());
        assert!(primary_motion_error(&camera, &motion, [-1.0, 1.0]).is_none());
        for invalid in [0.0, f32::NAN, f32::INFINITY] {
            assert!(primary_motion_error(&camera, &motion, [invalid, 1.0]).is_some());
        }
        camera.motion_scale[1] = f32::NEG_INFINITY;
        assert!(primary_motion_error(&camera, &motion, multiplier).is_some());
        camera.motion_scale[1] = 1.0;
        camera.flags = plan::FFX_DISPLAY_RESOLUTION_MOTION_VECTORS;
        motion.Width = 3840;
        motion.Height = 2160;
        assert!(primary_motion_error(&camera, &motion, multiplier).is_some());
        camera.output = render;
        motion.Format = DXGI_FORMAT_R32G32_FLOAT;
        assert!(primary_motion_error(&camera, &motion, multiplier).is_none());
        motion.Width = 1919;
        assert!(primary_motion_error(&camera, &motion, multiplier).is_some());
        motion.Width = 1920;
        motion.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        assert!(primary_motion_error(&camera, &motion, multiplier).is_some());
    }

    #[test]
    fn rr_inputs_need_a_single_sample_2d_region() {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;

        let mut texture = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 2048,
            Height: 1088,
            DepthOrArraySize: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let render = [1920, 1080];
        assert!(input_region(&texture, render));
        texture.SampleDesc.Count = 4;
        assert!(!input_region(&texture, render));
        texture.SampleDesc.Count = 1;
        texture.DepthOrArraySize = 2;
        assert!(!input_region(&texture, render));
        texture.DepthOrArraySize = 1;
        texture.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        assert!(!input_region(&texture, render));
        texture.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        assert!(!input_region(&texture, [0, 1080]));
        assert!(!input_region(&texture, [1920, 1089]));
    }

    /// sl.common names the plugin an evaluation ran for (`[%s] NGX evaluate feature failed 0x%x`):
    /// Ray Reconstruction's refusals are told from DLSS SR's, which give up DLSS for the run.
    #[test]
    fn ngx_refusals_of_ray_reconstruction_are_told_from_dlss_srs() {
        assert!(refusal_is_ours("[12-01-02][streamline][error]commonEntry.cpp:792[evaluateNGXFeature] [sl.dlss_d] NGX evaluate feature failed 0xbad00005"));
        assert!(!refusal_is_ours("[12-01-02][streamline][error]commonEntry.cpp:792[evaluateNGXFeature] [sl.dlss] NGX evaluate feature failed 0xbad00005"));
        assert!(!refusal_is_ours("[sl.dlss_g] NGX evaluate feature failed 0xbad00005"));
        assert!(!refusal_is_ours("[sl.dlss_d] Missing DLSSDContext inputs"));
    }

    #[test]
    fn nvidias_two_files_and_the_buffer_names() {
        assert_eq!(FILES, ["sl.dlss_d.dll", "nvngx_dlssd.dll"]);
        assert_eq!(buffer_name(abi::BUFFER_NORMAL_ROUGHNESS), "normals with roughness");
    }

    #[test]
    fn reprojects_a_world_point_across_a_camera_turn_and_translation() {
        let projection = [[2.0, 0.0, 0.0, 0.0], [0.0, 3.0, 0.0, 0.0], [0.0, 0.0, 0.0, -1.0], [0.0, 0.0, 0.5, 0.0]];
        let current = View {
            world_to_view: plan::IDENTITY,
            view_to_world: plan::IDENTITY,
            position: [-10.0, 0.0, 0.0],
            scale: [2.0, 3.0],
            jitter: [0.0; 2],
            projection,
            inverse_projection: plan::invert(&projection).unwrap(),
        };
        let rotation = [[0.0, 0.0, -1.0, 0.0], [0.0, 1.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        let previous = View {
            world_to_view: rotation,
            view_to_world: plan::invert(&rotation).unwrap(),
            position: [-12.0, 0.0, 0.0],
            ..current
        };
        let transform = |p: [f32; 4], matrix: abi::Float4x4| -> [f32; 4] {
            std::array::from_fn(|i| (0..4).map(|k| p[k] * matrix[k][i]).sum())
        };
        // Clip coordinates of the world point (13, 1, -4) in each view.
        let a = [6.0, 3.0, 0.5, 4.0];
        let b = [-8.0, 3.0, 0.5, 1.0];
        assert_eq!(transform(a, current.clip_to_previous(&previous)), b);
        assert_eq!(transform(b, previous.clip_to_previous(&current)), a);
    }

    #[test]
    fn a_positive_title_origin_shift_moves_a_static_point_left_in_previous_clip() {
        let projection = [[2.0, 0.0, 0.0, 0.0], [0.0, 3.0, 0.0, 0.0], [0.0, 0.0, 0.0, -1.0], [0.0, 0.0, 0.5, 0.0]];
        let previous = View {
            world_to_view: plan::IDENTITY, view_to_world: plan::IDENTITY, position: [0.0; 3],
            scale: [2.0, 3.0], jitter: [0.0; 2], projection,
            inverse_projection: plan::invert(&projection).unwrap(),
        };
        let current = View { position: [0.25, 0.0, 0.0], ..previous };
        let transform = current.clip_to_previous(&previous);
        let point = [0.0, 0.0, 0.5, 4.0];
        let projected: [f32; 4] = std::array::from_fn(|i| (0..4).map(|k| point[k] * transform[k][i]).sum());
        assert_eq!(projected, [-0.5, 0.0, 0.5, 4.0]);
    }

    #[test]
    fn velocity_view_checks_depth_viewport_jitter_and_present() {
        let camera = plan::Camera { jitter: [0.25, 0.125], motion_scale: [1.0; 2], render: [1920, 1080], output: [3840, 2160],
            near: 0.15, far: 10000.0, fov_y: 1.0, reset: false, flags: 0 };
        let matrix = std::array::from_fn(|r| std::array::from_fn(|c| if r == c { 1.0 } else { 0.0 }));
        let view = View { world_to_view: matrix, view_to_world: matrix, position: [1.0, 2.0, 3.0], scale: [1.0; 2],
            jitter: [-0.25 / 960.0, 0.125 / 540.0], projection: matrix, inverse_projection: matrix };
        let frame = 9876;
        let depth = 55;
        let sample = |frame, view, prepass| RecordedView {
            frame, viewport: [1920.0, 1080.0], depth, view, prepass, consumed: false,
        };
        {
            let mut views = VIEWS.lock().unwrap();
            views.extend([
                RecordedView { depth: 56, ..sample(frame, view, false) },
                RecordedView { viewport: [1910.0, 1080.0], ..sample(frame, view, true) },
                sample(frame, View { jitter: [0.0; 2], ..view }, false),
                sample(frame - 3, view, true),
                sample(frame + 2, view, false),
            ]);
        }
        assert_eq!(velocity_view(&camera, frame, depth, true), None);
        let earlier = View { position: [1.01, 2.0, 3.0], ..view };
        let next = View { jitter: [0.5 / 960.0, 0.375 / 540.0], ..earlier };
        let next_camera = plan::Camera { jitter: [-0.5, 0.375], ..camera };
        {
            let mut views = VIEWS.lock().unwrap();
            views.clear();
            RecordedView::push(&mut views, sample(frame, view, false));
            RecordedView::push(&mut views, sample(frame - 2, earlier, true));
            for _ in 0..96 {
                RecordedView::push(&mut views, sample(frame, next, false));
            }
            assert_eq!(views.len(), 3);
        }
        assert_eq!(velocity_view(&camera, frame, depth, false), Some(view));
        assert_eq!(velocity_view(&camera, frame, depth, true), Some(view));
        assert_eq!(velocity_view(&camera, frame, depth, true), None);
        assert_eq!(associate_view(&camera, frame, depth, true), Err(()));
        assert_eq!(velocity_view(&next_camera, frame, depth, true), Some(next));
        {
            let mut views = VIEWS.lock().unwrap();
            RecordedView::push(&mut views, sample(frame + 1, view, true));
        }
        assert_eq!(velocity_view(&camera, frame, depth, true), None);
        assert_eq!(associate_view(&camera, frame, depth, true), Err(()));
        {
            let mut views = VIEWS.lock().unwrap();
            views.clear();
            views.extend([sample(frame - 2, earlier, true), sample(frame + 1, view, false), sample(frame, earlier, false)]);
        }
        assert_eq!(velocity_view(&camera, frame, depth, true), None);
        {
            let mut views = VIEWS.lock().unwrap();
            views.retain(|record| record.prepass);
        }
        assert_eq!(velocity_view(&camera, frame, depth, true), Some(earlier));
        VIEWS.lock().unwrap().clear();
    }

    #[test]
    fn the_camera_of_the_per_view_constants() {
        let mut words = [0f32; 120];
        let rotation = [[0.64794, 0.01922, 0.76145], [0.76169, -0.01635, -0.64773], [0.0, 0.99968, -0.02524]];
        for r in 0..3 {
            for c in 0..3 {
                words[r * 4 + c] = rotation[r][c];
                words[32 + c * 4 + r] = rotation[r][c];
            }
        }
        words[15] = 1.0;
        words[47] = 1.0;
        words[48..51].copy_from_slice(&[2557.3, 5933.757, -3.45329]);
        // The police cutscene's projection (4 Dec): 16:9, jittered, reversed depth.
        (words[16], words[21], words[24], words[25], words[27], words[30]) = (1.357656, 2.4136107, -0.000235, 0.000279, -1.0, 0.15);
        let bytes: [u8; 480] = std::array::from_fn(|i| words[i / 4].to_le_bytes()[i % 4]);
        let view = View::of_constants(&bytes).expect("a rotation");
        assert_eq!(view.position, [2557.3, 5933.757, -3.45329]);
        assert_eq!(view.eye_position(), [-2557.3, -5933.757, 3.45329]);
        assert_eq!(view.scale, [1.357656, 2.4136107]);
        assert_eq!(view.jitter, [-0.000235, 0.000279]);
        assert_eq!(view.projection[2], [0.0, 0.0, 0.0, -1.0]);
        let forward = view.view_to_world[2].map(|x| -x);
        assert!(forward[0] < -0.7 && forward[1] > 0.6 && forward[2].abs() < 0.05, "{forward:?}");
        // A block that is no rotation (the reflections' other constants) is none.
        let mut other = words;
        other[0] = 960.0;
        let bytes: [u8; 480] = std::array::from_fn(|i| other[i / 4].to_le_bytes()[i % 4]);
        assert!(View::of_constants(&bytes).is_none());
    }
}
