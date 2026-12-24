//! Proactive Material Coverage & Unknown-State Audit Telemetry (`DARNER_RTXPT_V2_MAT_AUDIT`).
//!
//! Collects three synchronized datasets on any scene with ZERO overhead when disabled:
//!   1. Primary G-Buffer `matId` (`0..31`) coverage, `Extra3`/`Extra4`/`GBuf2.a` activity bitmasks,
//!      and unhandled `kRageMatFlags` detection (from `u_ProbeBuffer[256..2303]`).
//!   2. Secondary BVH hit `(word0, routeFlags)` open-addressed hash table recording hit counts,
//!      grey-fallback rates, texture rejection causes, and raw undecoded `t_RageRouting[+48..+112]`
//!      + `t_RageAttributes[+24/+48/+60]` dwords (from `u_ProbeBuffer[2304..26879]`).
//!   3. CPU forward-transparent graphics draw tracker (from `draw.rs::prepare_for`), cataloging
//!      every draw that writes to the main HDR scene buffer or renders alpha-blended against depth.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use super::rage_decode::{
    RAGE_MAT_BLUR_TRANS, RAGE_MAT_CLEARCOAT, RAGE_MAT_CLOTH, RAGE_MAT_EYE_CORNEA, RAGE_MAT_HAIR,
    RAGE_MAT_HAZE, RAGE_MAT_PACKED_A4, RAGE_MAT_SKIN, RAGE_MAT_TRANSLUCENT, decode_rage_mat_flags,
};

/// Total `u_ProbeBuffer` size (32 KiB): bytes `0..255` = 1-pixel probe, `256..32767` = audit tables.
pub(crate) const AUDIT_BUFFER_BYTES: u64 = 32 * 1024;
pub(crate) const AUDIT_PRIMARY_BASE: usize = 256;
pub(crate) const AUDIT_PRIMARY_STRIDE: usize = 64; // 16 dwords x 32 matIds = 2048B
pub(crate) const AUDIT_PRIMARY_COUNT: usize = 32;

pub(crate) const AUDIT_SECONDARY_BASE: usize = 2304;
pub(crate) const AUDIT_SECONDARY_STRIDE: usize = 96; // 24 dwords x 256 slots = 24576B
pub(crate) const AUDIT_SECONDARY_SLOTS: usize = 256;

pub(crate) const AUDIT_GLOBALS_BASE: usize = 26880; // 16 dwords = 64B

/// `kRageMatFlags` bits that `RageMaterial.hlsli` + `StandardBSDF.hlsli` model with exact retail BRDFs.
pub const FULLY_HANDLED_MAT_FLAGS: u32 = RAGE_MAT_CLEARCOAT
    | RAGE_MAT_TRANSLUCENT
    | RAGE_MAT_PACKED_A4
    | RAGE_MAT_HAZE
    | RAGE_MAT_BLUR_TRANS
    | RAGE_MAT_CLOTH
    | (1 << 6) // emissive
    | (1 << 12) // dual layer
    | (1 << 15) // wet coat
    | (1 << 16) // wet puddle
    | (1 << 1) // aniso base
    | (1 << 2) // sheen / foliage
    | (1 << 9); // special surface / decal
/// `kRageMatFlags` bits currently approximated into single-lobe `StandardBSDF` (multi-layer / specialized lobes).
pub const APPROX_LAYER_MAT_FLAGS: u32 =
    RAGE_MAT_HAIR | RAGE_MAT_EYE_CORNEA | RAGE_MAT_SKIN | (1 << 5);
/// Union of all accounted bits; any other bit set in `kRageMatFlags[matId]` is flagged as `Unhandled`!
pub const ACCOUNTED_MAT_FLAGS: u32 = FULLY_HANDLED_MAT_FLAGS | APPROX_LAYER_MAT_FLAGS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatStatus {
    Handled,
    Approx,
    Unhandled,
}

impl MatStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Handled => "handled",
            Self::Approx => "approx",
            Self::Unhandled => "unhandled",
        }
    }
}

/// Classifies a GTA VI G-buffer `matId` (`0..31`) by current `RageMaterial.hlsli` coverage.
/// Mirrors `RageMatCoverageStatus` in `RageMaterial.hlsli` 1:1.
pub fn classify_primary_mat(mat_id: u32) -> (MatStatus, u32, u32) {
    let flags = decode_rage_mat_flags(mat_id);
    let unhandled_bits = flags & !ACCOUNTED_MAT_FLAGS;
    let status = if unhandled_bits != 0 {
        MatStatus::Unhandled
    } else if (flags & APPROX_LAYER_MAT_FLAGS) != 0 {
        MatStatus::Approx
    } else {
        MatStatus::Handled
    };
    (status, flags, unhandled_bits)
}

#[derive(Clone, Debug, Default)]
pub struct PrimaryMatEntry {
    pub mat_id: u32,
    pub status: &'static str,
    pub mat_flags: u32,
    pub unhandled_bits: u32,
    pub pixel_count: u64,
    pub aux_mask: u32,
    pub sample_px: [u32; 2],
    pub sample_gbuf: [u32; 5],
    pub sample_route_idx: u32,
    pub sample_word0: u32,
    pub sample_route_flags: u32,
    pub sample_inst_mask: u32,
}

#[derive(Clone, Debug, Default)]
pub struct SecondaryMatEntry {
    pub key: u32,
    pub hit_count: u32,
    pub fallback_grey_count: u32,
    pub reject_mask: u32,
    pub word0: u32,
    pub route_flags: u32,
    pub sample_route_idx: u32,
    pub sample_inst_id: u32,
    pub sample_inst_mask: u32,
    pub sample_px: [u32; 2],
    /// Raw `t_RageRouting` dwords at byte offsets:
    /// `[48, 52, 56, 60, 64, 84, 88, 92, 96, 100, 104, 108, 112]` + `t_RageAttributes[+24]`.
    pub raw_tail: [u32; 14],
}

#[derive(Clone, Debug, Default)]
pub struct ForwardDrawEntry {
    pub vs_hash: String,
    pub ps_hash: String,
    pub mesh: bool,
    pub depth_write: bool,
    pub is_main_hdr: bool,
    pub rr_pass: String,
    pub draw_count: u32,
}

#[derive(Clone, Debug, Default)]
pub struct AuditReport {
    pub frame_idx: u32,
    pub total_primary_pixels: u64,
    pub total_secondary_hits: u64,
    pub total_secondary_fallbacks: u64,
    pub total_hash_overflows: u64,
    pub primary: Vec<PrimaryMatEntry>,
    pub secondary: Vec<SecondaryMatEntry>,
    pub forward_draws: Vec<ForwardDrawEntry>,
}

// --- CPU Forward-Transparent Draw Tracker (active only during audit recording window) ---

static HDR_COLOR_PTR: AtomicUsize = AtomicUsize::new(0);
static RECORDING_DRAWS: AtomicBool = AtomicBool::new(false);
static REPORT_WRITTEN: AtomicBool = AtomicBool::new(false);
static IPC_AUDIT_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static IPC_AUDIT_BUSY: AtomicBool = AtomicBool::new(false);

/// Schedules a repeatable on-demand material audit via live control IPC (`audit <out.json>`).
pub(crate) fn request_audit(out_path: PathBuf) {
    reset_draws();
    set_recording_draws(true);
    *IPC_AUDIT_PATH.lock().unwrap_or_else(|e| e.into_inner()) = Some(out_path);
    IPC_AUDIT_BUSY.store(true, Ordering::Release);
}

/// Consumes a pending IPC audit request on the GPU capture frame.
pub(crate) fn take_audit_capture_request() -> Option<PathBuf> {
    IPC_AUDIT_PATH.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// True while an on-demand IPC audit is queued or awaiting GPU readback + JSON flush.
pub(crate) fn is_audit_busy() -> bool {
    IPC_AUDIT_BUSY.load(Ordering::Acquire)
}

#[derive(Hash, PartialEq, Eq, Clone)]
struct DrawKey {
    vs_hash: String,
    ps_hash: String,
    mesh: bool,
    depth_write: bool,
    is_main_hdr: bool,
    rr_pass: String,
}

fn draw_map() -> &'static Mutex<HashMap<DrawKey, u32>> {
    static MAP: OnceLock<Mutex<HashMap<DrawKey, u32>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn note_hdr_color_target(ptr: usize) {
    if ptr != 0 {
        HDR_COLOR_PTR.store(ptr, Ordering::Relaxed);
    }
}

pub(crate) fn is_recording_draws() -> bool {
    RECORDING_DRAWS.load(Ordering::Relaxed)
}

pub(crate) fn set_recording_draws(on: bool) {
    RECORDING_DRAWS.store(on, Ordering::Relaxed);
}

pub(crate) fn reset_draws() {
    if let Ok(mut g) = draw_map().lock() {
        g.clear();
    }
}

pub(crate) fn record_draw(
    p: &crate::pipeline::host::HostPipeline,
    targets: &[usize],
    depth: usize,
    depth_write: bool,
    mesh: bool,
) {
    let hdr_ptr = HDR_COLOR_PTR.load(Ordering::Relaxed);
    let is_main_hdr = hdr_ptr != 0 && targets.first().copied() == Some(hdr_ptr);
    // Track either draws targeting the main HDR scene buffer OR single-target depth-tested non-depth-writing
    // forward transparent passes (e.g. glass/water/lens/particle prepasses).
    let is_forward_transparent = targets.len() == 1 && depth != 0 && !depth_write;
    if !is_main_hdr && !is_forward_transparent {
        return;
    }
    let mut vs_hash = String::new();
    let mut ps_hash = String::new();
    for st in &p.stages {
        match st.shader.stage {
            "vertex" | "mesh" => vs_hash = st.shader.hash.clone(),
            "pixel" => ps_hash = st.shader.hash.clone(),
            _ => {}
        }
    }
    let key = DrawKey {
        vs_hash,
        ps_hash,
        mesh,
        depth_write,
        is_main_hdr,
        rr_pass: format!("{:?}", p.rr_pass),
    };
    if let Ok(mut g) = draw_map().lock() {
        *g.entry(key).or_insert(0) += 1;
    }
}

fn take_forward_draws() -> Vec<ForwardDrawEntry> {
    let mut out = Vec::new();
    if let Ok(g) = draw_map().lock() {
        for (k, &count) in g.iter() {
            out.push(ForwardDrawEntry {
                vs_hash: k.vs_hash.clone(),
                ps_hash: k.ps_hash.clone(),
                mesh: k.mesh,
                depth_write: k.depth_write,
                is_main_hdr: k.is_main_hdr,
                rr_pass: k.rr_pass.clone(),
                draw_count: count,
            });
        }
    }
    out.sort_by(|a, b| {
        b.is_main_hdr
            .cmp(&a.is_main_hdr)
            .then_with(|| b.draw_count.cmp(&a.draw_count))
            .then_with(|| a.ps_hash.cmp(&b.ps_hash))
    });
    out
}

/// Parses a 32 KiB `u_ProbeBuffer` GPU readback slice into an [`AuditReport`].
pub fn parse_gpu_buffer(frame_idx: u32, bytes: &[u8]) -> AuditReport {
    let rd = |off: usize| -> u32 {
        if off + 4 <= bytes.len() {
            u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
        } else {
            0
        }
    };

    let mut primary = Vec::new();
    for mat_id in 0..AUDIT_PRIMARY_COUNT as u32 {
        let base = AUDIT_PRIMARY_BASE + (mat_id as usize) * AUDIT_PRIMARY_STRIDE;
        let raw_count = rd(base + 0);
        if raw_count == 0 {
            continue;
        }
        // `matId == 0` is sampled at 1/16th stride in HLSL to eliminate atomic contention.
        let pixel_count = if mat_id == 0 {
            u64::from(raw_count) * 16
        } else {
            u64::from(raw_count)
        };
        let (status, mat_flags, unhandled_bits) = classify_primary_mat(mat_id);
        let packed_px = rd(base + 8);
        primary.push(PrimaryMatEntry {
            mat_id,
            status: status.as_str(),
            mat_flags,
            unhandled_bits,
            pixel_count,
            aux_mask: rd(base + 4),
            sample_px: [packed_px & 0xFFFF, packed_px >> 16],
            sample_gbuf: [
                rd(base + 12),
                rd(base + 16),
                rd(base + 20),
                rd(base + 24),
                rd(base + 28),
            ],
            sample_route_idx: rd(base + 32),
            sample_word0: rd(base + 36),
            sample_route_flags: rd(base + 40),
            sample_inst_mask: rd(base + 44),
        });
    }
    primary.sort_by(|a, b| b.pixel_count.cmp(&a.pixel_count));

    let mut secondary = Vec::new();
    for slot in 0..AUDIT_SECONDARY_SLOTS {
        let base = AUDIT_SECONDARY_BASE + slot * AUDIT_SECONDARY_STRIDE;
        let key = rd(base + 0);
        let hit_count = rd(base + 4);
        if key == 0 || hit_count == 0 {
            continue;
        }
        let packed_px = rd(base + 36);
        let mut raw_tail = [0u32; 14];
        for (i, dst) in raw_tail.iter_mut().enumerate() {
            *dst = rd(base + 40 + i * 4);
        }
        secondary.push(SecondaryMatEntry {
            key,
            hit_count,
            fallback_grey_count: rd(base + 8),
            reject_mask: rd(base + 12),
            word0: rd(base + 16),
            route_flags: rd(base + 20),
            sample_route_idx: rd(base + 24),
            sample_inst_id: rd(base + 28),
            sample_inst_mask: rd(base + 32),
            sample_px: [packed_px & 0xFFFF, packed_px >> 16],
            raw_tail,
        });
    }
    secondary.sort_by(|a, b| b.hit_count.cmp(&a.hit_count));

    let total_primary_pixels = primary.iter().map(|e| e.pixel_count).sum();
    let total_secondary_hits = u64::from(rd(AUDIT_GLOBALS_BASE + 4));
    let total_secondary_fallbacks = u64::from(rd(AUDIT_GLOBALS_BASE + 8));
    let total_hash_overflows = u64::from(rd(AUDIT_GLOBALS_BASE + 12));

    AuditReport {
        frame_idx,
        total_primary_pixels,
        total_secondary_hits,
        total_secondary_fallbacks,
        total_hash_overflows,
        primary,
        secondary,
        forward_draws: take_forward_draws(),
    }
}

/// Formats an [`AuditReport`] cleanly as JSON without external serde dependencies.
pub fn format_report_json(r: &AuditReport) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(16 * 1024);
    let _ = writeln!(s, "{{");
    let _ = writeln!(s, "  \"frame_idx\": {},", r.frame_idx);
    let _ = writeln!(s, "  \"total_primary_pixels\": {},", r.total_primary_pixels);
    let _ = writeln!(s, "  \"total_secondary_hits\": {},", r.total_secondary_hits);
    let _ = writeln!(s, "  \"total_secondary_fallbacks\": {},", r.total_secondary_fallbacks);
    let _ = writeln!(s, "  \"total_hash_overflows\": {},", r.total_hash_overflows);

    let _ = writeln!(s, "  \"primary_materials\": [");
    let denom = r.total_primary_pixels.max(1) as f64;
    for (i, p) in r.primary.iter().enumerate() {
        let pct = (p.pixel_count as f64) * 100.0 / denom;
        let comma = if i + 1 < r.primary.len() { "," } else { "" };
        let _ = writeln!(
            s,
            "    {{\"mat_id\": {}, \"status\": \"{}\", \"pixels\": {}, \"pct\": {:.3}, \"mat_flags\": \"0x{:06x}\", \"unhandled_bits\": \"0x{:06x}\", \"aux_mask\": \"0x{:04x}\", \"sample_px\": [{}, {}], \"sample_gbuf\": [\"0x{:08x}\", \"0x{:08x}\", \"0x{:08x}\", \"0x{:08x}\", \"0x{:08x}\"], \"sample_route\": {}, \"sample_word0\": \"0x{:08x}\", \"sample_rflags\": \"0x{:04x}\", \"sample_mask\": \"0x{:02x}\"}}{}",
            p.mat_id,
            p.status,
            p.pixel_count,
            pct,
            p.mat_flags,
            p.unhandled_bits,
            p.aux_mask,
            p.sample_px[0],
            p.sample_px[1],
            p.sample_gbuf[0],
            p.sample_gbuf[1],
            p.sample_gbuf[2],
            p.sample_gbuf[3],
            p.sample_gbuf[4],
            p.sample_route_idx,
            p.sample_word0,
            p.sample_route_flags,
            p.sample_inst_mask,
            comma
        );
    }
    let _ = writeln!(s, "  ],");

    let _ = writeln!(s, "  \"secondary_materials\": [");
    for (i, sec) in r.secondary.iter().enumerate() {
        let fb_pct = if sec.hit_count > 0 {
            (sec.fallback_grey_count as f64) * 100.0 / (sec.hit_count as f64)
        } else {
            0.0
        };
        let comma = if i + 1 < r.secondary.len() { "," } else { "" };
        let tail_hex: Vec<String> = sec.raw_tail.iter().map(|w| format!("\"0x{w:08x}\"")).collect();
        let _ = writeln!(
            s,
            "    {{\"word0\": \"0x{:08x}\", \"route_flags\": \"0x{:04x}\", \"hits\": {}, \"fallback_grey\": {}, \"fallback_pct\": {:.2}, \"reject_mask\": \"0x{:02x}\", \"sample_route\": {}, \"sample_inst_id\": \"0x{:06x}\", \"sample_mask\": \"0x{:02x}\", \"sample_px\": [{}, {}], \"raw_tail_48_112_attr24\": [{}]}}{}",
            sec.word0,
            sec.route_flags,
            sec.hit_count,
            sec.fallback_grey_count,
            fb_pct,
            sec.reject_mask,
            sec.sample_route_idx,
            sec.sample_inst_id,
            sec.sample_inst_mask,
            sec.sample_px[0],
            sec.sample_px[1],
            tail_hex.join(", "),
            comma
        );
    }
    let _ = writeln!(s, "  ],");

    let _ = writeln!(s, "  \"forward_draws\": [");
    for (i, fd) in r.forward_draws.iter().enumerate() {
        let comma = if i + 1 < r.forward_draws.len() { "," } else { "" };
        let _ = writeln!(
            s,
            "    {{\"ps\": \"{}\", \"vs\": \"{}\", \"draws\": {}, \"main_hdr\": {}, \"depth_write\": {}, \"mesh\": {}, \"rr_pass\": \"{}\"}}{}",
            fd.ps_hash,
            fd.vs_hash,
            fd.draw_count,
            fd.is_main_hdr,
            fd.depth_write,
            fd.mesh,
            fd.rr_pass,
            comma
        );
    }
    let _ = writeln!(s, "  ]");
    let _ = writeln!(s, "}}");
    s
}

fn write_report(frame_idx: u32, bytes: &[u8], out_path: Option<&Path>) {
    let report = parse_gpu_buffer(frame_idx, bytes);
    let unhandled_primary: Vec<String> = report
        .primary
        .iter()
        .filter(|p| p.status != "handled")
        .map(|p| {
            format!(
                "mat{}({}:{},unh={:#x},aux={:#x})",
                p.mat_id, p.status, p.pixel_count, p.unhandled_bits, p.aux_mask
            )
        })
        .collect();
    let fb_pct = if report.total_secondary_hits > 0 {
        (report.total_secondary_fallbacks as f64) * 100.0 / (report.total_secondary_hits as f64)
    } else {
        0.0
    };
    tracing::info!(
        frame_idx,
        primary_mats = report.primary.len(),
        secondary_classes = report.secondary.len(),
        secondary_hits = report.total_secondary_hits,
        secondary_fallback_pct = format_args!("{fb_pct:.2}%"),
        hash_overflows = report.total_hash_overflows,
        forward_shaders = report.forward_draws.len(),
        non_handled_primary = ?unhandled_primary,
        "RTXPT v2 proactive material coverage audit complete"
    );
    if let Some(path) = out_path {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let json = format_report_json(&report);
        let tmp = path.with_extension("json.tmp");
        let res = std::fs::write(&tmp, &json)
            .and_then(|()| std::fs::rename(&tmp, path))
            .or_else(|_| std::fs::write(path, &json));
        if let Err(e) = res {
            tracing::warn!(path = %path.display(), error = %e, "failed to write material_audit.json");
        } else {
            tracing::info!(path = %path.display(), "wrote material_audit.json");
        }
    }
}

/// Logs the audit summary and writes `material_audit.json` once per run (env-var mode).
pub(crate) fn emit_once(frame_idx: u32, bytes: &[u8], out_path: Option<&Path>) {
    if REPORT_WRITTEN.swap(true, Ordering::Relaxed) {
        return;
    }
    write_report(frame_idx, bytes, out_path);
}

/// Completes a repeatable on-demand IPC audit request and clears `is_audit_busy()`.
pub(crate) fn finish_ipc_audit(frame_idx: u32, bytes: &[u8], out_path: &Path) {
    set_recording_draws(false);
    write_report(frame_idx, bytes, Some(out_path));
    IPC_AUDIT_BUSY.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_known_and_unknown_primary_materials() {
        let (st0, f0, u0) = classify_primary_mat(0);
        assert_eq!((st0, f0, u0), (MatStatus::Handled, 0, 0));

        // matId 1 = CLEARCOAT (exact 2-lobe d45b2b89 BRDF -> handled)
        let (st1, _, u1) = classify_primary_mat(1);
        assert_eq!((st1, u1), (MatStatus::Handled, 0));

        // matId 4 = EMISSIVE (64 = 1<<6 -> handled)
        let (st4, _, u4) = classify_primary_mat(4);
        assert_eq!((st4, u4), (MatStatus::Handled, 0));

        // matId 2 = SHEEN_FOL (4 = 1<<2 -> handled)
        let (st2, f2, u2) = classify_primary_mat(2);
        assert_eq!((st2, f2, u2), (MatStatus::Handled, 4, 0));

        // matId 21 = EYE_CORNEA (1024) + SSS (32) + ANISO_BASE (2) -> approx multi-layer
        let (st21, _, u21) = classify_primary_mat(21);
        assert_eq!((st21, u21), (MatStatus::Approx, 0));

        // matId 10 = HAZE (1<<14 = 16384 -> exact be640574 dual-lobe haze -> handled!)
        let (st10, f10, u10) = classify_primary_mat(10);
        assert_eq!((st10, f10, u10), (MatStatus::Handled, 16384, 0));

        // matId 28 = BLURTRANSMISSION (1<<18 = 262144 -> exact 0e44bcc5 -> handled!)
        let (st28, f28, u28) = classify_primary_mat(28);
        assert_eq!((st28, f28, u28), (MatStatus::Handled, 262144, 0));

        // Zero unhandled matIds across all 30 retail GTA VI material IDs!
        for mat_id in 0..30 {
            let (st, _, unh) = classify_primary_mat(mat_id);
            assert_ne!(st, MatStatus::Unhandled, "matId {mat_id} still has unhandled bits {unh:#x}");
        }
    }

    #[test]
    fn parses_gpu_audit_buffer_and_formats_valid_json() {
        let mut buf = vec![0u8; AUDIT_BUFFER_BYTES as usize];
        let mut wr = |off: usize, v: u32| {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        };
        // Primary matId 0 (sampled 1/16) -> 100 * 16 = 1600
        wr(AUDIT_PRIMARY_BASE + 0, 100);
        // Primary matId 1 (clearcoat) -> 50 pixels, aux_mask=0x2011, px=(120, 340)
        let b1 = AUDIT_PRIMARY_BASE + AUDIT_PRIMARY_STRIDE;
        wr(b1 + 0, 50);
        wr(b1 + 4, 0x2011);
        wr(b1 + 8, 120 | (340 << 16));
        // Secondary slot 3
        let s3 = AUDIT_SECONDARY_BASE + 3 * AUDIT_SECONDARY_STRIDE;
        wr(s3 + 0, 0x1234_5678);
        wr(s3 + 4, 400);
        wr(s3 + 8, 100);
        wr(s3 + 12, 0x03);
        wr(s3 + 16, 0x4240_0000);
        wr(s3 + 20, 0x0020);
        wr(s3 + 40, 0xDEAD_BEEF);
        // Globals
        wr(AUDIT_GLOBALS_BASE + 4, 400);
        wr(AUDIT_GLOBALS_BASE + 8, 100);

        let report = parse_gpu_buffer(64, &buf);
        assert_eq!(report.total_primary_pixels, 1650);
        assert_eq!(report.primary.len(), 2);
        assert_eq!(report.primary[0].mat_id, 0);
        assert_eq!(report.primary[1].mat_id, 1);
        assert_eq!(report.primary[1].sample_px, [120, 340]);
        assert_eq!(report.secondary.len(), 1);
        assert_eq!(report.secondary[0].hit_count, 400);
        assert_eq!(report.secondary[0].fallback_grey_count, 100);
        assert_eq!(report.secondary[0].raw_tail[0], 0xDEAD_BEEF);

        let json = format_report_json(&report);
        assert!(json.contains("\"primary_materials\""));
        assert!(json.contains("\"secondary_materials\""));
        assert!(json.contains("\"0xdeadbeef\""));
    }
}
