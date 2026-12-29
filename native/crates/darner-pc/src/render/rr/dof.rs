//! Depth of field guide for DLSS Ray Reconstruction (`DLSSD.DepthOfFieldGuide`).
//!
//! Right before the first DoF composite draw `shaders/rr_skin.hlsl` records the pre-DoF luminance
//! `(r + 2g + b) * 0.25` into an `R16_FLOAT` guide, and right after the DoF composite finishes it
//! writes the luminance delta (matching NVIDIA DLSS-RR §4.1.13 and Classic `dlss/rr/color_guides.rs`).
use super::*;

/// GTA VI's render-resolution depth-of-field composite pixel shaders (`crates/darner-gpu/src/dof.rs`).
const COMPOSITES: [u64; 2] = [0xfc1d_3a0b_7127_5bae, 0x456f_02b5_2910_aabc];
const PROGRAM: &[u8] = include_bytes!("../../../shaders/rr_skin.dxil");
const WORDS: usize = 4;
/// Less than this is none.
const LEAST: f32 = 1e-6;
pub(super) const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16_FLOAT;

/// The guide, and the frame that recorded both runs last.
struct Dof {
    size: [u32; 2],
    guide: ID3D12Resource,
    whole: Option<u64>,
}

struct Kept {
    pass: Option<Pass>,
    dof: Option<Dof>,
    /// Those that lists on their way may still use.
    left: Vec<(Instant, ID3D12Resource)>,
}

// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Kept {}

static KEPT: Mutex<Kept> = Mutex::new(Kept { pass: None, dof: None, left: Vec::new() });

/// `DARNER_RR_DOF_GUIDE=0` turns it off; enabled by default for RTXPT v2 Arch 2A.
fn wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("DARNER_RR_DOF_GUIDE")
            .is_ok_and(|v| ["0", "off", "false", "no"].contains(&v.trim().to_ascii_lowercase().as_str()))
    })
}

/// Whether a draw with this pixel shader is a GTA VI DoF composite pass.
pub(super) fn composites(pixel: Option<u64>) -> bool {
    pixel.is_some_and(|p| COMPOSITES.contains(&p))
}

/// Records one of the two runs; the picture and the guide are at home, before and after.
pub(super) fn record(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    picture: &Tex,
    behind: bool,
) -> Result<ID3D12Resource, String> {
    let size = size(picture);
    let format = picture
        .view_format(0, false, 0)
        .map(|f| plain(DXGI_FORMAT(f as i32)))
        .ok_or("the picture cannot be read")?;
    let mut kept = held(&KEPT);
    let kept = &mut *kept;
    kept.left.retain(|(since, _)| since.elapsed() < Duration::from_secs(5));
    if kept.dof.as_ref().is_some_and(|d| d.size != size) {
        if behind {
            return Err("the picture changed its size".into());
        }
        kept.left.extend(kept.dof.take().map(|d| (Instant::now(), d.guide)));
    }
    if kept.dof.is_none() {
        if behind {
            return Err("there is nothing from before".into());
        }
        kept.dof = Some(Dof { size, guide: texture(device, size, FORMAT)?, whole: None });
    }
    if kept.pass.is_none() {
        kept.pass = Some(Pass::new(device, PROGRAM, WORDS as u32, 1, 1)?);
    }
    let (Some(pass), Some(dof)) = (&mut kept.pass, &mut kept.dof) else {
        return Err("no guide".into());
    };
    let words = [size[0], size[1], LEAST.to_bits(), u32::from(behind)];
    turn(list, &dof.guide, Is::Home, Is::Written);
    pass.run(
        device,
        list,
        &words,
        &[Some((&picture.resource, format))],
        &[(&dof.guide, FORMAT)],
        size.map(|s| s.div_ceil(8)),
    );
    turn(list, &dof.guide, Is::Written, Is::Home);
    Ok(dof.guide.clone())
}

/// The guide for a picture of this size at frame `now`, if the engine drew DoF for it.
pub(in crate::render) fn guide(render: [u32; 2], now: u64) -> Option<ID3D12Resource> {
    let kept = held(&KEPT);
    let dof = kept.dof.as_ref().filter(|d| d.size == render)?;
    dof.whole.filter(|frame| now.abs_diff(*frame) <= 1)?;
    has("dof");
    Some(dof.guide.clone())
}

impl Recorder {
    /// Before a DoF composite draw, its targets bound: measures pre-DoF luminance on RT0.
    ///
    /// # Safety
    /// As [`Recorder::draw`].
    pub(in crate::render) unsafe fn dof_begins(&mut self) -> bool {
        if self.dof.is_some() || !composites(self.hashes()[2]) || !wanted() {
            return false;
        }
        let Some(picture) = self.bound_colour() else { return false };
        if picture.title.samples != 1 || picture.title.volume() {
            return false;
        }
        self.dof = Some(picture.clone());
        // SAFETY: the caller's.
        unsafe { self.measure_dof(&picture, false) };
        true
    }

    /// Before anything that is not a DoF composite draw: computes the post-DoF luminance delta.
    ///
    /// # Safety
    /// As [`Self::dof_begins`].
    pub(in crate::render) unsafe fn dof_is_over(&mut self) -> bool {
        let Some(picture) = self.dof.take() else { return false };
        // SAFETY: the caller's.
        unsafe { self.measure_dof(&picture, true) };
        true
    }

    unsafe fn measure_dof(&mut self, picture: &Arc<Tex>, behind: bool) {
        let r = self.shared();
        let mut done = Err("there is no list".to_owned());
        // SAFETY: the caller's.
        unsafe {
            self.aside(std::slice::from_ref(picture), |list| {
                done = record(&r.device, list, picture, behind)
            })
        };
        match done {
            Ok(_) if behind => {
                if let Some(dof) = &mut held(&KEPT).dof {
                    dof.whole = Some(r.space.frames());
                    static ONCE_DOF: std::sync::Once = std::sync::Once::new();
                    ONCE_DOF.call_once(|| {
                        tracing::info!(
                            size = ?dof.size,
                            frame = r.space.frames(),
                            "Ray Reconstruction: captured live DLSSD.DepthOfFieldGuide"
                        );
                    });
                }
            }
            Ok(_) => {}
            Err(why) => {
                self.dof = None;
                lacks::<()>("dof", &why);
            }
        }
    }
}
