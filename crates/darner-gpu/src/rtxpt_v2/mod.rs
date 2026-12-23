//! RTXPT v2 — Clean, minimal NVIDIA RTXPT v1.9.0 + Direct DLSS Ray Reconstruction path tracer.
//!
//! Architecture:
//!   GTA VI provides the 3D world (camera, G-buffer, `SceneBVH`, `t_RageRouting`, sky, sun, 512B lights);
//!   unmodified upstream NVIDIA RTXPT v1.9.0 renders in pre-exposed HDR (`middle grey = 0.18`);
//!   NVIDIA NGX DLSS Ray Reconstruction denoises directly from RTXPT's official `PrepareDLSSRRGuides`;
//!   GTA VI performs downstream tonemapping and HUD.

pub mod abi;
pub mod dumper;
pub mod execute;
pub mod frame_inputs;
pub mod freeze;
pub mod lights_baker;
pub mod live_suite;
pub mod mat_audit;
pub mod material_sidecar;
pub mod omm_baker;
pub mod pipelines;
pub mod rage_decode;
pub mod resources;
pub mod root_sig;
pub mod rtxdi_pass;

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

/// Hardware ray-tracing capabilities queried from the live D3D12 device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub raytracing_tier: i32,
    pub highest_sm: i32,
    pub sm66_bindless: bool,
    pub int64_atomics: bool,
    pub dxr12_ser_omm: bool,
}

impl Capabilities {
    /// Queries D3D12 RaytracingTier, Shader Model (up to SM 6.9), and 64-bit atomics.
    pub fn query(device: &ID3D12Device) -> Self {
        let mut opts5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: `opts5` is plain output data sized with `size_of_val`.
        let raytracing_tier = unsafe {
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS5,
                    (&raw mut opts5).cast(),
                    std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>() as u32,
                )
                .map(|()| opts5.RaytracingTier.0)
                .unwrap_or(0)
        };

        let mut opts9 = D3D12_FEATURE_DATA_D3D12_OPTIONS9::default();
        // SAFETY: `opts9` is plain output data sized with `size_of_val`.
        let int64_atomics = unsafe {
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS9,
                    (&raw mut opts9).cast(),
                    std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS9>() as u32,
                )
                .is_ok()
                && opts9.AtomicInt64OnTypedResourceSupported.as_bool()
                && opts9.AtomicInt64OnGroupSharedSupported.as_bool()
        };

        let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
            HighestShaderModel: D3D_SHADER_MODEL(0x69), // SM 6.9 (DXR 1.2 native SER + OMM)
        };
        // SAFETY: `sm` is plain in/out feature query data.
        let highest_sm = unsafe {
            if device
                .CheckFeatureSupport(
                    D3D12_FEATURE_SHADER_MODEL,
                    (&raw mut sm).cast(),
                    std::mem::size_of::<D3D12_FEATURE_DATA_SHADER_MODEL>() as u32,
                )
                .is_ok()
            {
                sm.HighestShaderModel.0
            } else {
                let mut sm66 = D3D12_FEATURE_DATA_SHADER_MODEL {
                    HighestShaderModel: D3D_SHADER_MODEL_6_6,
                };
                if device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_SHADER_MODEL,
                        (&raw mut sm66).cast(),
                        std::mem::size_of::<D3D12_FEATURE_DATA_SHADER_MODEL>() as u32,
                    )
                    .is_ok()
                {
                    sm66.HighestShaderModel.0
                } else {
                    0
                }
            }
        };
        let sm66_bindless = highest_sm >= D3D_SHADER_MODEL_6_6.0;
        let sm69 = highest_sm >= 0x69;
        // DXR 1.2 + native SER/OMM requires D3D12_RAYTRACING_TIER_1_2 (12) and SM 6.9 (0x69).
        let dxr12_ser_omm = raytracing_tier >= 12 && sm69;

        Self {
            raytracing_tier,
            highest_sm,
            sm66_bindless,
            int64_atomics,
            dxr12_ser_omm,
        }
    }
}

/// Returns true unless the user explicitly disables DXR 1.2 SER/OMM via `DARNER_RTXPT_V2_DXR12=0`.
pub fn dxr12_allowed() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| {
        let raw = std::env::var("DARNER_RTXPT_V2_DXR12").unwrap_or_default();
        !matches!(raw.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
    })
}

/// Official upstream RTXPT NEE light-sampling algorithm (`DARNER_RTXPT_V2_NEE=uniform|power|neeat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum NeeMode {
    Uniform = 0,
    Power = 1,
    NeeAt = 2,
}

/// Official upstream NVIDIA RTXDI ReSTIR mode (`DARNER_RTXPT_V2_RESTIR=off|di|gi|both|pt`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestirMode {
    Off,
    Di,
    Gi,
    Both,
    /// Official upstream RTXDI ReSTIR PT Enhanced (Footprint Reconnection + Duplication History
    /// Reduction + Hybrid Shift multi-bounce indirect, paired with ReSTIR DI primary direct lighting).
    Pt,
}

impl RestirMode {
    pub const fn use_di(self) -> bool {
        matches!(self, Self::Di | Self::Both | Self::Pt)
    }
    pub const fn use_gi(self) -> bool {
        matches!(self, Self::Gi | Self::Both)
    }
    pub const fn use_pt(self) -> bool {
        matches!(self, Self::Pt)
    }
    pub const fn any(self) -> bool {
        !matches!(self, Self::Off)
    }
}

static STATE_INIT: OnceLock<()> = OnceLock::new();
static LIVE_MODE: AtomicU8 = AtomicU8::new(0); // 0=Off, 1=Reference, 2=Ultra, 3=High
static LIVE_RESTIR: AtomicU8 = AtomicU8::new(0); // 0=Off, 1=Di, 2=Gi, 3=Both, 4=Pt
static LIVE_NEE: AtomicU8 = AtomicU8::new(2); // 0=Uniform, 1=Power, 2=NeeAt
static LIVE_PRESET: AtomicU8 = AtomicU8::new(0); // 0=Auto/Full, 1=UltraPerf, 2=Perf, 3=Balanced, 4=Quality, 5=UltraQuality, 6=Full
static LIVE_SUBSAMPLE: AtomicU8 = AtomicU8::new(0); // 0=PresetDefault, 1=Off, 2=3/4, 3=1/2, 4=1/4
static LIVE_ARMED: AtomicBool = AtomicBool::new(false);
static CONFIG_GEN: AtomicU64 = AtomicU64::new(1);
static DLSS_RESET_PENDING: AtomicBool = AtomicBool::new(false);

fn encode_mode(m: Mode) -> u8 {
    match m {
        Mode::Off => 0,
        Mode::Reference => 1,
        Mode::Ultra => 2,
        Mode::High => 3,
    }
}

fn decode_mode(v: u8) -> Mode {
    match v {
        1 => Mode::Reference,
        2 => Mode::Ultra,
        3 => Mode::High,
        _ => Mode::Off,
    }
}

fn encode_restir(r: RestirMode) -> u8 {
    match r {
        RestirMode::Off => 0,
        RestirMode::Di => 1,
        RestirMode::Gi => 2,
        RestirMode::Both => 3,
        RestirMode::Pt => 4,
    }
}

fn decode_restir(v: u8) -> RestirMode {
    match v {
        1 => RestirMode::Di,
        2 => RestirMode::Gi,
        3 => RestirMode::Both,
        4 => RestirMode::Pt,
        _ => RestirMode::Off,
    }
}

fn encode_nee(n: NeeMode) -> u8 {
    match n {
        NeeMode::Uniform => 0,
        NeeMode::Power => 1,
        NeeMode::NeeAt => 2,
    }
}

fn decode_nee(v: u8) -> NeeMode {
    match v {
        0 => NeeMode::Uniform,
        1 => NeeMode::Power,
        _ => NeeMode::NeeAt,
    }
}

fn ensure_init() {
    STATE_INIT.get_or_init(|| {
        let mode = parse_mode(&std::env::var("DARNER_RTXPT_V2").unwrap_or_default());
        LIVE_MODE.store(encode_mode(mode), Ordering::Relaxed);

        let restir_raw = std::env::var("DARNER_RTXPT_V2_RESTIR").unwrap_or_default();
        let restir = match restir_raw.trim().to_ascii_lowercase().as_str() {
            "di" | "restir-di" => RestirMode::Di,
            "gi" | "restir-gi" => RestirMode::Gi,
            "both" | "digi" | "di+gi" | "all" | "1" | "on" | "true" => RestirMode::Both,
            "pt" | "restir-pt" | "restir_pt" | "enhanced" => RestirMode::Pt,
            _ => RestirMode::Off,
        };
        LIVE_RESTIR.store(encode_restir(restir), Ordering::Relaxed);

        let nee_raw = std::env::var("DARNER_RTXPT_V2_NEE").unwrap_or_default();
        let nee = match nee_raw.trim().to_ascii_lowercase().as_str() {
            "0" | "uniform" => NeeMode::Uniform,
            "1" | "power" | "power+" => NeeMode::Power,
            _ => NeeMode::NeeAt,
        };
        LIVE_NEE.store(encode_nee(nee), Ordering::Relaxed);

        let preset_raw = std::env::var("DARNER_RTXPT_V2_PRESET").unwrap_or_default();
        let preset_code = match preset_raw.trim().to_ascii_lowercase().as_str() {
            "ultra-performance" | "ultra_performance" | "ultraperf" | "0" => 1,
            "performance" | "perf" | "1" => 2,
            "balanced" | "2" => 3,
            "quality" | "3" => 4,
            "ultra-quality" | "ultra_quality" | "ultraquality" | "4" => 5,
            "full" | "1spp" => 6,
            _ => 0,
        };
        LIVE_PRESET.store(preset_code, Ordering::Relaxed);

        let sub_raw = std::env::var("DARNER_RTXPT_V2_SUBSAMPLE").unwrap_or_default();
        let sub_code = match sub_raw.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "full" | "1" | "1spp" => 1,
            "3/4" | "3q" | "three-quarters" | "0.75" => 2,
            "1/2" | "half" | "2" | "0.5" => 3,
            "1/4" | "quarter" | "3" | "0.25" => 4,
            _ => 0,
        };
        LIVE_SUBSAMPLE.store(sub_code, Ordering::Relaxed);

        let live_env = std::env::var("DARNER_RTXPT_V2_LIVE").unwrap_or_default();
        let live_flag = matches!(live_env.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes");
        let has_suite = std::env::var_os("DARNER_RTXPT_V2_SUITE").is_some_and(|v| !v.is_empty());
        let has_ctrl = std::env::var_os("DARNER_RTXPT_V2_CONTROL_FILE").is_some_and(|v| !v.is_empty());
        if mode != Mode::Off || live_flag || has_suite || has_ctrl {
            LIVE_ARMED.store(true, Ordering::Relaxed);
        }

        if let Ok(prof) = std::env::var("DARNER_RTXPT_V2_PROFILE") {
            let p = prof.trim();
            if !p.is_empty() {
                apply_profile_inner(p, false);
            }
        }
    });
}

/// Active RTXDI ReSTIR mode (defaults to `Off` to match upstream RTXPT v1.9.0 with DLSS-RR,
/// where NEE-AT + SHaRC is the default and ReSTIR DI/GI/PT is opt-in via override or live switch).
pub fn restir_mode() -> RestirMode {
    ensure_init();
    decode_restir(LIVE_RESTIR.load(Ordering::Relaxed))
}

/// Active NEE light-sampling mode (defaults to upstream NVIDIA `NeeAt` = 2).
pub fn nee_mode() -> NeeMode {
    ensure_init();
    decode_nee(LIVE_NEE.load(Ordering::Relaxed))
}

/// Official upstream NVIDIA RTXPT sub-sampling rate (`SampleUI.h:231`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum SubSamplingMode {
    Off = 0,
    ThreeQuarters = 1,
    Half = 2,
    Quarter = 3,
}

impl SubSamplingMode {
    /// Returns the exact SobolBlock (`N = 8`) dispatch dimensions `(width, height)` per `SubSampling.h:115`.
    pub const fn sobol_dispatch_dims(self, render: [u32; 2]) -> [u32; 2] {
        let [w, h] = render;
        let bx = w.div_ceil(8);
        let by = h.div_ceil(8);
        match self {
            Self::Off => [w, h],
            Self::ThreeQuarters => [bx * 48, by], // 64 * 3 / 4 = 48 samples / 8x8 block
            Self::Half => [bx * 32, by],          // 64 * 1 / 2 = 32 samples / 8x8 block
            Self::Quarter => [bx * 16, by],       // 64 * 1 / 4 = 16 samples / 8x8 block
        }
    }
}

/// Official upstream NVIDIA RTXPT performance presets (`SampleUI.cpp:54-81`), plus `Full` (1 spp default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Full,
    UltraPerformance,
    Performance,
    Balanced,
    Quality,
    UltraQuality,
}

/// Resolved runtime parameters for the active preset (matches `PerformancePreset` in `SampleUI.cpp`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresetConfig {
    pub preset: Preset,
    pub sub_sampling: SubSamplingMode,
    pub nee_candidate_samples: u32,
    pub nee_full_samples: u32,
    pub bounce_count: u32,
    pub diffuse_bounce_count: u32,
    pub tex_lod_bias: f32,
    pub env_diffuse_mip_level: f32,
    pub active_denoising_layers: u32,
    pub allow_psr: bool,
    pub omm_force_2state: bool,
}

impl Preset {
    pub const fn config(self) -> PresetConfig {
        match self {
            // Default `DARNER_RTXPT_V2=ultra` 1 spp path: 1 full NEE visibility ray per bounce
            // (matching upstream `Balanced`/`Performance` ray budget while keeping full 1 spp & 4 bounces).
            Self::Full => PresetConfig {
                preset: Self::Full,
                sub_sampling: SubSamplingMode::Off,
                nee_candidate_samples: 5,
                nee_full_samples: 1,
                bounce_count: 4,
                diffuse_bounce_count: 2,
                tex_lod_bias: 0.0,
                env_diffuse_mip_level: 0.0,
                active_denoising_layers: 3,
                allow_psr: true,
                omm_force_2state: false,
            },
            // Low-cost NEE-AT preset (strictly cheaper than Balanced and Full; keeps 3 denoising layers
            // and PSR enabled so glass reflections stay intact instead of dropping Plane 2).
            Self::UltraPerformance => PresetConfig {
                preset: Self::UltraPerformance,
                sub_sampling: SubSamplingMode::Half,
                nee_candidate_samples: 3,
                nee_full_samples: 1,
                bounce_count: 3,
                diffuse_bounce_count: 1,
                tex_lod_bias: 0.0,
                env_diffuse_mip_level: 3.0,
                active_denoising_layers: 3,
                allow_psr: true,
                omm_force_2state: false,
            },
            // Official `s_performancePresets[1]` ("Performance") in `SampleUI.cpp:61`.
            Self::Performance => PresetConfig {
                preset: Self::Performance,
                sub_sampling: SubSamplingMode::Half,
                nee_candidate_samples: 3,
                nee_full_samples: 1,
                bounce_count: 3,
                diffuse_bounce_count: 1,
                tex_lod_bias: -0.5,
                env_diffuse_mip_level: 2.0,
                active_denoising_layers: 3,
                allow_psr: true,
                omm_force_2state: false,
            },
            // Balanced NEE-AT preset (3/4 sub-sampling, strictly between Low and Full).
            Self::Balanced => PresetConfig {
                preset: Self::Balanced,
                sub_sampling: SubSamplingMode::ThreeQuarters,
                nee_candidate_samples: 5,
                nee_full_samples: 1,
                bounce_count: 3,
                diffuse_bounce_count: 2,
                tex_lod_bias: -1.0,
                env_diffuse_mip_level: 2.0,
                active_denoising_layers: 3,
                allow_psr: true,
                omm_force_2state: false,
            },
            // Official `s_performancePresets[3]` ("Quality") in `SampleUI.cpp:71`.
            Self::Quality => PresetConfig {
                preset: Self::Quality,
                sub_sampling: SubSamplingMode::ThreeQuarters,
                nee_candidate_samples: 3,
                nee_full_samples: 2,
                bounce_count: 24,
                diffuse_bounce_count: 3,
                tex_lod_bias: -1.5,
                env_diffuse_mip_level: 2.0,
                active_denoising_layers: 3,
                allow_psr: true,
                omm_force_2state: false,
            },
            // Official `s_performancePresets[4]` ("Ultra Quality") in `SampleUI.cpp:76`.
            Self::UltraQuality => PresetConfig {
                preset: Self::UltraQuality,
                sub_sampling: SubSamplingMode::ThreeQuarters,
                nee_candidate_samples: 3,
                nee_full_samples: 2,
                bounce_count: 48,
                diffuse_bounce_count: 3,
                tex_lod_bias: -1.5,
                env_diffuse_mip_level: 1.0,
                active_denoising_layers: 3,
                allow_psr: true,
                omm_force_2state: false,
            },
        }
    }
}

/// Resolves the active preset + optional live/env sub-sampling override.
pub fn active_preset_config(mode: Mode) -> PresetConfig {
    ensure_init();
    let preset = match LIVE_PRESET.load(Ordering::Relaxed) {
        1 => Preset::UltraPerformance,
        2 => Preset::Performance,
        3 => Preset::Balanced,
        4 => Preset::Quality,
        5 => Preset::UltraQuality,
        6 => Preset::Full,
        _ => match mode {
            Mode::High => Preset::Balanced,
            _ => Preset::Full,
        },
    };
    let mut cfg = preset.config();
    match LIVE_SUBSAMPLE.load(Ordering::Relaxed) {
        1 => cfg.sub_sampling = SubSamplingMode::Off,
        2 => cfg.sub_sampling = SubSamplingMode::ThreeQuarters,
        3 => cfg.sub_sampling = SubSamplingMode::Half,
        4 => cfg.sub_sampling = SubSamplingMode::Quarter,
        _ => {}
    }
    // Upstream invariant (`SampleUI.h:165`): ReSTIR DI/GI/PT requires 1 spp (no sub-sampling).
    if restir_mode().any() {
        cfg.sub_sampling = SubSamplingMode::Off;
    }
    cfg
}

/// Active RTXPT v2 runtime mode (`DARNER_RTXPT_V2=off|reference|ultra|high`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    /// Unmodified NVIDIA RTXPT `PT_REFERENCE` multi-bounce oracle (zero SHaRC, zero denoiser).
    Reference,
    /// Standard RTXPT `BuildLayers`/`PrimaryVBuffer` + SHaRC + `Fill` + `PrepareDLSSRRGuides` + Direct DLSS-RR.
    Ultra,
    /// Lighter bounce/sub-sampling preset for standard RTXPT + Direct DLSS-RR.
    High,
}

/// Primary surface source (`DARNER_RTXPT_V2_PRIMARY=gbuffer|bvh`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimarySource {
    /// Populate `DenoisingLayer[0]` from GTA VI's raster G-buffer via single-source-of-truth `RageMaterial.hlsli`.
    GBuffer,
    /// Trace primary camera rays directly into `SceneBVH` via unmodified RTXPT `BuildLayers` (A/B oracle).
    Bvh,
}

/// Returns the active RTXPT v2 mode (`DARNER_RTXPT_V2`, live-mutable via [`apply_profile`]).
pub fn mode() -> Mode {
    ensure_init();
    decode_mode(LIVE_MODE.load(Ordering::Relaxed))
}

pub fn parse_mode(raw: &str) -> Mode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "ultra" | "on" | "true" => Mode::Ultra,
        "high" => Mode::High,
        "ref" | "reference" => Mode::Reference,
        _ => Mode::Off,
    }
}

/// Returns true when RTXPT v2 is actively rendering this frame (`mode() != Mode::Off`).
pub fn is_enabled() -> bool {
    mode() != Mode::Off
}

/// Returns true when passive read-only capture hooks (lights, sky, clouds, G-buffer, TLAS)
/// should stay armed so live switching from `stock` to any RTXPT v2 path works immediately.
pub fn is_armed() -> bool {
    ensure_init();
    LIVE_ARMED.load(Ordering::Relaxed) || is_enabled()
}

/// Monotonic generation bumped on every live profile switch (used to flush temporal/accum state).
pub fn config_generation() -> u64 {
    CONFIG_GEN.load(Ordering::Acquire)
}

/// Returns true once after a live mode switch so DLSS-RR / DLSS-SR flushes temporal history.
pub fn take_dlss_reset() -> bool {
    DLSS_RESET_PENDING.swap(false, Ordering::AcqRel)
}

/// Returns the canonical profile name for the current live RTXPT v2 configuration.
pub fn active_profile_name() -> &'static str {
    match mode() {
        Mode::Off => "stock",
        Mode::Reference => "reference",
        Mode::Ultra | Mode::High => match restir_mode() {
            RestirMode::Pt => "restir-pt",
            RestirMode::Both => "restir-both",
            RestirMode::Di => "restir-di",
            RestirMode::Gi => "restir-gi",
            RestirMode::Off => match active_preset_config(mode()).preset {
                Preset::UltraPerformance => "ultra-performance",
                Preset::Performance => "performance",
                Preset::Balanced => "balanced",
                Preset::Quality => "quality",
                Preset::UltraQuality => "ultra-quality",
                Preset::Full => match nee_mode() {
                    NeeMode::Uniform => "uniform",
                    NeeMode::Power => "power",
                    NeeMode::NeeAt => "neeat",
                },
            },
        },
    }
}

/// Switches RTXPT v2 live to any named profile without restarting the game.
/// Returns `true` if the profile name was recognized.
pub fn apply_profile(raw: &str) -> bool {
    ensure_init();
    apply_profile_inner(raw, true)
}

fn apply_profile_inner(raw: &str, log_switch: bool) -> bool {
    let (new_mode, new_restir, new_nee, new_preset, new_sub): (Mode, RestirMode, NeeMode, u8, u8) =
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "stock" | "off" | "0" => (Mode::Off, RestirMode::Off, NeeMode::NeeAt, 6, 1),
            "neeat" | "nee-at" | "ultra" | "full" | "1" | "on" => (Mode::Ultra, RestirMode::Off, NeeMode::NeeAt, 6, 1),
            "uniform" => (Mode::Ultra, RestirMode::Off, NeeMode::Uniform, 6, 1),
            "power" => (Mode::Ultra, RestirMode::Off, NeeMode::Power, 6, 1),
            "ultra-performance" | "ultra_performance" | "ultraperf" => (Mode::Ultra, RestirMode::Off, NeeMode::NeeAt, 1, 0),
            "performance" | "perf" => (Mode::Ultra, RestirMode::Off, NeeMode::NeeAt, 2, 0),
            "balanced" | "high" => (Mode::Ultra, RestirMode::Off, NeeMode::NeeAt, 3, 0),
            "quality" => (Mode::Ultra, RestirMode::Off, NeeMode::NeeAt, 4, 0),
            "ultra-quality" | "ultra_quality" => (Mode::Ultra, RestirMode::Off, NeeMode::NeeAt, 5, 0),
            "restir-di" | "di" => (Mode::Ultra, RestirMode::Di, NeeMode::NeeAt, 6, 1),
            "restir-gi" | "gi" => (Mode::Ultra, RestirMode::Gi, NeeMode::NeeAt, 6, 1),
            "restir-both" | "restir-digi" | "both" | "digi" | "di+gi" => (Mode::Ultra, RestirMode::Both, NeeMode::NeeAt, 6, 1),
            "restir-pt" | "restir_pt" | "pt" | "enhanced" => (Mode::Ultra, RestirMode::Pt, NeeMode::NeeAt, 6, 1),
            "reference" | "ref" => (Mode::Reference, RestirMode::Off, NeeMode::NeeAt, 6, 1),
            _ => return false,
        };

    let m = encode_mode(new_mode);
    let r = encode_restir(new_restir);
    let n = encode_nee(new_nee);
    let prev = (
        LIVE_MODE.swap(m, Ordering::Relaxed),
        LIVE_RESTIR.swap(r, Ordering::Relaxed),
        LIVE_NEE.swap(n, Ordering::Relaxed),
        LIVE_PRESET.swap(new_preset, Ordering::Relaxed),
        LIVE_SUBSAMPLE.swap(new_sub, Ordering::Relaxed),
    );
    if new_mode != Mode::Off {
        LIVE_ARMED.store(true, Ordering::Relaxed);
    } else {
        frame_inputs::clear_rtxpt_avg_lum();
    }
    if (prev.0 == 0) != (m == 0) {
        // Switching Stock <-> RTXPT v2: rebuild TLAS bottom table so Stock uses native BLASes
        // and RTXPT v2 uses DXR 1.2 OMM BLASes.
        crate::rt::bump_bottoms_for_mode_switch();
    }
    if log_switch && prev != (m, r, n, new_preset, new_sub) {
        let generation = CONFIG_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        DLSS_RESET_PENDING.store(true, Ordering::Release);
        tracing::info!(
            profile = active_profile_name(),
            mode = ?new_mode,
            restir = ?new_restir,
            nee = ?new_nee,
            generation,
            "RTXPT v2 live profile switched"
        );
    }
    true
}

/// Returns the active primary surface source (`DARNER_RTXPT_V2_PRIMARY`, defaults to `GBuffer`).
pub fn primary_source() -> PrimarySource {
    static SRC: OnceLock<PrimarySource> = OnceLock::new();
    *SRC.get_or_init(|| {
        let raw = std::env::var("DARNER_RTXPT_V2_PRIMARY").unwrap_or_default();
        match raw.trim().to_ascii_lowercase().as_str() {
            "bvh" | "rt" | "ray" => PrimarySource::Bvh,
            _ => PrimarySource::GBuffer,
        }
    })
}

/// Optional 1-shot offline raw frame dump directory (`DARNER_RTXPT_V2_DUMP=<dir>`).
pub fn dump_dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        std::env::var("DARNER_RTXPT_V2_DUMP")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    })
    .as_ref()
}

/// Optional 1-shot target frame index for `DARNER_RTXPT_V2_DUMP` (`DARNER_RTXPT_V2_DUMP_FRAME`, default 300).
pub fn dump_frame() -> u64 {
    static FRAME: OnceLock<u64> = OnceLock::new();
    *FRAME.get_or_init(|| {
        std::env::var("DARNER_RTXPT_V2_DUMP_FRAME")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&f| f > 0)
            .unwrap_or(300)
    })
}

/// Single-frame multi-SPP burst count for `Mode::Reference` (`DARNER_RTXPT_V2_REF_BURST_SPP=1..64`).
/// Default `1` accumulates progressively across frames in interactive mode; setting e.g. `64`
/// traces all 64 unbiased samples on a single frozen world frame (zero ocean/cloud/ped motion blur).
pub fn ref_burst_spp() -> u32 {
    static BURST: OnceLock<u32> = OnceLock::new();
    *BURST.get_or_init(|| {
        std::env::var("DARNER_RTXPT_V2_REF_BURST_SPP")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|n| n.clamp(1, 64))
            .unwrap_or(1)
    })
}

/// Controls skipping redundant GTA VI (RAGE) ray-tracing / RTGI / shadow-denoiser / classified-gather
/// compute dispatches while RTXPT v2 is actively replacing scene lighting (`DARNER_RTXPT_V2_SKIP_RAGE_RT`):
/// - `0`: keep all RAGE lighting/RT passes running (diagnostic / A/B parity check)
/// - `1` (default): skip redundant RAGE opaque RT walkers, RTGI final gathers, shadow-mask denoiser,
///   and classified/ray-marched local-light gathers (while keeping sky, clouds, water, alpha, fog,
///   exposure, G-buffer, and BVH builds 100% intact).
pub fn skip_rage_rt_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        match std::env::var("DARNER_RTXPT_V2_SKIP_RAGE_RT")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "0" | "false" | "off" | "no" => 0,
            "2" | "no-classified" | "rt-only" => 2,
            _ => 1,
        }
    })
}

/// Returns `true` when `hash` is a redundant RAGE RT/GI/shadow/gather compute shader whose output
/// is superseded by RTXPT v2 (always returns `false` when RTXPT v2 is off / in Stock mode).
pub fn should_skip_rage_compute(hash: &str) -> bool {
    if !is_enabled() {
        return false;
    }
    let level = skip_rage_rt_mode();
    if level == 0 {
        return false;
    }
    // Group A: RAGE opaque shadow tracers, RTGI screen-probe / irradiance-cache / final-gather passes,
    // and RAGE's reflection ray pipeline (now cleanly superseded by `V2SkyHandoff.hlsl` path-traced
    // GGX ocean reflections; `t_RageWater` / `t_RageWaterDepth` prepasses `049459e0c78e0d50` &
    // `11276d0c8bbe180a` remain active to supply wave normals, roughness, and water depth).
    let is_rage_shadow_or_gi = matches!(
        hash,
        // RAGE RT shadow tracers + shadow mask denoiser (all 20 RTShadowTrace32*, 6 TraceShadowRays_*, + shared/distant)
        "0873f80dd84a3c5c"
            | "17829ac71aab4e8d"
            | "32ed072b9f845048"
            | "559d9f0184e15fe3"
            | "a1b20bc47e3c9597"
            | "afeea48bbb9913ad"
            | "e8c962358d862e3f"
            | "0ea6fac38d096770"
            | "ffd9788ba9fec033"
            | "1250dc0656b3c091"
            | "fb515ca95d694c18"
            | "43ce3255529b200a"
            | "e9c39e7efe3c508d"
            | "c2d3fdeffa839418"
            | "9ad3577822ed8af2"
            | "d50c03da6d935d87"
            | "693d1d787d4a22eb"
            | "7ec122fc9eedf367"
            | "534b3645dd344ab2"
            | "813783478ebb80e6"
            | "a41f0b553a07e79d"
            | "22f3f0f74693bff9"
            | "221925bf9ed4e06e"
            | "881646f629ed5b13"
            | "b1e1f8b58b12a8bb"
            | "a96bb7e19625fc8d"
            | "9701445db7a7e2f9"
            | "f656e96a62bb116b"
            | "07c93bfb77fecebb"
            | "002e93a6cc2aa355"
            | "0e64f14fae060d04"
            | "96ccb14ef981fd85"
            | "dbdbf36298727135"
            | "4e816e1ef600ddcf"
            | "51ada146938b49a2"
            | "b0f711280e298008"
            // Keep RAGE local paraboloid shadow culling & D16 shadow map draws active so GTA VI's
            // forward glass smudge pass (`DLSS.TransparencyLayer` / bottles, flacons, jugs, windows)
            // always evaluates shadowed indoor local lights instead of leaking unshadowed room lamps.
            // RAGE RTGI screen-probe / irradiance-cache / deferred gather / final gather
            | "3592426e3e9142d8"
            | "b58eb3ca6ee46427"
            | "f22a76fcb967ee59"
            | "f607780aa8e502d0"
            | "2dc364df5d3278b8"
            | "940c2635dc1312f4"
            // Keep GTA VI's volumetric sky/cloud/fog scattering ray-march reconstruction (`982f3cccd5c04294`,
            // `d9978c76c746d809`) and classified ray-tile sort (`a1bf269d5b19f025`) active so the sky dome,
            // volumetric clouds, and aerial perspective initialize and update live from frame 0!
            | "306e8053bb5c7b83"
            | "d5f6125b52723fc9"
            | "ca91c1392fd098a4"
            | "0f9382de73901605"
            | "3adb6fc86da11a5b"
            | "9ac4b1d124bf5473"
            | "f76abe011ea678b3"
            | "47c46db387f30d7e"
            | "645f920002a6a43f"
            | "be1e7049f0bd75d0"
            | "c44697c4f620d86e"
            | "a74a0746279f960d"
            | "5f13c9550dc4ab39"
            | "14264103296aa43a"
            | "b48d48f8304e5bd3"
            // RAGE reflection-ray pipeline (opaque + water + alpha/glass prepasses, tracers, resolves, sky-miss —
            // `draw.rs::on_skip_rage_compute` preserves `StudioPed`, sky cube, camera, glass layer, and water captures)
            | "6d7fe7745ab9c6d8"
            | "dd411d22d78b3625"
            | "03e3e26783a5799b"
            | "63381c3250b287fa"
            | "7168dd781ca7efb9"
            | "fd8393c7f4e0e3da"
            | "71883e40620a567a"
            | "4031c6c05fa7ec48"
            | "36f04a4ed0ad1d9b"
            | "049459e0c78e0d50"
            | "11276d0c8bbe180a"
            | "441c0b3940ddfa2d"
            | "230256e20bfd61ab"
            | "8e5d070d8d4793ea"
            | "08e50a381bf0a55d"
            | "0fa0a1fcb90a8d21"
            | "381ef16494cc782d"
            | "41d9434155880e8a"
            | "aeb93e0888250bd3"
            | "3d121c93c7f9a057"
            | "be59cd593738e557"
            | "ff6fdf23ce0b9048"
            | "dce085c07b9414b6"
            | "6fad2980c2774c90"
            | "9d1d228b02e56a96"
            | "2809db6c31de483d"
            | "8dd8d739047fe557"
            | "06bb6e728c7c99bf"
            | "d2b169b82f67ec5b"
            | "1069ceb574bc92ca"
            | "34992f2b65a789a5"
    );
    if is_rage_shadow_or_gi {
        return true;
    }
    if level == 2 {
        return false;
    }
    // NOTE: GTA VI's 64 classified scattering / ray-marched volumetric gather permutations
    // (`indirect.rs::BOUNDED`, classes 0..31, paired with `a1bf269d5b19f025` + `982f3cccd5c04294` /
    // `d9978c76c746d809`) render the live sky dome, volumetric clouds, and atmospheric fog — NEVER
    // retire them so direct-launch sky & camera-motion cloud reprojection stay 100% live.
    matches!(
        hash,
        // RAGE screen-probe resolve (`_ReflectiveCaustics`) & irradiance-cache SH shading
        // (now safely retired because `V2SyncNativeHdrCS` feeds RTXPT v2 HDR back into GTA VI's
        // native `primary_color` for exact `00fae01469d3945d` auto-exposure!)
        "34fb51b8a0312e82"
            | "a53a7977fe762268"
            | "0a5d4f9047b3dce4"
            | "be14e72d86362031"
            // 10 local-light tiled deferred shadow-mask rasterizers (only write screen-space deferred mask;
            // forward glass smudges sample D16 paraboloid shadow maps directly, which remain active!)
            | "804b342cb4b9d1e9"
            | "65de113e23fa4fdd"
            | "466ec41d3f9d24c0"
            | "56f3bf2d9388e5a7"
            | "31d703207b51549a"
            | "240cb516c1af0bc3"
            | "1d44a723bdebbf27"
            | "b4b0427232707598"
            | "abd7a22106898c66"
            | "fa0bd10a35bfef3c"
            // Sun CSM tiled shadow-mask rasterizer, tile classifiers, and shadow-tile atlas filters
            // (only read by RAGE deferred lighting; not by fog/glass/water).
            | "191ecaed66eea3b1"
            | "eae3498e6553afa8"
            | "b8f3f7979d6bbc50"
            | "b1eb5db361c10621"
            | "c07823591d4c66c0"
            // 9 RAGE RT material resolve passes + voxel reflection V-buffer resolve
            | "0ae69044bfd15035"
            | "be85f65a58656cec"
            | "4e69dc8770bf27fc"
            | "a73284b60aa303ed"
            | "f018c205b5199d39"
            | "203f78efece5bbdf"
            | "52ab310c43b9f99c"
            | "a1266cc7391ae0d6"
            | "3d10c5ac254b9a3d"
            | "a893b565f10994b2"
            // Water transmission volume lighting, tiling, submerged, temporal, and underwater
            // transmission composite (superseded by path-traced seabed + analytical water
            // scattering in `V2SkyHandoff.hlsl`; `6871d6e4b3ac9a10`/`a10179ab7eda0dc3` keep
            // `DECOMM_COMPUTE_CAPTURE` so frame-0 sun capture still runs in `on_skip_rage_compute`,
            // and `cad2edef5ecea3ba`'s output UAV is zero-cleared to prevent stale VRAM bleed).
            | "5dc3b25986622949"
            | "6f225b641c5b0708"
            | "c7fd991b910dc7fe"
            | "cad2edef5ecea3ba"
            | "6871d6e4b3ac9a10"
            | "a10179ab7eda0dc3"
            | "926c46bab3b86bd6"
            | "bf111839da8168bc"
            | "1aa247ed3653b616"
            | "9e27bded35fe7c33"
            | "5c79138e77a33090"
            | "0dec87e3f4dc77a5"
            // Screen-space subsurface scatter prefilter, tile-classification, dilate, and resolve
            // compute passes (superseded by RTXPT v2 `V2SkinSssCS` + `DLSSD` SSS guide).
            | "6f3102255ddcda63"
            | "3ae51cc2b30eae9f"
            | "dff23b06e1a65b77"
            | "3cccb80149e39e5c"
            | "139e01b0f71621d9"
            | "f58ee91807dce901"
            | "41f021c4e168e70b"
            | "7e96471a390eb947"
            | "e3730d3d043e0d90"
            | "71467c35bb721a24"
            | "eb0509de8210a2ee"
            | "0606143b82b98517"
            | "49460c1d1b5fafa0"
            | "f8e2389f6320108d"
            // Orphaned 3D alpha irradiance volume downstream shade and temporal/spatial filters
            // whose gather producers (`36f04a4ed0ad1d9b`, `3d121c93c7f9a057`) are already skipped.
            | "b80cd30e37e3fa05"
            | "5964b734c70b91eb"
            | "0b922bb75dab88ed"
            // Orphaned combined-reflection temporal resolve and gloss mip chain whose producers
            // are already skipped (prevents stale VRAM temporal flicker on water).
            | "8c8c2931614f0d21"
            | "112d8fa8007c97d4"
            | "d8d977cfe2e84172"
    )
}

/// Bitmask flags cached once per shader at intern time (`ambient::Parts::rtxpt_v2_decomm`)
/// so per-draw / per-dispatch checks under RTXPT v2 cost a single integer bit-test.
pub(crate) const DECOMM_COMPUTE_REDUNDANT: u32 = 1 << 0;
pub(crate) const DECOMM_GRAPHICS_MIRROR: u32 = 1 << 1;
pub(crate) const DECOMM_GRAPHICS_DEAD_PASS: u32 = 1 << 2;
pub(crate) const DECOMM_COMPUTE_CAPTURE: u32 = 1 << 3;
pub(crate) const DECOMM_COMPUTE_STAGE2_MAT: u32 = 1 << 4;

/// Rolling-hash prefixes (`crate::program_text::Text`) identifying redundant console compute
/// passes (screen-probe GI, bent-cone SSAO, irradiance cache, RT shadow-mask helpers, RT/SSR/voxel
/// reflection resolves, and planar mirror compute) cleanly superseded by RTXPT v2 while
/// `V2SyncNativeHdrCS` feeds RTXPT v2 HDR directly into GTA VI's native auto-exposure.
const V2_SKIP_COMPUTE_TEXTS: &[crate::program_text::Text] = &[
    // Screen-probe GI, bent-cone SSAO, irradiance cache, surface radiance cache
    crate::program_text::Text::new(16, 0x8797_F57D_5D43_6D9D),
    crate::program_text::Text::new(23, 0x4FAC_BE1A_8B92_D1D8),
    crate::program_text::Text::new(23, 0xEB49_4A4F_237A_CC1D),
    crate::program_text::Text::new(19, 0x96DF_A0A8_4E82_ECAC),
    crate::program_text::Text::new(32, 0xBD98_ADF4_1A71_BBF5),
    crate::program_text::Text::new(24, 0x20F4_CA1C_6ACA_AD78),
    crate::program_text::Text::new(30, 0x635F_11AB_B58E_C539),
    crate::program_text::Text::new(37, 0x81B7_C2D9_CB0D_AF12),
    crate::program_text::Text::new(15, 0xD1B1_E8D8_2978_E8F5),
    crate::program_text::Text::new(27, 0xBA1F_7BE3_9D9E_F11E),
    // RT shadow-mask generation / pruning / denoising helpers (excluding volumetric fog/clouds)
    crate::program_text::Text::new(23, 0x8836_FC24_B7BE_AF24),
    crate::program_text::Text::new(20, 0x3AE1_60CA_8808_2556),
    crate::program_text::Text::new(18, 0x475B_50D0_BDA7_2663),
    crate::program_text::Text::new(28, 0x154D_CEE7_D8D6_EAD2),
    crate::program_text::Text::new(33, 0x7BA1_338F_9045_631C),
    crate::program_text::Text::new(19, 0x8D4F_1C6A_48D9_60FD),
    crate::program_text::Text::new(24, 0xEBA3_C04E_9822_8C09),
    crate::program_text::Text::new(23, 0xD61A_F7E9_8910_ADEA),
    // RT material resolves, SSR G-buffer/tile passes, combined/voxel reflection, bilateral blur
    // (reflection sky-miss is gated on `ambient == Some(Role::Miss)` in `classify_rage_shader`
    // so GTA VI's volumetric/sky miss shader is never retired on direct launch!)
    crate::program_text::Text::new(20, 0x901D_76A3_176C_F96D),
    crate::program_text::Text::new(29, 0x78CB_72AB_1279_C509),
    crate::program_text::Text::new(30, 0x13BE_D878_2C46_A709),
    crate::program_text::Text::new(22, 0x9BB8_E502_393C_B5D4),
    crate::program_text::Text::new(23, 0x605B_30AE_7EB9_293C),
    crate::program_text::Text::new(25, 0xE1B4_CFD0_A837_7BD0),
    crate::program_text::Text::new(32, 0x5EFE_B32D_691A_3520),
    crate::program_text::Text::new(27, 0x9118_B401_A9DC_FECE),
    // Planar mirror deferred lighting & mirror hair resolve compute passes
    crate::program_text::Text::new(16, 0x5012_0452_3266_320F),
    crate::program_text::Text::new(22, 0xC011_89F8_9A81_DD75),
];

/// Rolling-hash prefixes identifying redundant planar mirror view graphics/mesh draws
/// superseded by RTXPT v2 PSR + hardware DXR reflections.
const V2_SKIP_MIRROR_GRAPHICS_TEXTS: &[crate::program_text::Text] = &[
    crate::program_text::Text::new(16, 0x2165_EFFF_7352_2E12),
    crate::program_text::Text::new(23, 0xDFC0_8B0D_1C52_A635),
    crate::program_text::Text::new(24, 0x6BDC_5503_FEE5_54B0),
    crate::program_text::Text::new(25, 0xECDC_DF11_CEE4_CFEE),
    crate::program_text::Text::new(19, 0xE120_65DB_9604_A6C0),
    crate::program_text::Text::new(22, 0x3987_3756_E92B_C273),
    crate::program_text::Text::new(13, 0x9E66_E5A7_30A9_0CE2),
    crate::program_text::Text::new(31, 0xFD9A_A956_6170_66EC),
    crate::program_text::Text::new(35, 0x4B38_64B4_0DF8_179B),
];

/// Classifies a console shader container once at intern time into `DECOMM_*` bits.
/// Explicitly whitelists volumetric clouds/fog, water transmission volumetrics, tiled water
/// lighting, local exposure, tonemapping, and the RTXPT v2 sun/light capture anchor so they
/// can never be retired accidentally.
pub(crate) fn classify_rage_shader(
    stage: &str,
    hash: &str,
    container: &[u8],
    ambient: Option<crate::ambient::Role>,
) -> u32 {
    let capture_bit = if stage == "compute"
        && (matches!(ambient, Some(crate::ambient::Role::Miss))
            || matches!(
                hash,
                "7168dd781ca7efb9"
                    | "fd8393c7f4e0e3da"
                    | "002e93a6cc2aa355"
                    | "07c93bfb77fecebb"
                    | "0e64f14fae060d04"
                    | "dbdbf36298727135"
                    | "559d9f0184e15fe3"
                    | "96ccb14ef981fd85"
                    | "4e816e1ef600ddcf"
                    | "78f54f95839e3adf"
                    | "93cbd0fbe56c13e3"
                    | "84cab312955c0693"
                    | "f6862e90ad2e032d"
                    | "b48d48f8304e5bd3"
                    | "06bb6e728c7c99bf"
                    | "230256e20bfd61ab"
                    | "6d7fe7745ab9c6d8"
                    | "b0f711280e298008"
                    | "2561af9577c47289"
                    | "17829ac71aab4e8d"
                    | "a1b20bc47e3c9597"
                    | "afeea48bbb9913ad"
                    | "e8c962358d862e3f"
                    | "881646f629ed5b13"
                    | "b1e1f8b58b12a8bb"
                    | "08e50a381bf0a55d"
                    | "8e5d070d8d4793ea"
                    | "41d9434155880e8a"
                    | "3592426e3e9142d8"
                    | "b58eb3ca6ee46427"
                    | "aeb93e0888250bd3"
                    | "a74a0746279f960d"
                    | "1250dc0656b3c091"
                    | "221925bf9ed4e06e"
                    | "7ec122fc9eedf367"
                    | "d50c03da6d935d87"
                    | "f656e96a62bb116b"
                    | "693d1d787d4a22eb"
                    | "22f3f0f74693bff9"
                    | "9701445db7a7e2f9"
                    | "9ad3577822ed8af2"
                    | "a41f0b553a07e79d"
                    | "ffd9788ba9fec033"
                    | "fb515ca95d694c18"
                    | "43ce3255529b200a"
                    | "e9c39e7efe3c508d"
                    | "c2d3fdeffa839418"
                    | "534b3645dd344ab2"
                    | "813783478ebb80e6"
                    | "a96bb7e19625fc8d"
                    | "6871d6e4b3ac9a10"
                    | "a10179ab7eda0dc3"
            ))
    {
        DECOMM_COMPUTE_CAPTURE
    } else {
        0
    };
    if matches!(
        hash,
        "7c1419b5888b6d38"
            | "5b2ce592c3a5dd09"
            | "fd46520032208bed"
            | "6318f669e4f17d65"
            | "2561af9577c47289"
    ) {
        return capture_bit;
    }
    if stage == "compute" {
        let is_stage2_mat = hash == "230256e20bfd61ab"
            || matches!(
                hash,
                "0ae69044bfd15035"
                    | "be85f65a58656cec"
                    | "4e69dc8770bf27fc"
                    | "a73284b60aa303ed"
                    | "f018c205b5199d39"
                    | "203f78efece5bbdf"
                    | "52ab310c43b9f99c"
                    | "a1266cc7391ae0d6"
                    | "3d10c5ac254b9a3d"
            )
            || V2_SKIP_COMPUTE_TEXTS[18].is_in(container);
        let stage2_bits = if is_stage2_mat {
            DECOMM_COMPUTE_STAGE2_MAT | DECOMM_COMPUTE_CAPTURE
        } else {
            0
        };
        if matches!(ambient, Some(crate::ambient::Role::Miss))
            || V2_SKIP_COMPUTE_TEXTS.iter().any(|t| t.is_in(container))
        {
            return DECOMM_COMPUTE_REDUNDANT | capture_bit | stage2_bits;
        }
        return capture_bit | stage2_bits;
    } else if matches!(
        hash,
        // RAGE skin SSS resolve, tiled deferred opaque lighting passes (distant beyond-BVH pixels
        // are shaded directly from live sun + cloud shadow + sky IBL in `V2SkyHandoff.hlsl`),
        // and opaque reflection composite (superseded by RTXPT v2).
        "e070816c3b889df0"
            | "3fda18401a281695"
            | "66d484832187660b"
            | "e3bcc5316b65b7b0"
            | "48e74d16cbfa45e3"
            | "1702071f810bed34"
            | "1cd9bc634417a981"
            | "a9a0b814cd938ec0"
    ) {
        return DECOMM_GRAPHICS_DEAD_PASS;
    } else if V2_SKIP_MIRROR_GRAPHICS_TEXTS.iter().any(|t| t.is_in(container)) {
        return DECOMM_GRAPHICS_MIRROR;
    }
    capture_bit
}

/// Fast O(1) check used at compute dispatch sites combining explicit hashes and cached container bits.
#[inline]
pub(crate) fn should_skip_rage_compute_shader(hash: &str, decomm_bits: u32) -> bool {
    if !is_enabled() || skip_rage_rt_mode() == 0 {
        return false;
    }
    if (decomm_bits & DECOMM_COMPUTE_REDUNDANT) != 0 && skip_rage_rt_mode() != 2 {
        return true;
    }
    should_skip_rage_compute(hash)
}

/// Fast O(1) check used at graphics/mesh draw sites to retire redundant planar mirror,
/// skin SSS resolve, and opaque reflection composite draws.
#[inline]
pub(crate) fn should_skip_rage_graphics_draw(decomm_bits: u32) -> bool {
    if !is_enabled() {
        return false;
    }
    let level = skip_rage_rt_mode();
    if level == 0 {
        return false;
    }
    (decomm_bits & DECOMM_GRAPHICS_DEAD_PASS) != 0
        || (level != 2 && (decomm_bits & DECOMM_GRAPHICS_MIRROR) != 0)
}

/// Local paraboloid D16 shadow maps remain active by default (`DARNER_RTXPT_V2_SKIP_RAGE_RT=4`
/// opts in) because GTA VI's forward translucent/glass smudge pass (`DLSS.TransparencyLayer`)
/// samples them to shadow indoor bottles, flacons, jugs, and windows against nearby room lamps.
pub(crate) fn should_skip_rage_local_shadow_draws() -> bool {
    is_enabled() && skip_rage_rt_mode() >= 4
}

/// Optional single-pixel GPU forensic probe (`DARNER_RTXPT_V2_PROBE=x,y`).
pub fn probe_pixel() -> Option<[u32; 2]> {
    static PX: OnceLock<Option<[u32; 2]>> = OnceLock::new();
    *PX.get_or_init(|| {
        let raw = std::env::var("DARNER_RTXPT_V2_PROBE").ok()?;
        let mut parts = raw.split(',').map(|s| s.trim().parse::<u32>().ok());
        let x = parts.next()??;
        let y = parts.next()??;
        Some([x, y])
    })
}

/// Enables proactive material coverage & unknown-state audit telemetry (`DARNER_RTXPT_V2_MAT_AUDIT=1|heatmap`).
pub fn mat_audit_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let v = std::env::var("DARNER_RTXPT_V2_MAT_AUDIT").unwrap_or_default();
        let s = v.trim().to_ascii_lowercase();
        matches!(s.as_str(), "1" | "true" | "on" | "yes" | "heatmap" | "overlay")
    })
}

/// Enables the live false-color Material Coverage heatmap overlay (`DARNER_RTXPT_V2_MAT_AUDIT=heatmap`).
pub fn mat_audit_heatmap() -> bool {
    static HM: OnceLock<bool> = OnceLock::new();
    *HM.get_or_init(|| {
        let v = std::env::var("DARNER_RTXPT_V2_MAT_AUDIT").unwrap_or_default();
        let s = v.trim().to_ascii_lowercase();
        matches!(s.as_str(), "heatmap" | "overlay")
    })
}

/// Output JSON path for `material_audit.json` (`DARNER_RTXPT_V2_MAT_AUDIT_OUT`, or `<suite_dir>/material_audit.json`).
pub fn mat_audit_out_path() -> Option<PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        if let Ok(p) = std::env::var("DARNER_RTXPT_V2_MAT_AUDIT_OUT")
            && !p.trim().is_empty()
        {
            return Some(PathBuf::from(p.trim()));
        }
        if let Ok(dir) = std::env::var("DARNER_RTXPT_V2_SUITE_DIR")
            && !dir.trim().is_empty()
        {
            return Some(PathBuf::from(dir.trim()).join("material_audit.json"));
        }
        None
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v2_runtime_modes_and_defaults_off() {
        assert_eq!(parse_mode(""), Mode::Off);
        assert_eq!(parse_mode("0"), Mode::Off);
        assert_eq!(parse_mode("off"), Mode::Off);
        assert_eq!(parse_mode("1"), Mode::Ultra);
        assert_eq!(parse_mode("ultra"), Mode::Ultra);
        assert_eq!(parse_mode("HIGH"), Mode::High);
        assert_eq!(parse_mode("reference"), Mode::Reference);
        assert_eq!(parse_mode("ref"), Mode::Reference);
    }

    #[test]
    fn preset_configs_scale_monotonically_from_low_to_full() {
        let up = Preset::UltraPerformance.config();
        assert_eq!(up.sub_sampling, SubSamplingMode::Half);
        assert_eq!((up.bounce_count, up.diffuse_bounce_count, up.active_denoising_layers), (3, 1, 3));
        assert!(up.allow_psr && !up.omm_force_2state);

        let bal = Preset::Balanced.config();
        assert_eq!(bal.sub_sampling, SubSamplingMode::ThreeQuarters);
        assert_eq!((bal.nee_candidate_samples, bal.nee_full_samples, bal.bounce_count), (5, 1, 3));
        assert!(bal.allow_psr && !bal.omm_force_2state);

        let full = Preset::Full.config();
        assert!(up.bounce_count <= bal.bounce_count && bal.bounce_count <= full.bounce_count);

        let uq = Preset::UltraQuality.config();
        assert_eq!(uq.sub_sampling, SubSamplingMode::ThreeQuarters);
        assert_eq!((uq.nee_candidate_samples, uq.nee_full_samples, uq.bounce_count), (3, 2, 48));
    }

    #[test]
    fn sobol_block_dispatch_dims_match_subsampling_header() {
        assert_eq!(SubSamplingMode::Off.sobol_dispatch_dims([1920, 1088]), [1920, 1088]);
        assert_eq!(SubSamplingMode::ThreeQuarters.sobol_dispatch_dims([1920, 1088]), [240 * 48, 136]);
        assert_eq!(SubSamplingMode::Half.sobol_dispatch_dims([1920, 1088]), [240 * 32, 136]);
        assert_eq!(SubSamplingMode::Quarter.sobol_dispatch_dims([1920, 1088]), [240 * 16, 136]);
    }
}
