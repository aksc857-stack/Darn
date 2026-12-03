//! The depth of field switch (`DARNER_DOF=0`; F1 "DEPTH OF FIELD") in the title's code, for one
//! known build of the title (offsets from the preferred base `0x140000000`).
//!
//! Port of the depth of field part of PR #3590 of the project's earlier GitHub repo (author
//! NICKNAMErutschovkonikovan), with our own names for everything.
//!
//! The title has one depth of field object whose kind is decided once, when the object is made,
//! and read every frame; kind 0 is what a failed setup leaves, and then none of its passes run
//! and the passes that would use it take their variant without it. The kind comes from a small
//! routine that stores a pair of kinds (both 2) in the object's request. With the depth of field
//! asked off at the start, the low byte of that routine's immediate (the kind) is made 0 before
//! any title thread runs, so the title sets it up as "none", whoever asks for it (cutscenes and
//! scopes too, as far as they use that object). Not live: changing the kind while the title runs
//! would leave its targets unresized on a change of resolution, so F1 says a change applies at
//! the next start. Not tried with DLSS or frame generation on.
//!
//! Every place is checked against the bytes it was found with first, and none is read outside
//! the image (a smaller one is not this build). When they differ nothing is written, the menu
//! says NOT ACTIVE, and one line says why. With the switch unset nothing is read or written.

use darner_gpu::view_fx::{self, State};
use darner_loader::callhook;

const PREFERRED: usize = 0x1_4000_0000;
/// A `call rel32`.
const CALL_LEN: usize = 5;

/// The depth of field's kind asked: `mov rax, 0x200000002` (the kind 2 and a second 2),
/// `mov [rcx+0xb8], dl`, `mov [rcx+0xa4], rax`. The kind is the immediate's low byte.
const DOF_KIND: usize = 0x0123_aeb0;
const DOF_KIND_CODE: [u8; 23] = [
    0x48, 0xB8, 0x02, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x88, 0x91, 0xB8, 0x00, 0x00, 0x00, 0x48, 0x89, 0x81, 0xA4, 0x00, 0x00, 0x00,
];
const DOF_KIND_BYTE: usize = 2;
/// Its one caller, the object's setup, and there the kind asked made the kind
/// (`mov eax, [rsi+0xa4]; mov [rsi+0x1b8], eax`).
const DOF_SETUP_CALL: usize = 0x0574_5083;
const DOF_KIND_TAKEN: (usize, [u8; 12]) = (0x0574_512b, [0x8B, 0x86, 0xA4, 0x00, 0x00, 0x00, 0x89, 0x86, 0xB8, 0x01, 0x00, 0x00]);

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

/// Whether the image is this build's where the depth of field's kind is asked and taken.
///
/// # Safety
/// As [`holds`].
unsafe fn dof_shaped(base: usize, size: usize) -> bool {
    // SAFETY: the caller's image; each place is inside it before it is read.
    unsafe { holds(base, size, DOF_KIND, &DOF_KIND_CODE) && calls(base, size, DOF_SETUP_CALL, DOF_KIND) && holds(base, size, DOF_KIND_TAKEN.0, &DOF_KIND_TAKEN.1) }
}

/// The depth of field made "none" at the start if asked (the kind's byte 2 becomes 0).
///
/// # Safety
/// As [`install`].
unsafe fn install_dof(base: usize, size: usize) {
    // SAFETY: the caller's image; each place is inside it before it is read.
    if !unsafe { dof_shaped(base, size) } {
        view_fx::set_dof_state(State::Refused);
        tracing::warn!("depth of field: NOT ACTIVE, the code at {:#x}, or its setup, is not this build's; left as it is", PREFERRED + DOF_KIND);
        return;
    }
    if !view_fx::dof_off() {
        view_fx::set_dof_state(State::Active);
        tracing::info!("depth of field: the title's own (the place for OFF was found)");
        return;
    }
    // SAFETY: the caller's promise; `patch_bytes` checks the byte first (`dof_shaped` the rest).
    match unsafe { callhook::patch_bytes(base + DOF_KIND + DOF_KIND_BYTE, &[0x02], &[0x00]) } {
        Ok(()) => {
            view_fx::set_dof_state(State::Active);
            tracing::info!("depth of field off: the title sets it up as none (kind 0)");
        }
        Err(e) => {
            view_fx::set_dof_state(State::Refused);
            tracing::warn!(error = %e, "depth of field: NOT ACTIVE, not switched off");
        }
    }
}

/// What the environment at the start asks for. With nothing set no byte is written: the title
/// runs as it always did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Armed {
    /// `DARNER_DOF=0` (only then is a byte written).
    pub dof: bool,
}

impl Armed {
    /// What the process environment asks for.
    pub fn from_env() -> Armed {
        Armed { dof: view_fx::asked_off(std::env::var(view_fx::DOF_VAR).ok().as_deref()) }
    }
}

/// Puts in what the environment asks for ([`Armed::from_env`]): the depth of field patch only
/// for `DARNER_DOF=0`. With it unset nothing is read or written. `size`: the image's size in
/// memory.
///
/// # Safety
/// The title image is mapped at `base`, `size` bytes of it, and bound, and no title thread runs
/// yet.
pub unsafe fn install(base: usize, size: usize) {
    // SAFETY: the caller's promise.
    unsafe { install_armed(base, size, Armed::from_env()) };
}

/// [`install`] for what is in `armed`.
///
/// # Safety
/// As [`install`].
unsafe fn install_armed(base: usize, size: usize, armed: Armed) {
    if armed.dof {
        view_fx::set_dof_off(true);
        // SAFETY: the caller's promise.
        unsafe { install_dof(base, size) };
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

    #[test]
    fn only_a_zero_arms_the_patch() {
        assert_eq!(Armed::default(), Armed { dof: false });
        // The depth of field is armed by 0 only (a byte is written for it).
        assert!(view_fx::asked_off(Some("0")) && !view_fx::asked_off(Some("1")) && !view_fx::asked_off(None));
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
        unsafe { install_armed(image.as_ptr() as usize, image.len(), Armed { dof: true }) };
        assert_eq!(view_fx::dof_state(), State::Refused);
        assert!(image.iter().all(|&b| b == 0xCC));
        view_fx::set_dof_state(State::NotInstalled);
        view_fx::set_dof_off(false);
    }

    /// An image of a test's laid out as this build's where the depth of field's kind is asked and
    /// taken: asked off, the kind's byte becomes 0; asked on, nothing is written; another build's
    /// byte where the setup takes the kind: nothing written, and refused.
    #[test]
    fn the_depth_of_field_goes_by_the_builds_bytes() {
        let _alone = alone();
        let size = DOF_KIND_TAKEN.0 + 0x1000;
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
            put(DOF_KIND, &DOF_KIND_CODE);
            let mut c = vec![0xE8];
            c.extend(((DOF_KIND as i64 - (DOF_SETUP_CALL as i64 + 5)) as i32).to_le_bytes());
            put(DOF_SETUP_CALL, &c);
            put(DOF_KIND_TAKEN.0, &DOF_KIND_TAKEN.1);
            base
        };
        let kind = |base: usize| {
            // SAFETY: committed above.
            unsafe { *((base + DOF_KIND + DOF_KIND_BYTE) as *const u8) }
        };
        let free = |base: usize| {
            // SAFETY: our reservation; nothing runs in it.
            unsafe { VirtualFree(base as _, 0, MEM_RELEASE) };
        };

        // Not armed: the byte stays, nothing is said.
        let base = image();
        // SAFETY: the image of the test's, `size` bytes; nothing runs in it.
        unsafe { install_armed(base, size, Armed::default()) };
        assert_eq!((view_fx::dof_state(), kind(base)), (State::NotInstalled, 2));
        free(base);

        view_fx::set_dof_off(true);
        let base = image();
        // SAFETY: as above.
        unsafe { install_dof(base, size) };
        assert_eq!((view_fx::dof_state(), kind(base)), (State::Active, 0));
        free(base);

        view_fx::set_dof_off(false);
        let base = image();
        // SAFETY: as above.
        unsafe { install_dof(base, size) };
        assert_eq!((view_fx::dof_state(), kind(base)), (State::Active, 2));
        free(base);

        view_fx::set_dof_off(true);
        let base = image();
        // SAFETY: committed above, nothing runs.
        unsafe { *((base + DOF_KIND_TAKEN.0 + 2) as *mut u8) = 0xA8 };
        // SAFETY: as above.
        unsafe { install_dof(base, size) };
        assert_eq!((view_fx::dof_state(), kind(base)), (State::Refused, 2));
        free(base);

        view_fx::set_dof_state(State::NotInstalled);
        view_fx::set_dof_off(false);
    }
}
