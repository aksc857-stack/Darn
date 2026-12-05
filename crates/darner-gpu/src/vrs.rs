//! Variable-rate shading passed through to the host (`DARNER_VRS=1`; off by
//! default: the title's shading-rate calls are taken and not applied, as
//! before). The title (game_scarlett_master.exe 1.0.2.1) has a complete
//! VRS path of its own: a per-draw rate packed into its context (+0x248c0f0),
//! sent with `RSSetShadingRate` (list slot 0x3f0) by its state flush
//! (+0x32638) when it changes, a shading-rate image set with
//! `RSSetShadingRateImage` (slot 0x3f8, +0x248c140) and built by a compute
//! pass, a console extension on slot 0x400, and per-pass control over ten
//! render passes (+0x369e10). Its VRS init (+0x5787800) reads the device's
//! tile size from OPTIONS6 and accepts 8 or 16. With this on, the rate and
//! the image go to the host list ([`crate::draw::shading_rate`],
//! [`crate::draw::rate_image`]), the tile size reported to the title is the
//! host's ([`tile_size`]: 16 on the RTX 3060, 8 on the console), and slot
//! 0x400 stays a no-op. The title turns its VRS on from its settings
//! (`vrsEnabled` in settings.xml); exe study 2026-12-04.

use std::sync::OnceLock;

/// `DARNER_VRS=1`, read once.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DARNER_VRS").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "VRS: the title's shading rates and rate image go to the host (DARNER_VRS=1)"
            );
        }
        on
    })
}

/// The shading-rate image tile size reported to the title in OPTIONS6: the
/// console's 8 while [`on`] is off; with it on, `DARNER_VRS_TILE` (8 or 16),
/// else the host device's own, else 16 (the NVIDIA size) when the host is
/// not made yet.
pub(crate) fn tile_size() -> u32 {
    if !on() {
        return 8;
    }
    static TILE: OnceLock<u32> = OnceLock::new();
    *TILE.get_or_init(|| {
        let asked = std::env::var("DARNER_VRS_TILE").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|t| matches!(t, 8 | 16));
        let host = asked.or_else(host_tile_size).unwrap_or(16);
        tracing::info!(tile = host, asked = ?asked, "VRS: shading-rate image tile size reported to the title");
        host
    })
}

/// The host device's shading-rate image tile size, if the host is made and
/// has variable-rate shading tier 2.
fn host_tile_size() -> Option<u32> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_D3D12_OPTIONS6, D3D12_FEATURE_DATA_D3D12_OPTIONS6,
    };
    let host = crate::host::host()?;
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
    // SAFETY: a live device; the structure is the feature's own and its size is passed.
    unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS6,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS6>() as u32,
        )
    }
    .ok()?;
    if options.VariableShadingRateTier.0 < 2 {
        tracing::warn!(
            tier = options.VariableShadingRateTier.0,
            "VRS: the host has no variable-rate shading tier 2; the title's rates will be refused by it"
        );
    }
    Some(options.ShadingRateImageTileSize).filter(|t| matches!(t, 8 | 16))
}
