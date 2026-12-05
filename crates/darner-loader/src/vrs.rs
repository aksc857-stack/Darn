//! The title's variable-rate shading switched on (`DARNER_VRS_GATE=1`,
//! `DARNER_VRS_PASSES=all|<ids>`, `DARNER_VRS_CAP=<n>`; each off without it),
//! for `DARNER_VRS=1` (`darner-gpu`'s `vrs`), which passes its shading rates
//! and rate image to the card.
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets):
//!
//! - A per-pass VRS control (+0x369e10, called at the start of ten render
//!   passes with the pass id in `ecx`) returns at once unless bit 0 of the
//!   master gate byte +0x8770340 is set; else it reads the pass's entry of a
//!   21-entry table at +0x8770204 (12 bytes each: enable, use the rate image,
//!   rate, two combiners, three spare, a dword for slot 0x400), sets the
//!   rate (`RSSetShadingRate`, list slot 0x3f0) and the rate image
//!   (`RSSetShadingRateImage`, 0x3f8).
//! - Nothing in the build sets the gate: its one writer is the VRS init
//!   (+0x5787800), which clears it (`mov byte [+0x8770340], 0` at
//!   +0x578786a) when the device's tile size is not 8 or 16. So the title
//!   never shades coarsely.
//! - The table is copied at start-up (+0x5eb6c70) from a template in its
//!   read-only data at +0x6202960; only pass 0x13 is enabled there.
//! - The rate cap byte +0x8770347 comes from `vrs.maxsr` of the title's
//!   visual settings (1 in the shipped file), stored at +0x5787f2c.
//!
//! What is done: `DARNER_VRS_GATE=1` writes 1 to the gate before title code
//! runs and keeps it there (looked at twice a second); `DARNER_VRS_PASSES`
//! sets the enable byte of the named passes in the template before the title
//! copies it (`all`: every pass; else decimal ids 0 to 20, comma-separated);
//! `DARNER_VRS_CAP` holds the cap byte. Three places are compared first, by
//! length and BLAKE3, as `frame_rate` does (no bytes of the title are kept
//! here): the template, the gate's clear (its displacement names the gate)
//! and the cap's store (its displacement names the cap). If one differs,
//! nothing is changed.

use std::time::Duration;

struct Site {
    at: usize,
    len: usize,
    hash: &'static str,
}

/// The per-pass table's template, 21 entries of 12 bytes.
const TEMPLATE: Site = Site {
    at: 0x620_2960,
    len: PASSES * ENTRY,
    hash: "a828f07ecf4fc3ea243d4c76f8f1db72c1a252a03b5adde6875cd1f48289908e",
};
/// `mov byte [rip+...], 0` clearing the gate in the VRS init.
const GATE_CLEAR: Site = Site {
    at: 0x578_786a,
    len: 7,
    hash: "b9258fb3b9a631b3cb020620adfde5c3f1c755723b48c16bd179a5739bdbf89c",
};
/// `mov [rip+...], al` storing the rate cap in the VRS init.
const CAP_STORE: Site = Site {
    at: 0x578_7f2c,
    len: 6,
    hash: "ba99d7e28a005a22ea992bd7644cbed3d4d787c392efafa1fa9fb80b0301e1ae",
};

/// The master gate byte (bit 0).
pub const GATE: usize = 0x877_0340;
/// The rate cap byte.
pub const CAP: usize = 0x877_0347;
const PASSES: usize = 21;
const ENTRY: usize = 12;

/// The pass ids `spec` names: every one for `all`, else the decimal ids 0 to
/// 20 given with commas; `None` if malformed.
fn parse_passes(spec: &str) -> Option<Vec<usize>> {
    let spec = spec.trim();
    if spec.eq_ignore_ascii_case("all") {
        return Some((0..PASSES).collect());
    }
    let ids: Option<Vec<usize>> = spec
        .split(',')
        .map(|s| s.trim().parse::<usize>().ok().filter(|&id| id < PASSES))
        .collect();
    ids.filter(|ids| !ids.is_empty())
}

/// The template with the enable byte of each of `ids` set; the other bytes
/// as they were.
fn enabled(template: &[u8], ids: &[usize]) -> Vec<u8> {
    let mut out = template.to_vec();
    for &id in ids {
        out[id * ENTRY] = 1;
    }
    out
}

/// Whether the `site.len` bytes at `base + site.at` are the expected build's.
///
/// # Safety
/// `base..base + size` is the mapped title image.
unsafe fn same(base: usize, size: usize, site: &Site) -> bool {
    if site.at.checked_add(site.len).is_none_or(|end| end > size) {
        return false;
    }
    // SAFETY: inside the image, by the caller.
    let bytes = unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.len) };
    blake3::hash(bytes).to_hex().as_str() == site.hash
}

/// Writes `bytes` at `at` in the image's read-only data: whether it was done.
///
/// # Safety
/// `at..at + bytes.len()` lies in the mapped image and no thread runs title
/// code yet.
unsafe fn write_readonly(at: usize, bytes: &[u8]) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let mut old = 0;
    // SAFETY: by the caller.
    unsafe {
        if VirtualProtect(at as *const _, bytes.len(), PAGE_READWRITE, &mut old) == 0 {
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        VirtualProtect(at as *const _, bytes.len(), old, &mut old);
    }
    true
}

/// Applies what `DARNER_VRS_GATE`, `DARNER_VRS_PASSES` and `DARNER_VRS_CAP`
/// ask for; a line each on standard output.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
pub unsafe fn apply_asked(base: usize, size: usize) {
    let gate = std::env::var("DARNER_VRS_GATE").is_ok_and(|v| v.trim() == "1");
    let passes = match std::env::var("DARNER_VRS_PASSES") {
        Ok(spec) => match parse_passes(&spec) {
            Some(ids) => ids,
            None => {
                eprintln!(
                    "Darner: DARNER_VRS_PASSES={spec}: expected `all` or pass ids 0 to 20 with commas; ignored"
                );
                Vec::new()
            }
        },
        Err(_) => Vec::new(),
    };
    let cap = std::env::var("DARNER_VRS_CAP")
        .ok()
        .and_then(|v| v.trim().parse::<u8>().ok())
        .filter(|&c| c <= 10);
    if !gate && passes.is_empty() && cap.is_none() {
        return;
    }
    // SAFETY: the caller's promise.
    if ![&TEMPLATE, &GATE_CLEAR, &CAP_STORE]
        .iter()
        .all(|site| unsafe { same(base, size, site) })
    {
        tracing::warn!("VRS: the title's bytes are not the expected build's; nothing changed");
        eprintln!(
            "Darner: DARNER_VRS_GATE/PASSES/CAP: not the expected build of the title; nothing changed"
        );
        return;
    }
    if !passes.is_empty() {
        let at = base + TEMPLATE.at;
        // SAFETY: inside the image (checked by `same`).
        let template =
            unsafe { std::slice::from_raw_parts(at as *const u8, TEMPLATE.len) }.to_vec();
        // SAFETY: the caller's promise.
        let done = unsafe { write_readonly(at, &enabled(&template, &passes)) };
        tracing::info!(passes = ?passes, done, "VRS: passes enabled in the title's per-pass table (DARNER_VRS_PASSES)");
        println!(
            "vrs: passes {passes:?} enabled in the title's table: {}",
            if done {
                "done"
            } else {
                "Windows would not make it writable"
            }
        );
    }
    let mut held = Vec::new();
    if gate {
        held.push((GATE, 1u8));
    }
    if let Some(cap) = cap {
        held.push((CAP, cap));
    }
    if held.is_empty() {
        return;
    }
    for &(offset, value) in &held {
        // SAFETY: a byte of the image's writable data (zero-filled, committed with the image).
        unsafe { ((base + offset) as *mut u8).write_volatile(value) };
        tracing::info!(
            global = format_args!("{offset:#x}"),
            value,
            "VRS: byte set (DARNER_VRS_GATE / DARNER_VRS_CAP)"
        );
        println!("vrs: title+{offset:#x} = {value}, kept so");
    }
    let spawned = std::thread::Builder::new()
        .name("darner-vrs-gate".into())
        .spawn(move || {
            let mut said = 0;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                for &(offset, value) in &held {
                    let at = (base + offset) as *mut u8;
                    // SAFETY: as above; the title reads and writes it with plain byte loads and stores.
                    let was = unsafe { at.read_volatile() };
                    if was != value {
                        // SAFETY: as above.
                        unsafe { at.write_volatile(value) };
                        if said < 16 {
                            said += 1;
                            tracing::info!(
                                global = format_args!("{offset:#x}"),
                                was,
                                now = value,
                                "VRS: byte put back"
                            );
                        }
                    }
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "VRS: no thread to keep the bytes");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_are_read_as_asked() {
        assert_eq!(parse_passes("all").map(|v| v.len()), Some(21));
        assert_eq!(parse_passes(" 14 "), Some(vec![14]));
        assert_eq!(parse_passes("11,14,19"), Some(vec![11, 14, 19]));
        assert_eq!(parse_passes("21"), None);
        assert_eq!(parse_passes("x"), None);
        assert_eq!(parse_passes(""), None);
    }

    #[test]
    fn only_the_enable_bytes_change() {
        let template: Vec<u8> = (0..(PASSES * ENTRY) as u32)
            .map(|i| (i % 7) as u8 + 2)
            .collect();
        let out = enabled(&template, &[0, 14, 20]);
        for (i, (a, b)) in template.iter().zip(&out).enumerate() {
            if [0, 14 * ENTRY, 20 * ENTRY].contains(&i) {
                assert_eq!(*b, 1);
            } else {
                assert_eq!(a, b, "byte {i}");
            }
        }
    }

    #[test]
    fn the_sites_name_the_globals() {
        // `mov byte [rip+disp32], 0` (7 bytes) at the gate's clear and
        // `mov [rip+disp32], al` (6 bytes) at the cap's store: the hashes
        // fix the bytes; these lengths are the instructions'.
        assert_eq!(GATE_CLEAR.len, 7);
        assert_eq!(CAP_STORE.len, 6);
        assert_eq!(TEMPLATE.len, 252);
        assert!(
            [&TEMPLATE, &GATE_CLEAR, &CAP_STORE]
                .iter()
                .all(|s| s.hash.len() == 64)
        );
    }
}
