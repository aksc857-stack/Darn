//! The icon movie calls this bridge on the UI thread. Only our reserved
//! numeric call is intercepted; the game's ordinary ExternalInterface calls
//! still go to its own thunk.

use std::ffi::c_void;
use std::mem::{MaybeUninit, offset_of, size_of};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use darner_loader::LoadedImage;
use super::super::live_script::CALL_PREFIX;
use super::super::{CodeOffset, PointerOffset};
use super::InstalledLayouts;

const UNDEFINED: u32 = 0;
const INT: u32 = 2;
const TYPE_MASK: u32 = 31;
const MOST_LAYOUTS: usize = 8;

#[repr(C, align(8))]
struct Value {
    flags: u32,
    aux: [MaybeUninit<u32>; 3],
    data: [MaybeUninit<u32>; 2],
    tail: [MaybeUninit<u32>; 2],
}

const _: () = assert!(size_of::<Value>() == 32 && offset_of!(Value, data) == 16);

impl Value {
    fn int(value: u32) -> Self {
        let zero = MaybeUninit::new(0);
        Self { flags: INT, aux: [zero; 3], data: [MaybeUninit::new(value), zero], tail: [zero; 2] }
    }

    fn is_int(&self, value: u32) -> bool {
        // SAFETY: the integer variant only guarantees the low payload word.
        self.flags & TYPE_MASK == INT && unsafe { self.data[0].assume_init() } == value
    }
}

type Call = unsafe extern "system" fn(*const c_void, *const c_void, *const Value, *mut Value, u32, *const Value);
static ORIGINAL: OnceLock<Call> = OnceLock::new();
static LAYOUTS: OnceLock<Frames> = OnceLock::new();

struct Frames {
    current: fn() -> usize,
    letters: Vec<[char; 26]>,
    by_id: Vec<(usize, u32)>,
}

impl Frames {
    fn new(current: fn() -> usize, installed: InstalledLayouts) -> Self {
        let mut frames = Self { current, letters: Vec::new(), by_id: Vec::new() };
        for (id, letters) in installed {
            let index = if let Some(found) = frames.letters.iter().position(|other| *other == letters) {
                found
            } else {
                if frames.letters.len() == MOST_LAYOUTS {
                    continue;
                }
                frames.letters.push(letters);
                frames.letters.len() - 1
            };
            frames.by_id.push((id, index as u32 + 1));
        }
        frames
    }

    fn for_id(&self, current: usize) -> u32 {
        self.by_id.iter().find_map(|&(id, frame)| (current == id).then_some(frame)).unwrap_or(1)
    }
}

pub(super) fn layouts() -> Option<&'static [[char; 26]]> {
    LAYOUTS.get().map(|frames| frames.letters.as_slice())
}

pub(super) unsafe fn install(
    image: &LoadedImage,
    slot: PointerOffset,
    entry: CodeOffset,
    current: fn() -> usize,
    installed: InstalledLayouts,
) {
    let frames = Frames::new(current, installed);
    if frames.letters.len() < 2 {
        return;
    }
    let Ok(entry) = image.code_address(entry.0) else { return };
    // SAFETY: the known build and idle image are required by the caller.
    if unsafe { image.read_pointer(slot.0) }.ok() != Some(entry) {
        tracing::debug!("prompts: the live layout bridge did not match this build");
        return;
    }
    // SAFETY: this is the known call thunk, with the six arguments above.
    if ORIGINAL.set(unsafe { std::mem::transmute::<usize, Call>(entry) }).is_err() {
        return;
    }
    // SAFETY: the title has not started and the slot was verified above.
    match unsafe { image.write_pointer(slot.0, call as Call as usize) } {
        Ok(()) => {
            let _ = LAYOUTS.set(frames);
        }
        Err(error) => tracing::warn!(%error, "prompts: cannot install the live layout bridge"),
    }
}

unsafe extern "system" fn call(
    info: *const c_void, vm: *const c_void, receiver: *const Value,
    result: *mut Value, argc: u32, argv: *const Value,
) {
    if argc == 2 && !argv.is_null() && !result.is_null() {
        // SAFETY: the verified thunk receives `argc` contiguous arguments and a live result slot.
        let (a, b) = unsafe { (&*argv, &*argv.add(1)) };
        if a.is_int(CALL_PREFIX[0]) && b.is_int(CALL_PREFIX[1])
            // SAFETY: the result is a live slot provided by the verified thunk.
            && unsafe { (*result).flags } == UNDEFINED
            && let Some(frames) = LAYOUTS.get()
        {
            let frame = frames.for_id((frames.current)());
            static LAST: AtomicU32 = AtomicU32::new(0);
            if tracing::enabled!(tracing::Level::DEBUG) && LAST.swap(frame, Ordering::Relaxed) != frame {
                tracing::debug!(frame, "prompts: returning layout frame to an icon instance");
            }
            // SAFETY: only a primitive (undefined) result slot is replaced.
            unsafe { result.write(Value::int(frame)) };
            return;
        }
    }
    if let Some(original) = ORIGINAL.get() {
        // SAFETY: forward the verified ABI's arguments unchanged.
        unsafe { original(info, vm, receiver, result, argc, argv) };
    }
}

#[cfg(test)]
mod tests {
    use super::{Frames, INT, MOST_LAYOUTS, MaybeUninit, UNDEFINED, Value};

    #[test]
    fn reads_only_the_initialised_word_of_an_integer_value() {
        let mut value = Value {
            flags: INT,
            aux: [MaybeUninit::uninit(); 3],
            data: [MaybeUninit::new(42), MaybeUninit::uninit()],
            tail: [MaybeUninit::uninit(); 2],
        };
        assert!(value.is_int(42));
        assert!(!value.is_int(21));
        value.flags = UNDEFINED;
        value.data[0] = MaybeUninit::uninit();
        assert!(!value.is_int(42));
        assert!(Value::int(42).is_int(42));
    }

    #[test]
    fn frame_indices_are_stable_and_unknown_layouts_fall_back_to_the_first() {
        let en = ['A'; 26];
        let ru = ['Ф'; 26];
        let frames = Frames::new(|| 0, vec![(1, en), (2, ru), (3, en)]);
        assert_eq!(frames.letters, [en, ru]);
        assert_eq!(frames.for_id(1), 1);
        assert_eq!(frames.for_id(2), 2);
        assert_eq!(frames.for_id(3), 1);
        assert_eq!(frames.for_id(99), 1);
    }

    #[test]
    fn a_layout_alias_can_share_an_existing_frame_at_the_limit() {
        let mut layouts: Vec<_> = "abcdefghij".chars().enumerate().map(|(i, c)| (i + 1, [c; 26])).collect();
        layouts.push((100, ['b'; 26]));
        let frames = Frames::new(|| 0, layouts);
        assert_eq!(frames.letters.len(), MOST_LAYOUTS);
        assert_eq!(frames.for_id(MOST_LAYOUTS + 1), 1);
        assert_eq!(frames.for_id(100), 2);
    }
}
