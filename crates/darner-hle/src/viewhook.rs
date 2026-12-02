//! The vignette and lens flare switches (`DARNER_VIGNETTE=0`, `DARNER_LENS_FLARE=0`; F1
//! "VIGNETTE", "LENS FLARES") in the title's code, for one known build of the title (offsets from
//! the preferred base `0x140000000`).
//!
//! Port of parts of PR #3590 of the project's earlier GitHub repo (author NICKNAMErutschovkonikovan),
//! with our own names for everything.
//!
//! VIGNETTE:
//!
//! However a vignette comes about in the title (the level's own, or a screen effect's), it
//! reaches the graphics card through one packing routine: `rcx` the constants being filled, `rdx`
//! the vignette, a 0x40-byte value with its strength as a float at `+0x30`. A strength of 0 is
//! what an empty vignette has, so the title itself packs "no vignette" that way. With the
//! vignette off, an entry hook hands the packer a copy of the vignette with that strength 0 (a
//! per-thread copy, read before the packer returns); the title's own values are never touched.
//! On, or with the switch unset, nothing is changed.
//!
//! LENS FLARES: the title's per-frame update of its picture-adjustment presets first calls a
//! routine that updates a fading one. A call-site redirect puts a routine of ours before that
//! call; with the lens flares asked off it looks up the preset that turns them down to their
//! least ([`view_fx::LENS_FLARES_MIN`], by hash) in the title's own preset table with the title's
//! own lookup, and applies it at full strength with the title's own apply, as the title applies
//! its presets. If this build's table has no such preset, one line is logged and the menu says
//! MISSING; nothing is applied.
//!
//! Every place is checked against the bytes it was found with first, and none is read outside
//! the image (a smaller one is not this build). When they differ the hook is not put in, the
//! menu says NOT ACTIVE, and one line says why.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use darner_gpu::view_fx::{self, State};
use darner_loader::callhook::{self, Regs};

const PREFERRED: usize = 0x1_4000_0000;
/// A `call rel32`.
const CALL_LEN: usize = 5;

/// The packer of a vignette's values (`rcx` out, `rdx` the vignette): `push rsi; push rdi;
/// push rbx; sub rsp, 0x60`.
const VIGNETTE_PACK: usize = 0x0067_e270;
const VIGNETTE_PACK_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x60];
/// What says it is that routine: `mov rdi, rdx` (the vignette kept) at `+0x31`, the tint read
/// (`vpmovzxbd xmm0, [rdi+0x34]`) at `+0x119`, the strength put into the fourth lane
/// (`vinsertps xmm0, xmm0, [rdi+0x30], 0x30`) at `+0x127`.
const VIGNETTE_KEPT: (usize, [u8; 3]) = (0x31, [0x48, 0x89, 0xD7]);
const VIGNETTE_TINT: (usize, [u8; 6]) = (0x119, [0xC4, 0xE2, 0x79, 0x31, 0x47, 0x34]);
const VIGNETTE_STRENGTH_READ: (usize, [u8; 7]) = (0x127, [0xC4, 0xE3, 0x79, 0x21, 0x47, 0x30, 0x30]);
/// Its two callers' `call` sites.
const VIGNETTE_CALLS: [usize; 2] = [0x0067_e13d, 0x0290_dad4];
/// A vignette's size, and where its strength is.
const VIGNETTE_LEN: usize = 0x40;
const VIGNETTE_STRENGTH: usize = 0x30;

/// The update's call of the first fading preset's routine: `call MODIFIERS_FIRST`.
const MODIFIERS_CALL: usize = 0x0049_4dcb;
const MODIFIERS_FIRST: usize = 0x0049_4eb0;
/// The title's preset lookup (`rcx` the table, `edx` the hash; the preset or 0):
/// `push rsi; test edx, edx; je`.
const LOOKUP: usize = 0x0049_4d20;
const LOOKUP_PROLOGUE: [u8; 5] = [0x56, 0x85, 0xD2, 0x0F, 0x84];
/// Its apply (`rcx` the preset, xmm1 the strength, `r8d` -1: the preset's own):
/// `push rsi; push rdi; sub rsp, 0x38`.
const APPLY: usize = 0x052a_9890;
const APPLY_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x38];
/// The preset table, as the title's own code names it (`lea rcx, [rip+...]`, 7 bytes, at
/// `TABLE_LEA`), and as far as the lookup reads it.
const TABLE: usize = 0x0ab4_68c0;
const TABLE_LEA: usize = 0x0049_4fa9;
const TABLE_READ: usize = 0x98;

/// A vignette's values, as the packer reads them (16-byte aligned, as the title's are).
#[repr(C, align(16))]
struct Vignette([u8; VIGNETTE_LEN]);

thread_local! {
    /// The copy the packer reads with the vignette off: one per thread, read before the packer
    /// returns. No destructor, so nothing is registered on the title's threads.
    static UNSEEN: UnsafeCell<Vignette> = const { UnsafeCell::new(Vignette([0; VIGNETTE_LEN])) };
}

/// Before the packer: with the vignette off, `rdx` (the vignette) becomes a copy of it whose
/// strength is 0.
unsafe extern "C" fn vignette_packing(regs: *mut Regs) {
    if !view_fx::vignette_off() {
        return;
    }
    // SAFETY: the thunk's saved registers, restored from there after this returns.
    let regs = unsafe { &mut *regs };
    let from = regs.rdx as *const u8;
    if from.is_null() {
        return;
    }
    let Ok(to) = UNSEEN.try_with(|v| v.get().cast::<u8>()) else { return };
    // SAFETY: `rdx` is the vignette the title passes, `VIGNETTE_LEN` bytes; `to` is this
    // thread's copy, read by the packer only, before it returns.
    unsafe {
        std::ptr::copy_nonoverlapping(from, to, VIGNETTE_LEN);
        to.add(VIGNETTE_STRENGTH).cast::<f32>().write(0.0);
    }
    regs.rdx = to as u64;
}

/// Whether `rva .. rva + len` lies inside an image of `size` bytes.
fn inside(size: usize, rva: usize, len: usize) -> bool {
    rva.checked_add(len).is_some_and(|end| end <= size)
}

/// Whether the image holds `want` at `rva`. A place outside the image holds nothing, and is not
/// read.
///
/// # Safety
/// `base .. base + size` is the mapped image.
unsafe fn holds(base: usize, size: usize, rva: usize, want: &[u8]) -> bool {
    // SAFETY: inside the caller's image (checked first).
    inside(size, rva, want.len()) && unsafe { std::slice::from_raw_parts((base + rva) as *const u8, want.len()) == want }
}

/// Whether the image has `call target` at `site`.
///
/// # Safety
/// As [`holds`].
unsafe fn calls(base: usize, size: usize, site: usize, target: usize) -> bool {
    // SAFETY: inside the caller's image (checked first).
    inside(size, site, CALL_LEN) && inside(size, target, 1) && callhook::is_call_to(unsafe { std::slice::from_raw_parts((base + site) as *const u8, CALL_LEN) }, base + site, base + target)
}

type Lookup = unsafe extern "system" fn(*mut u8, u32) -> *mut u8;
type Apply = unsafe extern "system" fn(*mut u8, f32, i32);

static MISSING_SAID: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);

/// With the lens flares asked off: the preset for them, found in `table` by `lookup` and applied
/// by `apply` at full strength (the title's own way). Missing: said once, nothing applied.
///
/// # Safety
/// `lookup` and `apply` are the title's (or stand-ins with their convention) and `table` is what
/// the lookup takes.
unsafe fn turn_flares_down(lookup: Lookup, apply: Apply, table: *mut u8) {
    if !view_fx::lens_flare_off() {
        return;
    }
    // SAFETY: the caller's promise.
    let preset = unsafe { lookup(table, view_fx::LENS_FLARES_MIN) };
    if preset.is_null() {
        if !MISSING_SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!("lens flares: this build's preset table has no preset for them; nothing applied");
        }
        view_fx::set_lens_flare_state(State::Missing);
        return;
    }
    view_fx::set_lens_flare_state(State::Active);
    // SAFETY: as above.
    unsafe { apply(preset, 1.0, -1) };
}

/// Before the update's first call: the lens flares' preset, if asked.
unsafe extern "C" fn presets_updating(_regs: *mut Regs) {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !view_fx::lens_flare_off() {
        return;
    }
    // SAFETY: the title's lookup and apply, whose entries `install_lens_flare` checked, called on
    // the title's thread where it calls them itself, with its table.
    unsafe {
        turn_flares_down(
            std::mem::transmute::<usize, Lookup>(base + LOOKUP),
            std::mem::transmute::<usize, Apply>(base + APPLY),
            (base + TABLE) as *mut u8,
        );
    }
}

/// Whether the image names the preset table where the title's own lookups name it
/// (`lea rcx, [rip + ...]` at [`TABLE_LEA`], to [`TABLE`]).
///
/// # Safety
/// As [`holds`].
unsafe fn names_table(base: usize, size: usize) -> bool {
    if !(inside(size, TABLE_LEA, 7) && inside(size, TABLE, TABLE_READ)) {
        return false;
    }
    // SAFETY: inside the caller's image (checked above).
    let lea = unsafe { std::slice::from_raw_parts((base + TABLE_LEA) as *const u8, 7) };
    lea[..3] == [0x48, 0x8D, 0x0D] && (TABLE_LEA + 7).wrapping_add_signed(i32::from_le_bytes([lea[3], lea[4], lea[5], lea[6]]) as isize) == TABLE
}

/// Puts the lens flare hook in, whatever the setting is.
///
/// # Safety
/// As [`install`].
unsafe fn install_lens_flare(base: usize, size: usize) {
    // SAFETY: the caller's image; each place is inside it before it is read.
    let (named, entries, call) = unsafe {
        (
            names_table(base, size),
            holds(base, size, LOOKUP, &LOOKUP_PROLOGUE) && holds(base, size, APPLY, &APPLY_PROLOGUE),
            calls(base, size, MODIFIERS_CALL, MODIFIERS_FIRST),
        )
    };
    if !(named && entries && call) {
        view_fx::set_lens_flare_state(State::Refused);
        tracing::warn!(named, entries, call, "lens flares: NOT ACTIVE, the preset table, lookup, apply or update differ (another build?)");
        return;
    }
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's promise; `redirect_call` checks the call's target first.
    match unsafe { callhook::redirect_call(base + MODIFIERS_CALL, base + MODIFIERS_FIRST, presets_updating) } {
        Ok(()) => {
            view_fx::set_lens_flare_state(State::Active);
            tracing::info!(off = view_fx::lens_flare_off(), "lens flare hook installed (the presets' frame update)");
        }
        Err(e) => {
            BASE.store(0, Ordering::Release);
            view_fx::set_lens_flare_state(State::Refused);
            tracing::warn!(error = %e, "lens flares: NOT ACTIVE, the call at {:#x} differs", PREFERRED + MODIFIERS_CALL);
        }
    }
}

/// Whether the image is this build's where the packer and its callers are.
///
/// # Safety
/// As [`holds`].
unsafe fn vignette_shaped(base: usize, size: usize) -> bool {
    // SAFETY: the caller's image; each place is inside it before it is read.
    unsafe {
        holds(base, size, VIGNETTE_PACK, &VIGNETTE_PACK_PROLOGUE)
            && holds(base, size, VIGNETTE_PACK + VIGNETTE_KEPT.0, &VIGNETTE_KEPT.1)
            && holds(base, size, VIGNETTE_PACK + VIGNETTE_TINT.0, &VIGNETTE_TINT.1)
            && holds(base, size, VIGNETTE_PACK + VIGNETTE_STRENGTH_READ.0, &VIGNETTE_STRENGTH_READ.1)
            && VIGNETTE_CALLS.iter().all(|&call| calls(base, size, call, VIGNETTE_PACK))
    }
}

/// Which hooks the environment at the start asks for. With none of the switches set nothing is
/// installed and no byte is written: the title runs as it always did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Armed {
    /// `DARNER_VIGNETTE` is present (any value: set it to 1 to arm, F1 then turns it off and on).
    pub vignette: bool,
    /// `DARNER_LENS_FLARE` is present (the same).
    pub lens_flare: bool,
}

impl Armed {
    /// What the process environment asks for.
    pub fn from_env() -> Armed {
        Armed {
            vignette: std::env::var_os(view_fx::VIGNETTE_VAR).is_some(),
            lens_flare: std::env::var_os(view_fx::LENS_FLARE_VAR).is_some(),
        }
    }
}

/// Puts in the hooks the environment asks for ([`Armed::from_env`]): the vignette and lens flare
/// hooks when their switch is present at all (so F1 can change them live). With none set, nothing
/// is installed and nothing is written. `size`: the image's size in memory.
///
/// # Safety
/// The title image is mapped at `base`, `size` bytes of it, and bound, and no title thread runs
/// yet.
pub unsafe fn install(base: usize, size: usize) {
    // SAFETY: the caller's promise.
    unsafe { install_armed(base, size, Armed::from_env()) };
}

/// [`install`] for the hooks in `armed`.
///
/// # Safety
/// As [`install`].
unsafe fn install_armed(base: usize, size: usize, armed: Armed) {
    // SAFETY: the caller's promise.
    unsafe {
        if armed.vignette {
            install_vignette(base, size);
        }
        if armed.lens_flare {
            install_lens_flare(base, size);
        }
    }
}

/// The vignette's hook.
///
/// # Safety
/// As [`install`].
unsafe fn install_vignette(base: usize, size: usize) {
    // SAFETY: the caller's image; each place is inside it before it is read.
    let shaped = unsafe { vignette_shaped(base, size) };
    // SAFETY: the caller's promise; the prologue is checked before anything is written.
    match shaped.then(|| unsafe { callhook::hook_entry(base + VIGNETTE_PACK, &VIGNETTE_PACK_PROLOGUE, vignette_packing) }) {
        Some(Ok(())) => {
            view_fx::set_vignette_state(State::Active);
            tracing::info!(off = view_fx::vignette_off(), "vignette hook installed (the vignette packer)");
        }
        Some(Err(e)) => {
            view_fx::set_vignette_state(State::Refused);
            tracing::warn!(error = %e, "vignette: NOT ACTIVE, the code at {:#x} differs (another build?)", PREFERRED + VIGNETTE_PACK);
        }
        None => {
            view_fx::set_vignette_state(State::Refused);
            tracing::warn!("vignette: NOT ACTIVE, the code at {:#x}, or a caller, is not this build's vignette packer", PREFERRED + VIGNETTE_PACK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, VirtualAlloc, VirtualFree};

    /// These tests share `view_fx`'s statics: one at a time.
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn alone() -> std::sync::MutexGuard<'static, ()> {
        ALONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A vignette of a test's: every byte its own, the strength 1.5.
    fn a_vignette() -> Vignette {
        let mut v = Vignette([0; VIGNETTE_LEN]);
        for (i, b) in v.0.iter_mut().enumerate() {
            *b = i as u8 ^ 0x5a;
        }
        v.0[VIGNETTE_STRENGTH..VIGNETTE_STRENGTH + 4].copy_from_slice(&1.5f32.to_le_bytes());
        v
    }

    static ASKED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
    static APPLIED: std::sync::Mutex<Vec<(usize, f32, i32)>> = std::sync::Mutex::new(Vec::new());
    static PRESET: [u8; 4] = [0; 4];

    unsafe extern "system" fn lookup_has(_table: *mut u8, hash: u32) -> *mut u8 {
        ASKED.lock().unwrap().push(hash);
        PRESET.as_ptr().cast_mut()
    }

    unsafe extern "system" fn lookup_lacks(_table: *mut u8, hash: u32) -> *mut u8 {
        ASKED.lock().unwrap().push(hash);
        std::ptr::null_mut()
    }

    unsafe extern "system" fn apply_noted(preset: *mut u8, strength: f32, from: i32) {
        APPLIED.lock().unwrap().push((preset as usize, strength, from));
    }

    /// With the lens flares asked off, the preset is looked up by its hash and applied at full
    /// strength; asked on, nothing is looked up; a missing preset is applied as nothing, and says so.
    #[test]
    fn the_lens_flare_preset_is_looked_up_and_applied_only_when_asked_off() {
        let _alone = alone();
        ASKED.lock().unwrap().clear();
        APPLIED.lock().unwrap().clear();
        view_fx::set_lens_flare_off(false);
        // SAFETY: stand-ins with the title's convention.
        unsafe { turn_flares_down(lookup_has, apply_noted, std::ptr::null_mut()) };
        assert!(ASKED.lock().unwrap().is_empty() && APPLIED.lock().unwrap().is_empty());

        view_fx::set_lens_flare_off(true);
        // SAFETY: as above.
        unsafe { turn_flares_down(lookup_has, apply_noted, std::ptr::null_mut()) };
        assert_eq!(*ASKED.lock().unwrap(), [view_fx::LENS_FLARES_MIN]);
        assert_eq!(*APPLIED.lock().unwrap(), [(PRESET.as_ptr() as usize, 1.0, -1)]);
        assert_eq!(view_fx::lens_flare_state(), State::Active);

        APPLIED.lock().unwrap().clear();
        // SAFETY: as above.
        unsafe { turn_flares_down(lookup_lacks, apply_noted, std::ptr::null_mut()) };
        assert!(APPLIED.lock().unwrap().is_empty());
        assert_eq!(view_fx::lens_flare_state(), State::Missing);
        view_fx::set_lens_flare_off(false);
        view_fx::set_lens_flare_state(State::NotInstalled);
    }

    /// The table is named by a `lea rcx, [rip+..]` that leads to it, and by nothing else.
    #[test]
    fn the_table_is_named_by_the_title_only_where_the_lea_leads_to_it() {
        let size = TABLE + TABLE_READ;
        let mut image = vec![0u8; size];
        let rel = (TABLE as i64 - (TABLE_LEA as i64 + 7)) as i32;
        image[TABLE_LEA..TABLE_LEA + 3].copy_from_slice(&[0x48, 0x8D, 0x0D]);
        image[TABLE_LEA + 3..TABLE_LEA + 7].copy_from_slice(&rel.to_le_bytes());
        let base = image.as_ptr() as usize;
        // SAFETY: the image is that vector.
        assert!(unsafe { names_table(base, size) });
        image[TABLE_LEA + 3] ^= 1;
        // SAFETY: as above.
        assert!(!unsafe { names_table(base, size) });
        // SAFETY: a smaller image reads nothing.
        assert!(!unsafe { names_table(base, TABLE_LEA) });
    }

    #[test]
    fn only_a_switch_that_is_present_arms_its_hook() {
        assert_eq!(Armed::default(), Armed { vignette: false, lens_flare: false });
    }

    #[test]
    fn places_outside_the_image_hold_nothing() {
        assert!(inside(0x1000, 0xff8, 8) && !inside(0x1000, 0xff9, 8) && !inside(0x1000, usize::MAX, 2));
    }

    /// An image that ends before the places this build has them at is not this build: nothing
    /// is read outside it, nothing is written, and the state says refused.
    #[test]
    fn an_image_too_small_is_left_alone() {
        let _alone = alone();
        let image = [0xCCu8; 64];
        // SAFETY: the image is those 64 bytes, and no place this build has lies in them.
        unsafe { install_armed(image.as_ptr() as usize, image.len(), Armed { vignette: true, lens_flare: true }) };
        assert_eq!((view_fx::vignette_state(), view_fx::lens_flare_state()), (State::Refused, State::Refused));
        assert!(image.iter().all(|&b| b == 0xCC));
        view_fx::set_vignette_state(State::NotInstalled);
        view_fx::set_lens_flare_state(State::NotInstalled);
    }

    /// Through the real thunk, on a packer of a test's with the title's prologue that hands back
    /// the vignette it was given and its strength: off, it reads a copy of it, strength 0 and
    /// every other byte the same, and the original is untouched; on, the original as it is.
    #[test]
    fn with_the_vignette_off_the_packer_reads_a_copy_of_strength_0() {
        let _alone = alone();
        // SAFETY: a fresh page of ours.
        let page = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        assert_ne!(page, 0);
        // The prologue | mov [rcx], rdx | movss xmm0, [rdx+0x30] | add rsp,0x60; pop rbx; pop rdi; pop rsi; ret
        let mut code = VIGNETTE_PACK_PROLOGUE.to_vec();
        code.extend([0x48, 0x89, 0x11, 0xF3, 0x0F, 0x10, 0x42, 0x30, 0x48, 0x83, 0xC4, 0x60, 0x5B, 0x5F, 0x5E, 0xC3]);
        // SAFETY: inside our writable page.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len()) };
        // SAFETY: our page, not running.
        unsafe { callhook::hook_entry(page, &VIGNETTE_PACK_PROLOGUE, vignette_packing) }.unwrap();
        // SAFETY: our code, which keeps the C convention: where to say the vignette read, the
        // vignette; its strength back.
        let pack = unsafe { std::mem::transmute::<usize, extern "C" fn(*mut *const u8, *const u8) -> f32>(page) };
        let title = a_vignette();
        let mut read: *const u8 = std::ptr::null();

        view_fx::set_vignette_off(false);
        assert_eq!(pack(&mut read, title.0.as_ptr()), 1.5);
        assert_eq!(read, title.0.as_ptr(), "on: the original");

        view_fx::set_vignette_off(true);
        assert_eq!(pack(&mut read, title.0.as_ptr()), 0.0);
        assert_ne!(read, title.0.as_ptr());
        assert_eq!(read as usize % 16, 0);
        // SAFETY: this thread's copy, `VIGNETTE_LEN` bytes.
        let copy = unsafe { std::slice::from_raw_parts(read, VIGNETTE_LEN) };
        let want = a_vignette();
        assert_eq!(&copy[..VIGNETTE_STRENGTH], &want.0[..VIGNETTE_STRENGTH]);
        assert_eq!(&copy[VIGNETTE_STRENGTH..VIGNETTE_STRENGTH + 4], &0f32.to_le_bytes());
        assert_eq!(&copy[VIGNETTE_STRENGTH + 4..], &want.0[VIGNETTE_STRENGTH + 4..]);
        assert_eq!(title.0, want.0, "the original is untouched");

        view_fx::set_vignette_off(false);
        assert_eq!(pack(&mut read, title.0.as_ptr()), 1.5);
    }

    /// An image of a test's laid out as this build's where the packer and its callers are (the
    /// rest reserved, not mapped): the hook goes in; a byte not this build's: left alone, and
    /// refused.
    #[test]
    fn the_hook_goes_in_by_the_builds_bytes() {
        let _alone = alone();
        let size = VIGNETTE_CALLS[1] + 0x1000;
        let image = || {
            // SAFETY: address space of ours, nothing mapped yet.
            let base = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE, PAGE_NOACCESS) } as usize;
            assert_ne!(base, 0);
            let put = |rva: usize, bytes: &[u8]| {
                // SAFETY: inside our reservation; the pages are committed for the bytes.
                unsafe {
                    assert!(!VirtualAlloc((base + rva) as _, bytes.len(), MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + rva) as *mut u8, bytes.len());
                }
            };
            put(VIGNETTE_PACK, &VIGNETTE_PACK_PROLOGUE);
            put(VIGNETTE_PACK + VIGNETTE_KEPT.0, &VIGNETTE_KEPT.1);
            put(VIGNETTE_PACK + VIGNETTE_TINT.0, &VIGNETTE_TINT.1);
            put(VIGNETTE_PACK + VIGNETTE_STRENGTH_READ.0, &VIGNETTE_STRENGTH_READ.1);
            for site in VIGNETTE_CALLS {
                let mut c = vec![0xE8];
                c.extend(((VIGNETTE_PACK as i64 - (site as i64 + 5)) as i32).to_le_bytes());
                put(site, &c);
            }
            base
        };
        let free = |base: usize| {
            // SAFETY: our reservation; nothing runs in it. The hook's thunk stays (unused).
            unsafe { VirtualFree(base as _, 0, MEM_RELEASE) };
        };

        // Nothing armed: nothing installed, no byte written, the states untouched.
        let base = image();
        // SAFETY: the image of the test's, `size` bytes; nothing runs in it.
        unsafe { install_armed(base, size, Armed::default()) };
        assert_eq!((view_fx::vignette_state(), view_fx::lens_flare_state()), (State::NotInstalled, State::NotInstalled));
        // SAFETY: committed above.
        assert_eq!(unsafe { *(base as *const u8).add(VIGNETTE_PACK) }, VIGNETTE_PACK_PROLOGUE[0]);
        free(base);

        let base = image();
        // SAFETY: as above.
        unsafe { install_armed(base, size, Armed { vignette: true, ..Armed::default() }) };
        assert_eq!(view_fx::vignette_state(), State::Active);
        // SAFETY: committed above.
        assert_eq!(unsafe { *(base as *const u8).add(VIGNETTE_PACK) }, 0xE9, "the packer now jumps to the thunk");
        free(base);

        // Another build's byte where the strength is read: left alone, refused.
        view_fx::set_vignette_state(State::NotInstalled);
        let base = image();
        // SAFETY: committed above, nothing runs.
        unsafe { *((base + VIGNETTE_PACK + VIGNETTE_STRENGTH_READ.0 + 5) as *mut u8) = 0x2C };
        // SAFETY: as above.
        unsafe { install_armed(base, size, Armed { vignette: true, ..Armed::default() }) };
        assert_eq!(view_fx::vignette_state(), State::Refused);
        // SAFETY: committed above.
        assert_eq!(unsafe { *(base as *const u8).add(VIGNETTE_PACK) }, VIGNETTE_PACK_PROLOGUE[0]);
        free(base);
        view_fx::set_vignette_state(State::NotInstalled);
    }
}
