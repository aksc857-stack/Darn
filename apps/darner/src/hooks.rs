//! Hooks in the title's own code, placed before it runs: the table for
//! the build is `darner_game::hooks`, the detours are the loader's, and
//! what a hook learns goes to the graphics side.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

static FENCE_WAIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static DEFAULT_COMPARE: AtomicUsize = AtomicUsize::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
static FAST_HITS: AtomicU64 = AtomicU64::new(0);
static SPIN_HITS: AtomicU64 = AtomicU64::new(0);
static WAKE_HITS: AtomicU64 = AtomicU64::new(0);
static TIMEOUT_HITS: AtomicU64 = AtomicU64::new(0);
static TIMEOUTS: AtomicU64 = AtomicU64::new(0);

/// Installs the native fence wait on the supported retail build unless disabled via DARNER_OPT_FENCE_WAIT=0.
pub fn fence_wait(blake3_hex: &str, base: usize) {
    if !darner_hle::opt_fence_wait() {
        return;
    }
    let Some(hook) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.fence_wait) else {
        tracing::debug!("hook: fence wait is unavailable for this build");
        return;
    };
    DEFAULT_COMPARE.store(base + hook.default_compare, Ordering::Relaxed);
    let f = hook.wait;
    // SAFETY: this build's entry and signature are known, and the title
    // has not started yet.
    match unsafe {
        darner_loader::detour(
            base + f.rva, f.entry, f.rip_relative, fence_wait_detour as *const () as usize, &FENCE_WAIT_ORIG,
        )
    } {
        Ok(()) => tracing::info!("hook: installed title fence wait"),
        Err(error) => tracing::warn!(%error, "hook: could not install title fence wait"),
    }
}

#[repr(C)]
struct FenceDesc {
    context: usize,
    compare: usize,
}

/// How long the title's fence wait sleeps on the fence's value before it looks again: only a
/// safety net, since `darner_gpu::fence::set`, the one writer, wakes address waiters at once.
/// It was 1 ms: tens of thousands of needless timer wake-ups a session.
const FENCE_WAIT_TIMEOUT_MS: u32 = 25;

fn fence_reached(observed: u64, expected: u64) -> bool {
    observed.wrapping_sub(expected) & 0x0080_0000_0000_0000 == 0
}

extern "system" fn fence_wait_detour(obj: *const c_void, expected: u64, desc: *const FenceDesc, mode: u8) {
    let fallback = || {
        FALLBACKS.fetch_add(1, Ordering::Relaxed);
        type Original = extern "system" fn(*const c_void, u64, *const FenceDesc, u8);
        // SAFETY: the installed detour saved the original with this ABI.
        let original: Original = unsafe { std::mem::transmute(FENCE_WAIT_ORIG.load(Ordering::Acquire)) };
        original(obj, expected, desc, mode);
    };
    if obj.is_null() || desc.is_null() {
        return fallback();
    }
    // SAFETY: the title passes a live descriptor for this call.
    let desc = unsafe { &*desc };
    if desc.context != 0 || desc.compare != DEFAULT_COMPARE.load(Ordering::Relaxed) {
        return fallback();
    }
    type Address = extern "system" fn(*const c_void) -> u64;
    // SAFETY: the title's live fence object has an address method at slot 12.
    let get_address: Address = unsafe {
        let vtable = *obj.cast::<*const usize>();
        std::mem::transmute(*vtable.add(0x60 / size_of::<usize>()))
    };
    let addr = get_address(obj);
    if addr == 0 || addr & 7 != 0 {
        return fallback();
    }
    // SAFETY: the fence owns this aligned qword throughout the call.
    let value = unsafe { &*(addr as *const AtomicU64) };
    let mut observed = value.load(Ordering::Acquire);
    if observed == u64::MAX {
        return fallback();
    }
    if fence_reached(observed, expected) {
        FAST_HITS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    for _ in 0..64 {
        std::hint::spin_loop();
        observed = value.load(Ordering::Acquire);
        if observed == u64::MAX {
            return fallback();
        }
        if fence_reached(observed, expected) {
            SPIN_HITS.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    loop {
        // SAFETY: `addr` is an aligned live fence qword and `observed` is a local u64.
        let woken =
            unsafe { darner_hle::wait_on_address(addr as *const c_void, (&raw const observed).cast(), 8, FENCE_WAIT_TIMEOUT_MS) };
        observed = value.load(Ordering::Acquire);
        if observed == u64::MAX {
            return fallback();
        }
        if fence_reached(observed, expected) {
            let hit = if woken { &WAKE_HITS } else { &TIMEOUT_HITS };
            let hits = hit.fetch_add(1, Ordering::Relaxed) + 1;
            if hits == 1 || (hits >= 64 && hits.is_power_of_two()) || hits.is_multiple_of(4096) {
                tracing::info!(
                    fast_hits = FAST_HITS.load(Ordering::Relaxed),
                    spin_hits = SPIN_HITS.load(Ordering::Relaxed),
                    wake_hits = WAKE_HITS.load(Ordering::Relaxed),
                    timeout_hits = TIMEOUT_HITS.load(Ordering::Relaxed),
                    timeouts = TIMEOUTS.load(Ordering::Relaxed),
                    fallbacks = FALLBACKS.load(Ordering::Relaxed),
                    "hook: title fence wait counters"
                );
            }
            return;
        }
        if !woken {
            TIMEOUTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Patches the title's constant buffer uploads in the image at `base` to
/// allocate on 256 bytes of the transient pool, if it is a build we have
/// them for (`darner_game::hooks::Hooks::constant_alignments`): a table's
/// constant view in the fed graphics heap is then on 256 bytes of its card
/// buffer, and bound where it is with no copy where no heap view reads it
/// (`darner_gpu`'s `draw::table_constants`). Without them such a view is
/// copied into the list's scratch memory there, as any view off 256 bytes
/// is. Call before the title runs.
pub fn constant_uploads(blake3_hex: &str, base: usize) {
    let Some(hooks) = darner_game::hooks::hooks(blake3_hex).filter(|h| !h.constant_alignments.is_empty()) else {
        tracing::warn!("hook: none for this build (constant buffer uploads): tables' constant views are copied");
        return;
    };
    let placed = hooks
        .constant_alignments
        .iter()
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet; `mov r8d, 10h` becomes
        // `mov r8d, 100h`.
        .filter(|&&rva| match unsafe {
            darner_loader::patch(base + rva, &[0x41, 0xB8, 0x10, 0, 0, 0], &[0x41, 0xB8, 0, 1, 0, 0])
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("hook: constant alignment at title+{rva:#x} not patched: {e}");
                false
            }
        })
        .count();
    tracing::debug!(
        "hook: {placed} of {} constant buffer uploads allocate on 256 bytes of the transient pool (bound in place)",
        hooks.constant_alignments.len()
    );
}

/// Whether the title is in its mode without an audio output, as the last
/// [`audio_output_mode`] saw it.
static AUDIO_NO_OUTPUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Entered at `aud_engine_set_no_output_q(engine, on)`: says when the title
/// gives up on an audio output, and when it has one again after that.
unsafe extern "C" fn audio_output_mode(regs: *mut darner_loader::callhook::Regs) {
    // SAFETY: the thunk passes its saved registers.
    let on = unsafe { (*regs).rdx } & 0xFF != 0;
    let was = AUDIO_NO_OUTPUT.swap(on, Ordering::Relaxed);
    if on && !was {
        tracing::warn!(
            "audio: the title found no audio output it could use and runs without sound (it may stay silent until the playback device changes or the game restarts)"
        );
    } else if !on && was {
        tracing::info!("audio: the title has an output again");
    }
}

/// Points the early return of the title's audio mix, taken when it has no
/// output stream, at the function's own exit that gives the stream
/// manager's lock back, and says when the title runs without an output
/// (`darner_game::hooks::AudioMixUnlock`), if it is a build we have them
/// for. Without the first, once the title's setup of the playback device
/// has failed the audio thread waits for the lock forever and the title
/// breaks when an effect command buffer is full. Call before the title
/// runs.
pub fn audio_mix_unlock(blake3_hex: &str, base: usize) {
    let Some(p) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.audio_mix_unlock.as_ref()) else {
        tracing::warn!(
            "hook: none for this build (audio mix lock): without a playback device the title's audio stalls and it breaks"
        );
        return;
    };
    let f = &p.no_output;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet; `hook_entry` checks the prologue,
    // which is whole instructions without a relative operand.
    if let Err(e) = unsafe { darner_loader::callhook::hook_entry(base + f.rva, f.entry, audio_output_mode) } {
        tracing::warn!("hook: audio output mode not watched: {e}");
    }
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; a read of its code.
    let tail = unsafe { std::slice::from_raw_parts((base + p.tail) as *const u8, p.tail_bytes.len()) };
    if tail != p.tail_bytes {
        tracing::warn!(
            "hook: audio mix lock not patched: the unlocking exit at title+{:#x} is {tail:02x?}, expected {:02x?}",
            p.tail,
            p.tail_bytes
        );
        return;
    }
    let Some(new) = p.patched() else {
        tracing::warn!("hook: audio mix lock not patched: the unlocking exit is out of a jump's reach");
        return;
    };
    // SAFETY: as above, and no title code runs yet; a `je rel32` becomes
    // one of the same length to another exit of the same function.
    match unsafe { darner_loader::patch(base + p.rva, &p.bytes, &new) } {
        Ok(()) => tracing::debug!("hook: the audio mix gives the stream lock back when it has no output stream"),
        Err(e) => tracing::warn!("hook: audio mix lock at title+{:#x} not patched: {e}", p.rva),
    }
}

/// Detours the title's spatial audio endpoint initializer
/// (`darner_game::hooks::SpatialAudioInit`) to diagnose COM failures on the
/// default endpoint and fall back to a working spatial render endpoint.
/// Call before the title runs.
pub fn spatial_audio_init(blake3_hex: &str, base: usize) {
    let Some(spec) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.spatial_audio_init.as_ref()) else {
        tracing::debug!("hook: none for this build (spatial audio fallback)");
        return;
    };
    // SAFETY: `spec` is looked up by this image's BLAKE3 hash and no title
    // thread runs yet.
    match unsafe { darner_hle::spatial_fallback::install(base, spec) } {
        Ok(()) => tracing::debug!(
            "hook: spatial audio initializer at title+{:#x} hooked for COM diagnostics and endpoint fallback",
            spec.init.rva
        ),
        Err(e) => tracing::warn!(
            "hook: spatial audio initializer at title+{:#x} not hooked: {e}",
            spec.init.rva
        ),
    }
}

/// Computes the 2 MiB-aligned UI memory pool size for two 3840x2160 legacy UI
/// surfaces plus two `w x h` RGBA8 64 KiB-tiled (`SW_64KB_D_X`, 128x128 px/tile)
/// UI targets. The title asserts at `+0x247AF2D` that at most `0x1FFFFF` bytes
/// remain unused in this pool (Issues #7 & #14).
pub fn ui_pool_bytes_for(w: u32, h: u32) -> u32 {
    ui_pool_bytes_for_layout((3840, 2160), (w, h))
}

pub(crate) fn ui_pool_bytes_for_layout(legacy: (u32, u32), output: (u32, u32)) -> u32 {
    let surface_64k = |(width, height): (u32, u32)| -> u64 {
        u64::from(width.div_ceil(128)) * u64::from(height.div_ceil(128)) * 65_536
    };
    let total = surface_64k(legacy) * 2 + surface_64k(output) * 2;
    total.next_multiple_of(2 << 20) as u32
}

pub(crate) const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The settings collection's copy (`0x1D70750`), which every settings store
/// goes through (the init's apply, the runtime updates, the backups): its
/// last store of the video block and the `vzeroupper` after it (11 bytes).
/// The video settings start at collection `+0x450`, so the legacy UI flag is
/// at `+0x638` (settings `+0x1E8`, byte), the legacy UI size at
/// `+0x63C/+0x640` (`+0x1EC/+0x1F0`) and the output size at `+0x654/+0x658`
/// (`+0x204/+0x208`).
const SETTINGS_COPY: u32 = 0x01d7_0b98;
const STOCK_SETTINGS_COPY: &str = "9d8829e6720f7624fd7004b8905ccfd6e1d9c6610ec186100f8350e091344038";
const SETTINGS_COPY_LEN: usize = 11;
/// Padding (`int3`, 60 bytes from `0x55FF284`) between two functions, inside
/// the mapped code.
const SETTINGS_CAVE: u32 = 0x055f_f285;
const SETTINGS_CAVE_LEN: usize = 59;

/// Our code for the cave: the copy's store (as `vmovdqu`, the same store),
/// then the three settings as Series S has them, with `output` as the output,
/// and the jump back after the patched site.
fn settings_cave_bytes(base: usize, output: (u32, u32), legacy: (u32, u32), stage: Option<usize>) -> anyhow::Result<Vec<u8>> {
    let pair = |w: u32, h: u32| (u64::from(h) << 32 | u64::from(w)).to_le_bytes();
    let mut cave = Vec::with_capacity(SETTINGS_CAVE_LEN);
    cave.extend_from_slice(&[0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]); // vmovdqu [rsi+0x638], ymm0
    cave.extend_from_slice(&[0xc6, 0x86, 0x38, 0x06, 0, 0, 0x01]); // mov byte [rsi+0x638], 1
    if let Some(stage) = stage {
        // The same aligned pair is read by the redirected UI-size references.
        // Keeping one source of truth permits a later frame-boundary update.
        cave.extend_from_slice(&[0x48, 0x8b, 0x05]); // mov rax, [rip + disp32]
        let next = base + SETTINGS_CAVE as usize + cave.len() + 4;
        let displacement = i32::try_from(stage as i64 - next as i64)?;
        cave.extend_from_slice(&displacement.to_le_bytes());
    } else {
        cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, legacy size
        cave.extend_from_slice(&pair(legacy.0, legacy.1));
    }
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x3c, 0x06, 0, 0]); // mov [rsi+0x63c], rax
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, output size
    cave.extend_from_slice(&pair(output.0, output.1));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]); // mov [rsi+0x654], rax
    cave.extend_from_slice(&[0xc5, 0xf8, 0x77]); // vzeroupper
    let back = i64::from(SETTINGS_COPY) + SETTINGS_COPY_LEN as i64 - (i64::from(SETTINGS_CAVE) + cave.len() as i64 + 5);
    cave.push(0xe9); // jmp back
    cave.extend_from_slice(&i32::try_from(back)?.to_le_bytes());
    anyhow::ensure!(cave.len() <= SETTINGS_CAVE_LEN, "settings cave code too long");
    Ok(cave)
}

/// `jmp cave` and NOPs over the copy's last store.
fn settings_copy_bytes() -> anyhow::Result<[u8; SETTINGS_COPY_LEN]> {
    let mut site = [0x90; SETTINGS_COPY_LEN];
    site[0] = 0xe9;
    let to = i64::from(SETTINGS_CAVE) - (i64::from(SETTINGS_COPY) + 5);
    site[1..5].copy_from_slice(&i32::try_from(to)?.to_le_bytes());
    Ok(site)
}

/// Replace the allocator's `mov ecx, immediate` with a read of a mutable
/// size. The call stub preserves flags and has the same net stack effect.
fn ui_pool_load_stub(address: usize) -> Vec<u8> {
    let mut code = vec![0x48, 0xb9]; // mov rcx, address
    code.extend_from_slice(&(address as u64).to_le_bytes());
    code.extend_from_slice(&[0x8b, 0x09, 0xc3]); // mov ecx, [rcx]; ret
    code
}

/// Darner's native output profile (GPL-3.0-or-later). Verify the mode, scale
/// and pool together before changing the mapped image or starting title threads.
pub unsafe fn ultrawide_output(hash: &str, base: usize, series_s: bool, output: (u32, u32), legacy: (u32, u32)) -> anyhow::Result<()> {
    anyhow::ensure!(hash == RETAIL_BUILD, "unsupported build for native ultrawide output");
    let mode = base + 0x0615_c100;
    let scale = base + 0x028f_1e7e;
    let (pool, stock_pool) = if series_s {
        (base + 0x0247_ad45, [0xb8, 0, 0, 0x20, 5])
    } else {
        (base + 0x0247_ad4a, [0xb9, 0, 0, 0, 4])
    };
    // SAFETY: the caller holds the mapped retail image, identified above.
    unsafe {
        let stock_mode = (mode as *const [u8; 16]).read_unaligned();
        anyhow::ensure!(blake3::hash(&stock_mode).to_hex().as_str() ==
            "abfb5438d8153b6a0b8d08f33f4f0066e5383925b55aacc5f669131f3f51d4cf", "unexpected SDR mode");
        let stock_scale = (2.0f32 / 3.0).to_le_bytes();
        anyhow::ensure!((scale as *const [u8; 4]).read_unaligned() == stock_scale, "unexpected temporal scale");
        anyhow::ensure!((pool as *const [u8; 5]).read_unaligned() == stock_pool, "unexpected UI pool");
        let copy = base + SETTINGS_COPY as usize;
        let cave = base + SETTINGS_CAVE as usize;
        let stock_copy = (copy as *const [u8; SETTINGS_COPY_LEN]).read_unaligned();
        anyhow::ensure!(blake3::hash(&stock_copy).to_hex().as_str() == STOCK_SETTINGS_COPY, "unexpected settings copy");
        let code = settings_cave_bytes(base, output, legacy, crate::hud_virtual::stage_address())?;
        let jump = settings_copy_bytes()?;
        anyhow::ensure!((cave as *const [u8; SETTINGS_CAVE_LEN]).read_unaligned() == [0xcc; SETTINGS_CAVE_LEN], "unexpected settings padding");
        let mut new_mode = stock_mode;
        new_mode[..4].copy_from_slice(&output.0.to_le_bytes());
        new_mode[4..8].copy_from_slice(&output.1.to_le_bytes());
        let mut new_pool = stock_pool;
        new_pool[1..].copy_from_slice(&ui_pool_bytes_for_layout(legacy, output).to_le_bytes());
        darner_loader::patch(cave, &[0xcc; SETTINGS_CAVE_LEN][..code.len()], &code)?;
        darner_loader::patch(copy, &stock_copy, &jump)?;
        darner_loader::patch(mode, &stock_mode, &new_mode)?;
        darner_loader::patch(scale, &stock_scale, &1.0f32.to_le_bytes())?;
        if let Some(address) = crate::hud_virtual::pool_address() {
            // A live resize may temporarily need the previous layout's pool.
            // The title's assert assumes the pool is within 2 MiB of the
            // exact current allocation, which is not true if it has grown.
            let check = base + 0x0247_af2b;
            let stock_check = [0x76, 0x01];
            let oversized_ok = [0xeb, 0x01];
            anyhow::ensure!((check as *const [u8; 2]).read_unaligned() == stock_check, "unexpected UI pool size check");
            // SAFETY: the aligned writable word belongs to our HUD storage;
            // the stub is installed before title threads start.
            (address as *mut std::sync::atomic::AtomicU32)
                .write(std::sync::atomic::AtomicU32::new(ui_pool_bytes_for_layout(legacy, output)));
            darner_loader::call_stub(pool, &stock_pool, &ui_pool_load_stub(address))?;
            darner_loader::patch(check, &stock_check, &oversized_ok)?;
        } else {
            darner_loader::patch(pool, &stock_pool, &new_pool)?;
        }
    }
    Ok(())
}

/// Patches the Series X (`+0x247AD4A`) and Series S (`+0x247AD45`) UI memory
/// pool sizes in the retail build when a custom output resolution is requested,
/// preventing the `+0x247AF2D` (`exit -2147483645`) assert at `System Init`.
pub fn ui_pool_for_resolution(blake3_hex: &str, base: usize, series_s: bool, (w, h): (u32, u32)) {
    const UI_POOL_X: usize = 0x0247_AD4A; // mov ecx, 0x04000000 (64 MiB)
    const UI_POOL_S: usize = 0x0247_AD45; // mov eax, 0x05200000 (82 MiB)
    if blake3_hex != RETAIL_BUILD {
        return;
    }
    // Stock Series X @ 3840x2160 (legacy flag 0) and Stock Series S @ 1920x1080 need no patch.
    if (!series_s && (w, h) == (3840, 2160)) || (series_s && (w, h) == (1920, 1080)) {
        return;
    }
    let pool = ui_pool_bytes_for(w, h);
    let bytes = pool.to_le_bytes();
    let (rva, expected, replacement) = if series_s {
        (
            UI_POOL_S,
            [0xB8, 0x00, 0x00, 0x20, 0x05],
            [0xB8, bytes[0], bytes[1], bytes[2], bytes[3]],
        )
    } else {
        (
            UI_POOL_X,
            [0xB9, 0x00, 0x00, 0x00, 0x04],
            [0xB9, bytes[0], bytes[1], bytes[2], bytes[3]],
        )
    };
    // SAFETY: verified retail build hash and exact stock opcode bytes before patching.
    match unsafe { darner_loader::patch(base + rva, &expected, &replacement) } {
        Ok(()) => {
            tracing::info!(
                width = w,
                height = h,
                pool_mb = pool >> 20,
                "hook: UI memory pool patched for custom resolution"
            );
            println!(
                "resolution     UI memory pool adjusted to {} MiB for {w}x{h}",
                pool >> 20
            );
        }
        Err(e) => {
            tracing::warn!("hook: UI pool at title+{rva:#x} not patched: {e}");
        }
    }
}

#[cfg(test)]
mod ui_pool_tests {
    use super::{SETTINGS_CAVE, settings_cave_bytes, ui_pool_bytes_for, ui_pool_bytes_for_layout};

    #[test]
    fn settings_copy_reads_the_shared_hud_size() {
        let base = 0x1_4000_0000usize;
        let stage = base + 0x0800_0000;
        let cave = settings_cave_bytes(base, (3440, 1440), (5160, 2160), Some(stage)).unwrap();
        let load = cave.windows(3).position(|bytes| bytes == [0x48, 0x8b, 0x05]).unwrap();
        let displacement = i32::from_le_bytes(cave[load + 3..load + 7].try_into().unwrap());
        let next = base + SETTINGS_CAVE as usize + load + 7;
        assert_eq!(next.checked_add_signed(displacement as isize), Some(stage));
    }

    #[test]
    fn ui_pool_matches_known_console_and_1440p_sizes() {
        assert_eq!(ui_pool_bytes_for(1920, 1080), 0x0520_0000); // 82 MiB (exact Series S stock)
        assert_eq!(ui_pool_bytes_for(2560, 1440), 0x05E0_0000); // 94 MiB (exact Darner 1440p)
        assert_eq!(ui_pool_bytes_for(3840, 2160), 0x0800_0000); // 128 MiB (exact Darner 4K S)
        assert_eq!(ui_pool_bytes_for(1664, 936), 0x04E0_0000); // 78 MiB
        assert_eq!(ui_pool_bytes_for(1280, 720), 0x0480_0000); // 72 MiB
        assert_eq!(ui_pool_bytes_for_layout((5160, 2160), (3440, 1440)), 128 << 20);
        assert_eq!(ui_pool_bytes_for_layout((3840, 2160), (3440, 1440)), 106 << 20);
        assert_eq!(ui_pool_bytes_for_layout((7680, 2160), (5120, 1440)), 188 << 20);
        assert_eq!(ui_pool_bytes_for_layout((3840, 2160), (5120, 1440)), 124 << 20);
    }
}

/// The write-combined heap's size given to the title in place of the
/// console's: the most its allocator's u32 offsets hold, on the heap's
/// 2 MiB pages.
const WC_HEAP: u64 = 0xF000_0000;
/// The alias pool's pages given to the title in place of the console's
/// (3 GiB): the title turns the count into bytes in 32 bits. 2 GiB was too
/// few at native 3840x2160 with every quality row at its most: the title's
/// own capacity check (its break at +0x2473e88) asked for 2406 MiB on an
/// RTX 5090 and stopped every start. The pool is a reserved section that is
/// committed only where the title places targets, so a larger one costs no
/// memory until it is used; 0x8000 already set bit 31 of the byte count, so
/// the title's compares there are unsigned and 0xC000 adds no new case.
const ALIAS_PAGES: u32 = 0xC000;

/// `xmem_extheap_alloc_vfn` and `xmem_extheap_free_vfn` as they were.
static WC_HEAP_ALLOC: AtomicUsize = AtomicUsize::new(0);
static WC_HEAP_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `xmem_extheap_alloc_vfn(allocator, size, align)`: the
/// function as it was, then the pages of what it handed out are committed
/// if the allocator is the write-combined heap's (`darner_gpu::wcdemand`).
extern "system" fn wc_heap_alloc(allocator: u64, size: u64, align: u64) -> u64 {
    // SAFETY: the function as it was, with its arguments.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(WC_HEAP_ALLOC.load(Ordering::Acquire)) };
    let at = original(allocator, size, align);
    darner_hle::wcdemand::allocated(allocator as usize, at as usize, size as usize);
    at
}

/// In place of `xmem_extheap_free_vfn(allocator, address)`: the pages only
/// this allocation holds are given back, then the function as it was.
extern "system" fn wc_heap_free(allocator: u64, at: u64) -> u64 {
    darner_hle::wcdemand::freeing(allocator as usize, at as usize);
    // SAFETY: the function as it was, with its arguments; its `rax` is passed back.
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(WC_HEAP_FREE.load(Ordering::Acquire)) };
    original(allocator, at)
}

/// Gives the title's write-combined heap and its alias pool room past the
/// console's (`darner_game::hooks::Capacities`), in the image at `base`,
/// if it is a build we have them for. Both are sized for the console's
/// memory, by the model the title sees, and the title stops at a break
/// when its render targets do not fit: at the render sizes and quality
/// options this host is given they do not (the pool's placer wanted 811
/// and 1293 MiB of its 710; the heap had no range for a target of the
/// output's size). Here neither size is memory: the heap is a reservation
/// committed as the title allocates from it (`darner_gpu::wcdemand`), and
/// the pool's pages are a section never committed, its targets and buffers
/// on the card only (`darner_gpu::regions`).
///
/// The pool's page numbers lie in a table in the image with room for 1 GiB
/// of pages, so the table moves to memory of ours near the image and the
/// four instructions that address it are aimed there; without that the
/// pool keeps the console's size. Call before the title runs.
pub fn capacities(blake3_hex: &str, base: usize) {
    let Some(c) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.capacities.as_ref()) else {
        tracing::warn!("hook: none for this build (capacities): the write-combined heap and the alias pool are the console's");
        return;
    };
    darner_hle::title_wc_heap(base + c.wc_heap_allocator);
    // The heap committed as it is used: both entries hooked, or the heap
    // stays the title's own commit (at the size patched below).
    let entries = [
        ("xmem_extheap_alloc_vfn", c.wc_heap_alloc, wc_heap_alloc as *const () as usize, &WC_HEAP_ALLOC),
        ("xmem_extheap_free_vfn", c.wc_heap_free, wc_heap_free as *const () as usize, &WC_HEAP_FREE),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = entries
        .iter()
        .find(|(_, f, ..)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    match differs {
        Some((name, f, ..)) => tracing::warn!("hook: {name} at title+{:#x} is not the code the table names", f.rva),
        None => {
            // SAFETY: the table is for this exact image (its hash), mapped at `base`, its
            // entries compared above, and no title code runs yet. The alloc's detour goes
            // first: alone it commits pages that are committed already.
            let placed = entries.iter().all(|&(name, f, hook, original)| {
                match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                        false
                    }
                }
            });
            if placed {
                darner_hle::wcdemand::arm(base + c.wc_heap_allocator);
                tracing::debug!("hook: write-combined heap reserved, committed as the title allocates from it");
            }
        }
    }
    // SAFETY (every patch below): the table is for this exact image (its
    // hash), mapped at `base`; each patch replaces bytes it compares
    // first with as many, and no title code runs yet.
    let heap = c
        .wc_heap
        .iter()
        .filter(|&&(rva, size)| match unsafe {
            darner_loader::patch(base + rva, &size.to_le_bytes(), &WC_HEAP.to_le_bytes())
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("hook: write-combined heap size at title+{rva:#x} not patched: {e}");
                false
            }
        })
        .count();
    tracing::debug!(
        "hook: write-combined heap of {WC_HEAP:#x} bytes in {heap} of {} rows of the title's sizes",
        c.wc_heap.len()
    );

    let table = match darner_loader::near_data(base + c.alias_page_table, ALIAS_PAGES as usize * 8) {
        Ok(table) => table,
        Err(e) => {
            tracing::warn!("hook: alias pool not enlarged: {e}");
            return;
        }
    };
    // An instruction that addresses the table, aimed at `to`.
    let lea = |rva: usize, head: [u8; 3], to: usize| -> Option<[u8; 7]> {
        let disp = i32::try_from(to as i64 - (base + rva + 7) as i64).ok()?;
        let mut code = [0u8; 7];
        code[..3].copy_from_slice(&head);
        code[3..].copy_from_slice(&disp.to_le_bytes());
        Some(code)
    };
    let image = base + c.alias_page_table;
    let mut moved = 0;
    for &(rva, head) in &c.alias_page_table_uses {
        let done = match (lea(rva, head, image), lea(rva, head, table)) {
            (Some(old), Some(new)) => unsafe { darner_loader::patch(base + rva, &old, &new) }.map_err(|e| e.to_string()),
            _ => Err("the table of ours is out of reach".to_owned()),
        };
        if let Err(e) = done {
            tracing::warn!("hook: alias pool not enlarged: its page table's use at title+{rva:#x}: {e}");
            break;
        }
        moved += 1;
    }
    if moved < c.alias_page_table_uses.len() {
        // All four or none: the page allocation fills the table the placer reads.
        for &(rva, head) in &c.alias_page_table_uses[..moved] {
            if let (Some(old), Some(new)) = (lea(rva, head, image), lea(rva, head, table)) {
                // SAFETY: as above; the bytes written a moment ago.
                let _ = unsafe { darner_loader::patch(base + rva, &new, &old) };
            }
        }
        return;
    }
    let pages = c
        .alias_pages
        .iter()
        .filter(|&&(rva, opcode, count)| {
            let code = |n: u32| {
                let mut code = [opcode; 5];
                code[1..].copy_from_slice(&n.to_le_bytes());
                code
            };
            match unsafe { darner_loader::patch(base + rva, &code(count), &code(ALIAS_PAGES)) } {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("hook: alias pool page count at title+{rva:#x} not patched: {e}");
                    false
                }
            }
        })
        .count();
    if pages > 0 {
        darner_hle::alias_pool_pages(ALIAS_PAGES as usize);
    }
    tracing::debug!(
        "hook: alias pool of {ALIAS_PAGES:#x} pages ({} MiB) in {pages} of {} console models' counts, its page table moved to {table:#x}",
        ALIAS_PAGES as usize >> 4,
        c.alias_pages.len()
    );
}

/// `sub_140BC0380(this, size, slot)` as it was.
static SLOT_ENSURE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The allocator's recursive critical section, as the image has it: the
/// object, the lock and the unlock.
static ALLOCATOR_LOCK_OBJECT: AtomicUsize = AtomicUsize::new(0);
static ALLOCATOR_LOCK: AtomicUsize = AtomicUsize::new(0);
static ALLOCATOR_UNLOCK: AtomicUsize = AtomicUsize::new(0);
/// The allocator's capacity, watermark and two list heads, and whether the
/// one-shot log of them has run.
static RANGE_GLOBALS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static RANGE_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The slot ensure's arguments and result, and the lock's one argument.
type SlotEnsureFn = unsafe extern "system" fn(usize, u32, usize) -> usize;
type LockFn = unsafe extern "system" fn(usize);

/// Says once what the allocator's globals hold: the node array's capacity,
/// the free-range watermark and the two reserved list heads, and whether the
/// heads are the init's adjacent top pair (values `capacity-2`/`capacity-1`,
/// one apart, as the init at `+0x5BA9270` sets them — the globals themselves
/// sit two bytes apart, `0x908f030`/`0x908f032`). That is what makes the
/// free-node patch's `jbe` exactly the out-of-range half rather than a
/// guess (issue #395, S2 §2.2).
fn range_geometry_once() {
    if RANGE_LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: the title's four globals in its mapped image, read as the title
    // writes them (a u32 and three u16); this is a diagnostic of values the
    // allocator keeps for the run.
    let (capacity, watermark, head_a, head_b) = unsafe {
        (
            (RANGE_GLOBALS[0].load(Ordering::Relaxed) as *const u32).read_volatile(),
            (RANGE_GLOBALS[1].load(Ordering::Relaxed) as *const u16).read_volatile(),
            (RANGE_GLOBALS[2].load(Ordering::Relaxed) as *const u16).read_volatile(),
            (RANGE_GLOBALS[3].load(Ordering::Relaxed) as *const u16).read_volatile(),
        )
    };
    tracing::info!(
        capacity,
        watermark,
        head_a,
        head_b,
        "hook: range allocator's nodes, watermark, heads (heads adjacent, capacity-2/capacity-1: {})",
        head_a.wrapping_add(1) == head_b
    );
}

/// In place of `sub_140BC0380`: the slot's A and B sizes are read, the four
/// free/alloc helpers are called and the tail call runs as one step under the
/// allocator's own lock, so two workers cannot both pass the size test on one
/// slot and overwrite a live node (issue #395: a list cycle a walker spins on,
/// or a dangling -1 link whose merge writes 20 bytes times 0xFFFFFFFF past the
/// array). The helpers take the same object and it is recursive (the lock at
/// `+0x4B40` counts its owner's re-entries), so their own lock/unlock nest.
unsafe extern "system" fn slot_ensure_locked(this: usize, size: u32, slot: usize) -> usize {
    // SAFETY: all three are stored before the detour is placed and never change.
    let (lock, unlock, original) = unsafe {
        (
            std::mem::transmute::<usize, LockFn>(ALLOCATOR_LOCK.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, LockFn>(ALLOCATOR_UNLOCK.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, SlotEnsureFn>(SLOT_ENSURE_ORIGINAL.load(Ordering::Acquire)),
        )
    };
    let object = ALLOCATOR_LOCK_OBJECT.load(Ordering::Relaxed);
    range_geometry_once();
    // SAFETY: the allocator's own object and entry points, and the body as it
    // was with its own arguments.
    unsafe {
        lock(object);
        let out = original(this, size, slot);
        unlock(object);
        out
    }
}

/// Wraps the title's 16-bit range allocator's slot ensure in the allocator's
/// own lock and makes its free-node check reject the -1 link, in the image at
/// `base`, if it is a build we have them for
/// (`darner_game::hooks::RangeAllocator`). Without the first, two workers can
/// both pass the slot size test and overwrite a live node: the free lists take
/// a cycle (a walker spins for good) or a link becomes -1 (the merge scales it
/// by the node's 20 bytes and writes far outside the array). Without the
/// second, `is_free_node(-1)` is true and the "mint a node" path hands -1 to
/// that merge. Call before the title runs.
///
/// Ported from an earlier fork's range allocator
/// (upstream PR #466, by vMohammad24, GPL-3.0-or-later; ported 2026-12-06):
/// the same two fixes at the same three RVAs, with `darner_loader::detour`
/// building the relay, the copy of the displaced prologue and the jump back,
/// so no page is written executable and writable at once and no hand-written
/// trampoline is needed.
pub fn range_allocator(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "#395's hang and its -1 crash are not fixed";
    let Some(r) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.range_allocator.as_ref()) else {
        tracing::warn!("hook: none for this build (range allocator): {WITHOUT}");
        return;
    };
    for (slot, rva) in RANGE_GLOBALS.iter().zip([r.capacity, r.watermark, r.head_a, r.head_b]) {
        slot.store(base + rva, Ordering::Relaxed);
    }
    ALLOCATOR_LOCK_OBJECT.store(base + r.lock_object, Ordering::Relaxed);
    ALLOCATOR_LOCK.store(base + r.lock, Ordering::Relaxed);
    ALLOCATOR_UNLOCK.store(base + r.unlock, Ordering::Relaxed);
    let f = &r.slot_ensure;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`;
    // the entry bytes are whole instructions with no rip-relative operand and
    // no branch into them, and no title code runs yet.
    match unsafe {
        darner_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            slot_ensure_locked as *const () as usize,
            &SLOT_ENSURE_ORIGINAL,
        )
    } {
        Ok(()) => tracing::info!(
            site = format_args!("{:#x}", f.rva),
            "hook: range allocator's slot ensure runs under the allocator's lock (the race between workers is gone)"
        ),
        Err(e) => tracing::warn!(
            "hook: range allocator's slot ensure at title+{:#x} not placed: {e}; {WITHOUT}",
            f.rva
        ),
    }
    let p = &r.is_free_node_head;
    // SAFETY: as above; the patch replaces bytes it compares first with as many.
    match unsafe { darner_loader::patch(base + p.rva, p.old, p.new) } {
        Ok(()) => tracing::info!(
            site = format_args!("{:#x}", p.rva),
            "hook: range allocator's free-node check rejects the -1 link (the merge's wild write is unreachable from there)"
        ),
        Err(e) => tracing::warn!(
            "hook: range allocator's free-node check at title+{:#x} not patched: {e}; {WITHOUT}",
            p.rva
        ),
    }
}

#[cfg(test)]
mod range_allocator_tests {
    use super::RETAIL_BUILD;

    fn range_allocator() -> darner_game::hooks::RangeAllocator {
        darner_game::hooks::hooks(RETAIL_BUILD).and_then(|h| h.range_allocator).expect("the build's entry")
    }

    /// The free-node patch changes one byte of the check, `je` to `jbe`: same
    /// length, same target, so the free set only ever narrows (issue #395).
    #[test]
    fn the_free_node_check_rejects_the_negative_index() {
        let p = range_allocator().is_free_node_head;
        assert_eq!(p.old.len(), p.new.len());
        assert_eq!(p.old[7], 0x74, "je short");
        assert_eq!(p.new[7], 0x76, "jbe short");
        assert_eq!(&p.old[..7], &p.new[..7], "the compare is as it was");
        assert_eq!(p.old[8], p.new[8], "the same target");
        assert_eq!(p.old.iter().zip(p.new).filter(|(old, new)| old != new).count(), 1);
    }

    /// The slot ensure's prologue is whole instructions that fit a detour's
    /// displacement (5 to 19 bytes) and hold no RIP-relative operand, so the
    /// detour can move it to its copy (`darner_loader::detour`).
    #[test]
    fn the_slot_ensure_prologue_fits_a_detour() {
        let f = range_allocator().slot_ensure;
        assert_eq!(f.entry.len(), 15);
        assert!((5..=19).contains(&f.entry.len()));
        assert!(f.rip_relative.is_empty());
    }

    /// The allocator's globals sit where the init reads and writes them: the
    /// capacity's dword, then the watermark and the two heads as u16s. The
    /// globals sit two bytes apart (`+0x14`/`+0x16` from the capacity's
    /// RVA); their VALUES are `capacity-2`/`capacity-1`, adjacent, which is
    /// what `jbe` relies on.
    #[test]
    fn the_allocator_geometry_is_the_one_the_init_sets() {
        let r = range_allocator();
        assert_eq!(r.watermark, r.capacity + 0x12);
        assert_eq!(r.head_a, r.capacity + 0x14);
        assert_eq!(r.head_b, r.capacity + 0x16);
        assert_eq!(r.head_b - r.head_a, 2);
    }
}

/// The title's functions as they were, for the detours below, and where
/// its globals for the pager's windows are.
static RELEASE: AtomicUsize = AtomicUsize::new(0);
static RELEASE_MAP: AtomicUsize = AtomicUsize::new(0);
static VERTEX_FILLS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static WINDOW_GLOBALS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// The pager's windows as the title's globals hold them now.
fn pager_windows() -> darner_hle::streamed::Windows {
    // SAFETY: the title's globals, eight bytes each, in its mapped image
    // (their addresses were stored before any detour could run).
    let read = |i: usize| unsafe { (WINDOW_GLOBALS[i].load(Ordering::Relaxed) as *const usize).read_volatile() };
    darner_hle::streamed::Windows { cpu: read(0), size: read(1), gpu: read(2) }
}

/// The physical chunks of a resource map as the title lays it out: counts
/// of virtual and physical chunks at +0 and +1, chunks of 24 bytes
/// `{source, destination, size}` from +16, the physical ones after the
/// virtual ones; (destination, size) of each.
///
/// # Safety
/// `map` is a resource map the title passed to one of its functions, alive
/// for the call.
unsafe fn physical_chunks(map: *const u8) -> Vec<(usize, usize)> {
    // SAFETY: by the contract, the header and the chunks it counts.
    unsafe {
        let (virtuals, physicals) = (usize::from(map.read()), usize::from(map.add(1).read()));
        (virtuals..virtuals + physicals)
            .map(|i| {
                let chunk = map.add(16 + 24 * i).cast::<u64>();
                (chunk.add(1).read_unaligned() as usize, chunk.add(2).read_unaligned() as usize)
            })
            .collect()
    }
}

/// In place of `xmem_pager_writeback_ranges_if_unaliased_q(map)`, with the
/// layer's allocator in the pager's place (`darner_gpu::pager`): the map's
/// physical chunks are final. The title's function does nothing else on a
/// console with a GPU, and with the pager's windows one it writes the
/// chunks' cache lines back, which is the console's concern and not the
/// host's. It has no result (what it leaves in the register is the window's
/// address or its loop's counter).
extern "system" fn chunks_placed(map: *const u8) {
    // SAFETY: the map the title passed, alive for this call.
    let chunks = unsafe { physical_chunks(map) };
    darner_hle::streamed::placed(pager_windows(), &chunks);
}

/// In place of `xmem_stream_free_single_chunk_q(address, size,
/// is_physical)`: a physical chunk stops being final, then the function
/// gives it back (from then on it can be handed out again).
extern "system" fn chunk_released(address: u64, size: u64, is_physical: u64) -> u64 {
    // SAFETY: as above, three arguments.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(RELEASE.load(Ordering::Acquire)) };
    // A byte, in the low byte of its register.
    if is_physical & 0xff != 0 {
        darner_hle::streamed::released(
            pager_windows(),
            address as usize,
            size as usize,
            darner_hle::streamed::Release::Chunk,
        );
    }
    original(address, size, is_physical)
}

/// In place of `xmem_resource_map_release_q(manager, map)`: the map's
/// physical chunks that go back other than through
/// `xmem_stream_free_single_chunk_q` (under 0x801 bytes, to the tiny slab;
/// all of a map with a page count at +2) stop being final, then the
/// function releases the map.
extern "system" fn map_released(manager: usize, map: *const u8) -> u64 {
    // SAFETY: as above, two arguments.
    let original: extern "system" fn(usize, *const u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE_MAP.load(Ordering::Acquire)) };
    // SAFETY: the map the title passed, alive for this call.
    let (whole, chunks) = unsafe { (map.add(2).cast::<u16>().read_unaligned() != 0, physical_chunks(map)) };
    let windows = pager_windows();
    for (address, size) in chunks {
        if address != 0 && (whole || size < 0x801) {
            darner_hle::streamed::released(windows, address, size, darner_hle::streamed::Release::InMap);
        }
    }
    original(manager, map)
}

/// In place of one of the three functions that write the vertices of a
/// vertex-buffer editor copy (`fn(owner, ...)`): the function itself, then
/// the bytes of the vertex buffer of the copy the owner now shows are final
/// (`darner_gpu::streamed::filled`). The buffer has no resource of the API
/// (bind 9: `gbuf_wants_d3d_resource` is false), so its range is read from
/// the title's buffer object.
fn vertex_copy_filled<const N: usize>(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; it takes at most four integer
    // arguments and its `rax` is passed back as it comes.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(VERTEX_FILLS[N].load(Ordering::Acquire)) };
    let result = original(owner, b, c, d);
    // SAFETY: the owner the title passed, alive for this call: its current
    // copy at +32 (null if none was made), the copy's vertex buffer object
    // at +32 (null if its creation failed), which the copy keeps alive.
    let (memory, len) = unsafe {
        let copy = (owner as *const u8).add(32).cast::<usize>().read_unaligned();
        let buffer = if copy == 0 { 0 } else { (copy as *const u8).add(32).cast::<usize>().read_unaligned() };
        if buffer == 0 {
            (0, 0)
        } else {
            let buffer = resource_at(buffer as *const u8);
            (buffer.memory, buffer.len)
        }
    };
    darner_hle::streamed::filled(pager_windows(), memory, len);
    result
}

extern "system" fn vertex_copy_filled_0(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<0>(owner, b, c, d)
}

extern "system" fn vertex_copy_filled_1(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<1>(owner, b, c, d)
}

extern "system" fn vertex_copy_filled_2(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<2>(owner, b, c, d)
}

/// Detours the streaming pager's placement and releases of chunks in the
/// image at `base`, if it is a build we have them for: what they say makes
/// physical chunks final for the host copies (`darner_gpu::streamed`).
/// Call before the title runs.
pub fn streamed_final(blake3_hex: &str, base: usize) {
    let Some(chunks) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.streamed) else {
        tracing::warn!("hook: none for this build (streamed chunks): no streamed chunk is final");
        return;
    };
    for (slot, rva) in WINDOW_GLOBALS.iter().zip([chunks.window_a, chunks.window_size, chunks.window_b]) {
        slot.store(base + rva, Ordering::Relaxed);
    }
    // The vertex copies' fills: without them a vertex copy's piece keeps
    // the bytes it had when it was made (`darner_gpu::pieces::filled`).
    let fills = [
        ("gbuf_vertex_copy_fill_q", vertex_copy_filled_0 as *const () as usize),
        ("gbuf_vertex_copy_fill_from_editor_q", vertex_copy_filled_1 as *const () as usize),
        ("gbuf_vertex_copy_fill_b_q", vertex_copy_filled_2 as *const () as usize),
    ];
    for (((name, hook), f), original) in fills.into_iter().zip(&chunks.vertex_copy_fills).zip(&VERTEX_FILLS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => tracing::warn!(
                "hook: {name} at title+{:#x} not placed: {e}; vertex copies it fills keep the bytes \
                 they were made with (streamed chunks)",
                f.rva
            ),
        }
    }
    // The releases first: a placement detoured without them would leave
    // ranges final after their release.
    let detours = [
        ("xmem_stream_free_single_chunk_q", &chunks.release, chunk_released as *const () as usize, &RELEASE),
        ("xmem_resource_map_release_q", &chunks.release_map, map_released as *const () as usize, &RELEASE_MAP),
    ];
    for (name, f, hook, original) in detours {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; no streamed chunk is final \
                     (streamed chunks)",
                    f.rva
                );
                return;
            }
        }
    }
    let f = &chunks.place;
    // SAFETY: as above; the function is replaced for good (its entry is
    // compared first).
    match unsafe { darner_loader::replace(base + f.rva, f.entry, chunks_placed as *const () as usize) } {
        Ok(()) => tracing::debug!(
            "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} replaced (streamed chunks)",
            f.rva
        ),
        Err(e) => {
            tracing::warn!(
                "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} not replaced: {e}; no \
                 streamed chunk is final (streamed chunks)",
                f.rva
            );
            return;
        }
    }
}

/// Where the title keeps what the replacements of its pager read: the
/// windows' bases and size, the prereserved window and its size (offsets
/// resolved to addresses), and the functions the readback's destination
/// calls.
static PAGER_GLOBALS: std::sync::OnceLock<PagerGlobals> = std::sync::OnceLock::new();

struct PagerGlobals {
    window_a: usize,
    window_size: usize,
    window_b: usize,
    prereserved: usize,
    prereserved_size: usize,
    readback: darner_game::hooks::ReadbackCalls,
    base: usize,
}

fn pager_globals() -> &'static PagerGlobals {
    PAGER_GLOBALS.get().expect("set before the replacements are placed")
}

/// In place of `xmem_pager_init(window_size, pool_size)`: the arena of the
/// layer's allocator, of the window's size (the prereserved window's, which
/// overrides the argument as in the title's code), in the title's window's
/// address range (XMem flags 0x21: from 4 GiB to 2^40), published as both
/// windows; no pool, no pool view, no queue. Beside it, by the same call,
/// the range of the pieces' addresses (`darner_gpu::pieces`), of the
/// same size: reserved, never backed. 0 if the windows are set already, or
/// the arena cannot be reserved (said).
extern "system" fn pager_init(window_size: u64, _pool_size: u64) -> u64 {
    let g = pager_globals();
    // SAFETY: the title's globals, eight bytes each, in its mapped image.
    let read = |at: usize| unsafe { (at as *const u64).read_volatile() };
    if read(g.window_a) != 0 {
        return 0;
    }
    let (pre, pre_size) = (read(g.prereserved), read(g.prereserved_size));
    let size = if pre != 0 && pre_size != 0 { pre_size } else { window_size } as usize;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_READWRITE: u32 = 4;
    let arena =
        darner_hle::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if arena.is_null() {
        darner_hle::pager::not_reserved(size);
        return 0;
    }
    darner_hle::pager::open(arena as usize, size);
    let pieces =
        darner_hle::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if pieces.is_null() {
        darner_hle::pieces::not_reserved(size);
    } else {
        darner_hle::pieces::open(pieces as usize, size);
    }
    // SAFETY: the title's globals, as above; no title thread reads them
    // before the init returns.
    unsafe {
        (g.window_size as *mut u64).write_volatile(size as u64);
        (g.window_b as *mut u64).write_volatile(arena as u64);
        (g.window_a as *mut u64).write_volatile(arena as u64);
    }
    1
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`.
extern "system" fn pager_alloc_map(_cmds: usize, map: *mut u8) -> u64 {
    // SAFETY: the title's resource map, alive for the call.
    u64::from(unsafe { darner_hle::pager::alloc_map(map) })
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`.
extern "system" fn pager_free_map(_cmds: usize, map: *mut u8) {
    // SAFETY: as above.
    unsafe { darner_hle::pager::free_map(map) }
}

/// In place of `xmem_pager_span_encode(address, size)`: no span of pool
/// pages, so every read names its destination by address.
extern "system" fn pager_span_encode(_address: u64, _size: u64) -> u64 {
    0
}

/// In place of `xmem_readback_item_alloc_dest_q(item)` (0x1409799E0, read
/// in its disassembly): it sizes the item and says where the CPU reads the
/// texture, as the title's does with three differences. The copy into a
/// block of the general heap is made whenever `tex_readback_copy_wanted_q`
/// says so (the title's test that window A is not window B is gone: the
/// card's memory is apart from the processor's here, always); the
/// texture's address is taken as it is (the title moves one in window B
/// into window A; the allocator's arena is both windows); and an item over
/// a texture the card writes reads a block of the layer's (below).
///
/// The item (`rage_tex_readback_item`): +8 its descriptor (width +8, height
/// +0xA, depth +0xC, dimension +0xE, format +0xF), +0x18 the CPU's source,
/// +0x24 the size, +0x30 the texture, +0x38 the getter, +0x40 the mip
/// (eight bytes copied), +0x48 the kind, +0x50 the copy's destination,
/// +0x58 the row pitch. The texture (`rage_gpu_resource`): +8 the count,
/// +0xC the stride (low 12 bits), +0xE the bind flags, +0x10 the memory
/// flags, +0x18 the memory, +0x20 the resource, +0x30 the attribute list,
/// +0x38 its descriptor, whose byte +0xC (+0x44) holds the flags.
extern "system" fn readback_dest(item: *mut u8) -> u64 {
    let g = pager_globals();
    let calls = &g.readback;
    let at = |rva: usize| g.base + rva;
    // SAFETY: the title's functions at their offsets in this build, with
    // the signatures read in their disassembly.
    let (substitute, blocks, bits, getter, set_getter, copy_wanted, new16, plain_size) = unsafe {
        (
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.substitute)),
            std::mem::transmute::<usize, extern "system" fn(u32, u32, u32) -> u32>(at(calls.blocks)),
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.bits)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> usize>(at(calls.getter)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8, usize)>(at(calls.set_getter)),
            std::mem::transmute::<usize, extern "system" fn(usize, u8) -> u64>(at(calls.copy_wanted)),
            std::mem::transmute::<usize, extern "system" fn(u64) -> u64>(at(calls.new16)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> u32>(at(calls.plain_size)),
        )
    };
    // SAFETY: the item the title passed and its texture, alive for the call,
    // at the offsets above.
    unsafe {
        let mut format = u32::from(item.add(0xF).read());
        if (format <= 0x37 && (0x0080_0100_0010_0000u64 >> format) & 1 != 0) || format == 0x76 {
            format = substitute(format);
            item.add(0xF).write(format as u8);
        }
        let texture = item.add(0x30).cast::<*mut u8>().read_unaligned();
        // Block-compressed formats (BC1 to BC5, BC6H and BC7, and 121 to 124):
        // a row of blocks is four rows of pixels.
        let bc = (format.wrapping_sub(0x46) as u8) < 0xF
            || (format.wrapping_sub(0x5E) as u8) < 6
            || (format.wrapping_sub(0x79) as u8) < 4;
        let shift = u32::from(bc) * 2;
        let width = blocks(u32::from(item.add(8).cast::<u16>().read_unaligned()), format, 0);
        let height = blocks(u32::from(item.add(0xA).cast::<u16>().read_unaligned()), format, 0);
        // Bits times width, in bytes (per row of blocks for a compressed
        // format), on 256 bytes, at least 256.
        let row = (bits(format).wrapping_mul(width) >> ((shift ^ 3) & 31)).wrapping_add(0xFF) & 0xFFFF_FF00;
        let pitch = if row >= 0x101 { row } else { 0x100 };
        item.add(0x58).cast::<u32>().write_unaligned(pitch);
        let depth =
            if item.add(0xE).read() == 3 { u32::from(item.add(0xC).cast::<u16>().read_unaligned()) } else { 1 };
        item.add(0x24).cast::<u32>().write_unaligned(depth.wrapping_mul(height).wrapping_mul(pitch >> shift));
        item.add(0x50).cast::<u64>().write_unaligned(0);
        // A texture the card writes: the console's reader read its memory
        // in place, through a layout of the texture's. Here the item reads
        // a block of the layer's holding the item's level, rows in order at
        // the item's pitch (`crate::copyback::item_block`), through the
        // layout of the item's description (its level the first) in the
        // plain layout: swizzle mode (byte 8) 0 and flags byte 0xC without
        // 0x10, which would force a tiled mode (`tex_desc_to_d3d_desc`).
        let resource = texture.add(0x20).cast::<usize>().read_unaligned();
        if crate::copyback::card_written(resource) {
            let mut block = [0u64; 4];
            let b = block.as_mut_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(item.add(8).cast_const(), b, 14);
            b.add(8).write(0);
            b.add(0xC).write(b.add(0xC).read() & !0x10);
            b.add(0xE).write(texture.add(0x10).read() & 3);
            b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
            b.add(0x1C).write(item.add(0x48).read());
            let layout = getter(b);
            set_getter(item, layout);
            return crate::copyback::item_block(item as usize, resource, layout);
        }
        // The getter's block: the texture's descriptor (its first 14
        // bytes), the memory flags' low two bits, the item's mip (eight
        // bytes), the bind flags, the kind. The title leaves byte 15 and
        // the last three as its stack held them; here they are 0.
        let mut block = [0u64; 4];
        let b = block.as_mut_ptr().cast::<u8>();
        b.cast::<u64>().write_unaligned(texture.add(0x38).cast::<u64>().read_unaligned());
        b.add(6).cast::<u64>().write_unaligned(texture.add(0x3E).cast::<u64>().read_unaligned());
        b.add(0xE).write(texture.add(0x10).read() & 3);
        b.add(0x10).cast::<u64>().write_unaligned(item.add(0x40).cast::<u64>().read_unaligned());
        b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
        b.add(0x1C).write(item.add(0x48).read());
        set_getter(item, getter(b));
        let mut memory = texture.add(0x18).cast::<u64>().read_unaligned();
        if memory == 0 {
            // The resource's GPU address (its vtable's +88).
            let resource = texture.add(0x20).cast::<*mut usize>().read_unaligned();
            let vtable = resource.read() as *const usize;
            let gpu_address: extern "system" fn(*mut usize) -> u64 = std::mem::transmute(vtable.add(11).read());
            memory = gpu_address(resource);
        }
        let bytes = u32::from(texture.add(0xC).cast::<u16>().read_unaligned() & 0xFFF)
            .wrapping_mul(texture.add(8).cast::<u32>().read_unaligned());
        if copy_wanted(texture.add(0x30).cast::<usize>().read_unaligned(), texture.add(0x44).read()) != 0 {
            memory = new16(u64::from(bytes));
            item.add(0x50).cast::<u64>().write_unaligned(memory);
        }
        item.add(0x18).cast::<u64>().write_unaligned(memory);
        let size = if bytes != 0 { bytes } else { plain_size(item.add(8)) };
        item.add(0x24).cast::<u32>().write_unaligned(size);
        u64::from(size)
    }
}

/// Replaces the streaming pager's entry points in the image at `base` with
/// the layer's allocator (`darner_gpu::pager`). All or none: every entry
/// is compared before the first is written. The layer serves streamed
/// memory only through the allocator, so a build with no table, or an
/// image whose entries are not the code the table names, is an error that
/// stops the run. Call before the title runs, and before
/// [`streamed_final`], which follows it.
/// `budget`: the pool budget the launch asked for in the title's place, in
/// bytes (`darner_gpu::pager`, `lower_budget`).
pub fn stream_pager(blake3_hex: &str, base: usize, budget: Option<u64>) -> Result<(), String> {
    let Some(p) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_pager) else {
        return Err("no table of the streaming pager's entry points for this build (stream pager): the layer serves \
                    streamed memory only through its allocator in the pager's place"
            .into());
    };
    let replacements = [
        ("xmem_pager_init", p.init, pager_init as *const () as usize),
        ("xmem_pager_alloc_resource_map", p.alloc_map, pager_alloc_map as *const () as usize),
        ("xmem_pager_free_resource_map", p.free_map, pager_free_map as *const () as usize),
        ("xmem_pager_span_encode", p.span_encode, pager_span_encode as *const () as usize),
        ("xmem_readback_item_alloc_dest_q", p.readback_dest, readback_dest as *const () as usize),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = replacements
        .iter()
        .find(|(_, f, _)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f, _)) = differs {
        return Err(format!(
            "{name} at title+{:#x} is not the code the table names (stream pager): the layer serves streamed memory \
             only through its allocator in the pager's place",
            f.rva
        ));
    }
    let _ = PAGER_GLOBALS.set(PagerGlobals {
        window_a: base + p.window_a,
        window_size: base + p.window_size,
        window_b: base + p.window_b,
        prereserved: base + p.prereserved,
        prereserved_size: base + p.prereserved_size,
        readback: p.readback_calls,
        base,
    });
    darner_hle::pager::install(
        darner_hle::pager::Title {
            lock: base + p.lock,
            lock_fn: base + p.lock_fn,
            unlock_fn: base + p.unlock_fn,
            used: base + p.used,
            budget: base + p.budget,
            starved: base + p.starved,
            peak: base + p.peak,
            categories: base + p.categories,
        },
        darner_hle::modules::dstorage::destination_in_flight,
        budget,
    );
    for (name, f, hook) in replacements {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, its entries compared above, and no title code runs yet.
        match unsafe { darner_loader::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} replaced (stream pager)", f.rva),
            // With some replaced and not all, hand-outs and releases would
            // go to two allocators.
            Err(e) => panic!("{name} at title+{:#x} not replaced after its entry was compared: {e}; the pager would be \
                              half replaced", f.rva),
        }
    }
    Ok(())
}

/// The title's function that calls a render phase, as it was; the offset
/// of the phase's number in its record; and for each number the names of
/// its zone on the card's rows and of its zone on the recording thread.
static PHASE_INVOKE: AtomicUsize = AtomicUsize::new(0);
static PHASE_ID: AtomicUsize = AtomicUsize::new(0);
static PHASE_NAMES: std::sync::OnceLock<Vec<(&'static str, &'static str)>> = std::sync::OnceLock::new();

/// In place of the title's call of a render phase: the same call, with the
/// phase named to the layer for as long as it records
/// (`darner_hle::cardzones::title_records`), and a zone on this thread.
extern "system" fn phase_invoke(phase: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(PHASE_INVOKE.load(Ordering::Acquire)) };
    // SAFETY: the title's record of the phase, which it is about to read.
    let id = unsafe { ((phase + PHASE_ID.load(Ordering::Relaxed)) as *const u32).read_unaligned() };
    let names = PHASE_NAMES.get().and_then(|names| names.get(id as usize)).copied();
    let _zone = darner_tracy::Zone::named(names.map_or("title records a phase", |n| n.1));
    let before = darner_hle::cardzones::title_records(names.map(|n| n.0));
    let result = original(phase);
    darner_hle::cardzones::title_records(before);
    result
}

/// In a build that is a profiler's client: detours the title's call of a
/// render phase in the image at `base`, if it is a build we have it for,
/// so the zones of the card's time are grouped by the phase whose work
/// they are. Call before the title runs.
pub fn render_phases(blake3_hex: &str, base: usize) {
    if !darner_tracy::ON {
        return;
    }
    const WITHOUT: &str = "the zones of the card's time are not grouped by the title's phases";
    let Some(phases) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.render_phases) else {
        tracing::warn!("hook: none for this build (render phases): {WITHOUT}");
        return;
    };
    PHASE_ID.store(phases.id, Ordering::Relaxed);
    let _ = PHASE_NAMES.set(
        (0..256u32)
            .map(|id| -> (&'static str, &'static str) {
                let text = match phases.names.iter().find(|(n, _)| *n == id) {
                    Some((_, name)) => format!("phase {id}: {name}"),
                    None => format!("phase {id}"),
                };
                let recorded = format!("title records {text}");
                (Box::leak(text.into_boxed_str()), Box::leak(recorded.into_boxed_str()))
            })
            .collect(),
    );
    let f = phases.invoke;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, phase_invoke as *const () as usize, &PHASE_INVOKE) } {
        Ok(()) => tracing::debug!("hook: frame_render_phase_invoke at title+{:#x} (render phases)", f.rva),
        Err(e) => tracing::warn!("hook: frame_render_phase_invoke at title+{:#x} not placed: {e}; {WITHOUT} (render phases)", f.rva),
    }
}

/// `frame_render_phases_create` as it was.
static PHASES_CREATE: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_render_phases_create()`: the function, which ends
/// with the title's own wait for all its pipeline jobs, then the layer's
/// wait for the host pipelines of what it created
/// (`darner_gpu::pipeline`, `make::wait_until_all_made`).
extern "system" fn phases_created() -> u64 {
    // SAFETY: the function as it was; it takes no argument.
    let original: extern "system" fn() -> u64 = unsafe { std::mem::transmute(PHASES_CREATE.load(Ordering::Acquire)) };
    let result = original();
    darner_hle::modules::d3d12x::wait_until_all_made();
    result
}

/// Detours the routine that builds the title's render phases in the image
/// at `base`, if it is a build we have it for: the title then waits there
/// for the host pipelines too, and its world does not start before they
/// are made. Call before the title runs.
pub fn render_phases_create(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a first run's world starts while its pipelines are still being made";
    let Some(f) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.render_phases_create) else {
        tracing::warn!("hook: none for this build (frame_render_phases_create): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, phases_created as *const () as usize, &PHASES_CREATE) } {
        Ok(()) => {
            darner_hle::modules::d3d12x::render_phases_hooked();
            tracing::debug!("hook: frame_render_phases_create at title+{:#x} (held until every pipeline is made)", f.rva)
        }
        Err(e) => tracing::warn!("hook: frame_render_phases_create at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

/// `frame_game_state_ingame_tick_q` as it was.
static INGAME_TICK: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_game_state_ingame_tick_q(state)`: the function,
/// between the driver's sleep with the start of a frame's simulation and
/// that simulation's end (`darner_gpu::reflex`).
extern "system" fn ingame_ticking(state: usize) -> usize {
    // SAFETY: the function as it was; its caller passes the state alone.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(INGAME_TICK.load(Ordering::Acquire)) };
    darner_hle::reflex::tick_begin();
    let result = original(state);
    darner_hle::reflex::tick_end();
    result
}

/// `frame_post_frame_token` as it was.
static POST_FRAME_TOKEN: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_post_frame_token(token)`, which the render thread
/// calls as it begins a frame: the frame takes its number
/// (`darner_gpu::reflex`), a change of upscaler not yet taken asks for the
/// title's frame reset (`darner_gpu::dlss` `render_frame_begins`), then
/// the function, which posts the item the submit thread runs.
extern "system" fn frame_token_posting(token: u64) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(POST_FRAME_TOKEN.load(Ordering::Acquire)) };
    darner_hle::reflex::frame_posted(token);
    darner_hle::dlss::render_frame_begins();
    crate::hud_virtual::frame_begins();
    original(token)
}

/// Detours the title's in-game tick and its render thread's posting of a
/// frame's token item in the image at `base`, if it is a build we have them
/// for: the driver's low latency mode then decides when a frame's
/// simulation starts, the frame's number goes with it to its present, and
/// the render thread's frame begin is where the upscaler asks for a frame reset
/// (the third place, the frame heaps' flip, is a heap event's hook). Call
/// before the title runs.
pub fn reflex(blake3_hex: &str, base: usize) {
    let hooks = darner_game::hooks::hooks(blake3_hex);
    const NO_TICK: &str = "Reflex's markers have no simulation and its sleep is not called";
    const NO_POST: &str = "no present carries its tick's frame number, and a change of upscaler waits for the next start";
    let places = [
        ("frame_game_state_ingame_tick_q", hooks.and_then(|h| h.ingame_tick), ingame_ticking as *const () as usize, &INGAME_TICK, NO_TICK),
        ("frame_post_frame_token", hooks.and_then(|h| h.post_frame_token), frame_token_posting as *const () as usize, &POST_FRAME_TOKEN, NO_POST),
    ];
    for (name, function, replacement, original, without) in places {
        let Some(f) = function else {
            tracing::warn!("hook: none for this build ({name}): {without}");
            continue;
        };
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, replacement, original) } {
            Ok(()) => {
                tracing::debug!("hook: {name} at title+{:#x} (Reflex)", f.rva);
                if std::ptr::eq(original, &POST_FRAME_TOKEN) {
                    darner_hle::dlss::render_thread_hooked();
                }
            }
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {without}", f.rva),
        }
    }
}

/// The two functions that bind a global block's shared table, as they
/// were; where the title's byte per block is and how many blocks there are;
/// the lock one thread holds while a block's table is rewritten; first
/// binds that took the lock, and those of them that found another thread
/// holding it.
static GLOBAL_TABLE_BINDS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_WRITTEN: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GLOBAL_TABLE_COUNTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
thread_local! {
    /// This thread is inside a bind that holds the lock (a block's setter
    /// may bind another block).
    static GLOBAL_TABLE_INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// In place of `desc_global_table_bind_gfx_q(context, block)` and
/// `desc_global_table_bind_compute_q(context, block)`: the function, with
/// one thread at a time in it while the block's byte says its table is not
/// written this frame. The first thread rewrites the table and sets the
/// byte; the others wait, find the byte set and bind the address alone, so
/// no thread rewrites a table that another already records draws from
/// (`darner_game::hooks::GlobalTables`). A bind that finds the byte set
/// takes no lock: the byte is set after the last entry is written.
///
/// The title takes no lock here: two threads that find the byte clear both
/// rewrite the table, and a rewrite first writes the entry of the render
/// slot's state as the null view and then puts a view of a fresh copy
/// there. The console's card reads the entries when the lists run, after
/// every rewrite; the layer reads them as each draw is recorded
/// (`darner_gpu` `table_lists`), where a draw on one thread met another
/// thread's rewrite and read that entry as null for one frame.
fn global_table_bound<const N: usize>(context: u64, block: u64) -> u64 {
    // SAFETY: the function as it was, two integer arguments.
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(GLOBAL_TABLE_BINDS[N].load(Ordering::Acquire)) };
    let index = block as u32 as usize;
    let written = index < GLOBAL_TABLE_WRITTEN[1].load(Ordering::Relaxed)
        // SAFETY: the title's array of a byte per block, in its image.
        && unsafe { ((GLOBAL_TABLE_WRITTEN[0].load(Ordering::Relaxed) + index) as *const u8).read_volatile() } & 1 != 0;
    if written || GLOBAL_TABLE_INSIDE.get() {
        return original(context, block);
    }
    let held = match GLOBAL_TABLE_LOCK.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let waited = GLOBAL_TABLE_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
            if waited.is_power_of_two() {
                tracing::debug!(
                    "global tables: a frame's first bind found another thread in one {waited} times so far, of {} \
                     first binds",
                    GLOBAL_TABLE_COUNTS[0].load(Ordering::Relaxed) + 1
                );
            }
            GLOBAL_TABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
        }
    };
    GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    GLOBAL_TABLE_INSIDE.set(true);
    let result = original(context, block);
    GLOBAL_TABLE_INSIDE.set(false);
    drop(held);
    result
}

extern "system" fn global_table_bound_gfx(context: u64, block: u64) -> u64 {
    global_table_bound::<0>(context, block)
}

extern "system" fn global_table_bound_compute(context: u64, block: u64) -> u64 {
    global_table_bound::<1>(context, block)
}

/// Detours the two functions that bind a global block's shared table in
/// the image at `base`, if it is a build we have them for, so that one
/// thread rewrites a block's table in a frame and no other thread records
/// from it meanwhile. Call before the title runs.
pub fn global_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "threads that record may rewrite a shared table of views while another reads it";
    let Some(tables) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.global_tables) else {
        tracing::warn!("hook: none for this build (global tables): {WITHOUT}");
        return;
    };
    GLOBAL_TABLE_WRITTEN[0].store(base + tables.written, Ordering::Relaxed);
    GLOBAL_TABLE_WRITTEN[1].store(tables.blocks, Ordering::Relaxed);
    let binds = [
        ("desc_global_table_bind_gfx_q", global_table_bound_gfx as *const () as usize),
        ("desc_global_table_bind_compute_q", global_table_bound_compute as *const () as usize),
    ];
    for (((name, hook), f), original) in binds.into_iter().zip(&tables.binds).zip(&GLOBAL_TABLE_BINDS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (global tables)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {WITHOUT} (global tables)", f.rva),
        }
    }
}

/// The two fill functions as they were (graphics, async compute).
static TABLE_FILLS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// In place of a descriptor table fill `fn(binding block, layout, table)`:
/// the function fills the table, then the layer is told the table and its
/// layout, for the bind that follows on this thread
/// (`darner_gpu::tablefill`).
fn table_filled<const N: usize>(block: u64, layout: u64, table: u64) -> u64 {
    // SAFETY: the function as it was, three integer arguments; it returns
    // nothing, and `rax` is passed back as it comes.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(TABLE_FILLS[N].load(Ordering::Acquire)) };
    let result = original(block, layout, table);
    darner_hle::tablefill::filled(table, layout);
    result
}

extern "system" fn table_filled_gfx(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<0>(block, layout, table)
}

extern "system" fn table_filled_compute(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<1>(block, layout, table)
}

/// Detours the two functions that fill a transient descriptor table in the
/// image at `base`, and places the title's array of persistent tables, so
/// that the layer is told what each table a draw binds holds. Without them
/// (another build, or a detour not placed) no transient table is described
/// and every draw or dispatch that reads one is dropped: the layer has no
/// other way to a table's contents. Call before the title runs.
pub fn descriptor_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "every draw or dispatch that reads a transient descriptor table is dropped";
    let Some(tables) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.descriptor_tables) else {
        tracing::error!("hook: none for this build (descriptor table fills): {WITHOUT}");
        return;
    };
    darner_hle::tablefill::persistent_tables(
        base + tables.objects,
        tables.count,
        base + tables.made,
        tables.layout_at,
        tables.table_at,
    );
    let fills = [
        ("descriptor_table_fill", table_filled_gfx as *const () as usize),
        ("cctx_descriptor_table_fill_impl", table_filled_compute as *const () as usize),
    ];
    for (((name, hook), f), original) in fills.into_iter().zip(&tables.fills).zip(&TABLE_FILLS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (descriptor tables)", f.rva),
            Err(e) => tracing::error!("hook: {name} at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
        }
    }
}

/// The title's functions as they were, for the write-combined heap's
/// detours below.
#[cfg(feature = "diagnostics")]
static RING_LOCK: AtomicUsize = AtomicUsize::new(0);
static TEX_UNLOCK: AtomicUsize = AtomicUsize::new(0);
static RELEASE_PARTS: AtomicUsize = AtomicUsize::new(0);
static RING_FILL: AtomicUsize = AtomicUsize::new(0);
static BUFFER_RELEASE: AtomicUsize = AtomicUsize::new(0);
/// The functions that make rings whose members are taken, as they were.
static TAKEN_RINGS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
/// The functions that make rings whose members are buffer objects, as they
/// were.
static OBJECT_RINGS: [AtomicUsize; 1] = [const { AtomicUsize::new(0) }; 1];
/// The open-lock diagnostic's rings: where their globals are, and their
/// offsets in the image (their names).
#[cfg(feature = "diagnostics")]
static WATCHED_RINGS: [(AtomicUsize, AtomicUsize); 2] = [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 2];

/// A title buffer's fields the write-combined heap's events need, as
/// `darner_game::hooks::WcHeapWrites` lays them out, and its bind flags
/// (+0xE, two bytes) for the diagnostics.
///
/// # Safety
/// `resource` is a resource object the title passed to one of its
/// functions, alive for the call.
pub(crate) unsafe fn resource_at(resource: *const u8) -> darner_hle::wcheap::Resource {
    // SAFETY: by the contract, the object's header.
    unsafe {
        let count = resource.add(8).cast::<u32>().read_unaligned() as usize;
        let stride = (resource.add(0xC).cast::<u16>().read_unaligned() & 0xFFF) as usize;
        darner_hle::wcheap::Resource {
            mem_flags: resource.add(0x10).cast::<u16>().read_unaligned(),
            bind: resource.add(0xE).cast::<u16>().read_unaligned(),
            memory: resource.add(0x18).cast::<u64>().read_unaligned() as usize,
            len: count * stride,
        }
    }
}

/// A title lock as it is now (`rage_tex_lock`).
///
/// # Safety
/// `lock` is a lock the title passed to one of its functions, alive for
/// the call; its resource, if not null, is alive too.
pub(crate) unsafe fn lock_at(lock: *const u8) -> darner_hle::wcheap::Lock {
    // SAFETY: by the contract, the lock's 64 bytes and its resource.
    unsafe {
        let resource = lock.add(0x30).cast::<u64>().read_unaligned() as *const u8;
        darner_hle::wcheap::Lock {
            ptr: lock.cast::<u64>().read_unaligned() as usize,
            size: lock.add(0x18).cast::<u32>().read_unaligned() as usize,
            mode: lock.add(0x3C).read(),
            resource: (!resource.is_null()).then(|| resource_at(resource)),
        }
    }
}

/// In place of `gbuf_ring_lock_write(ring, lock) -> bool` (diagnostics
/// builds): the function (which ends in `tex_lock`, told above), then a
/// lock of a watched ring is told to the open-lock diagnostic.
#[cfg(feature = "diagnostics")]
extern "system" fn ring_locked(ring: usize, lock: *mut u8) -> u64 {
    // SAFETY: as above, two arguments.
    let original: extern "system" fn(usize, *mut u8) -> u64 =
        unsafe { std::mem::transmute(RING_LOCK.load(Ordering::Acquire)) };
    let result = original(ring, lock);
    if result & 0xff != 0 {
        watched_ring_locked(ring, lock);
    }
    result
}

/// A ring lock that succeeded, if the ring is one the open-lock
/// diagnostic watches: its member locked, its members and its counter.
#[cfg(feature = "diagnostics")]
fn watched_ring_locked(ring: usize, lock: *const u8) {
    for (global, name) in &WATCHED_RINGS {
        let global = global.load(Ordering::Relaxed);
        // SAFETY: the title's global, eight bytes in its mapped image.
        if global == 0 || unsafe { (global as *const usize).read_volatile() } != ring {
            continue;
        }
        // SAFETY: the ring the title locked and the lock it passed, alive
        // for this call (`rage_gpu_buffer_ring`: members +0, flags +0x18,
        // counter +0x20; the lock's resource +0x30; a member's memory
        // +0x18).
        unsafe {
            let ring_at = ring as *const u8;
            let count: u8 = if ring_at.add(0x18).cast::<u32>().read_unaligned() & 2 != 0 { 3 } else { 2 };
            let resource = lock.add(0x30).cast::<usize>().read_unaligned();
            let mut members = [0usize; 3];
            let mut member = None;
            for i in 0..count as usize {
                let buffer = ring_at.add(8 * i).cast::<usize>().read_unaligned();
                if buffer != 0 {
                    members[i] = (buffer as *const u8).add(0x18).cast::<usize>().read_unaligned();
                }
                if buffer == resource {
                    member = Some(i as u8);
                }
            }
            let counter = ring_at.add(0x20).cast::<u64>().read_unaligned();
            darner_hle::wcheap::watched_ring_locked(name.load(Ordering::Relaxed), ring, member, members, count, counter);
        }
        return;
    }
}

/// In place of `tex_unlock(lock)`: the end of the write window is told,
/// then the function runs with the lock's mode left for the Unmap it makes
/// (the texture events take it there: `tex_lock` never passes the mode to
/// the API), and the mode is taken back after it.
extern "system" fn tex_unlocking(lock: *mut u8) -> u64 {
    // SAFETY: as above, one argument; `rax` is passed back as it comes.
    let original: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(TEX_UNLOCK.load(Ordering::Acquire)) };
    // SAFETY: the lock the title passed, alive for this call.
    let l = unsafe { lock_at(lock) };
    darner_hle::wcheap::unlocking(l);
    darner_hle::texevents::unlocking(Some(l.mode));
    let result = original(lock);
    darner_hle::texevents::unlocking(None);
    result
}

/// In place of `gbuf_release(buffer)`: a buffer on borrowed memory is told
/// released (one that owns its memory is told by `gbuf_release_parts`,
/// which this calls) and a buffer over streamed memory ended, its piece
/// with it (`darner_gpu::pieces`: this is where the title ends a buffer
/// object's resource, from every class's destructor and for an object it
/// makes again); then the function runs.
extern "system" fn buffer_released(buffer: *const u8) -> u64 {
    // SAFETY: as above, one argument; `rax` passed back.
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(BUFFER_RELEASE.load(Ordering::Acquire)) };
    // SAFETY: the buffer the title passed, alive for this call.
    let resource = unsafe { resource_at(buffer) };
    darner_hle::pieces::ended(buffer as usize, resource.memory);
    darner_hle::wcheap::buffer_releasing(resource);
    original(buffer)
}

/// In place of `gbuf_ring_fill(ring, flags, factory) -> bool`: the buffers
/// created while it runs on this thread are ring members.
extern "system" fn ring_filled(ring: *mut u8, flags: u32, factory: *const u8) -> u64 {
    // SAFETY: as above, three arguments; `rax` passed back.
    let original: extern "system" fn(*mut u8, u32, *const u8) -> u64 =
        unsafe { std::mem::transmute(RING_FILL.load(Ordering::Acquire)) };
    darner_hle::wcheap::ring_filling(true);
    let result = original(ring, flags, factory);
    darner_hle::wcheap::ring_filling(false);
    result
}

/// In place of function `N` of those that make rings whose members are
/// taken (at most three arguments; the four argument registers are passed
/// as found): the ring members made while it runs on this thread are the
/// GPU's.
extern "system" fn taken_rings_made<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(TAKEN_RINGS[N].load(Ordering::Acquire)) };
    darner_hle::wcheap::taken_rings_making(true);
    let result = original(a, b, c, d);
    darner_hle::wcheap::taken_rings_making(false);
    result
}

/// In place of function `N` of those that make rings whose members are
/// buffer objects despite their bind (at most three arguments; the four
/// argument registers are passed as found): the ring members made while it
/// runs on this thread are in the CPU-written class.
extern "system" fn object_rings_made<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(OBJECT_RINGS[N].load(Ordering::Acquire)) };
    darner_hle::wcheap::object_rings_making(true);
    let result = original(a, b, c, d);
    darner_hle::wcheap::object_rings_making(false);
    result
}

/// In place of `gbuf_release_parts(parts)`: the buffer's memory is told
/// released, then the function gives it back.
extern "system" fn buffer_parts_released(parts: *const u8) -> u64 {
    // SAFETY: as above, one argument; `rax` passed back.
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE_PARTS.load(Ordering::Acquire)) };
    // SAFETY: the parts record the title passed, alive for this call.
    let (memory, cpu_kind) =
        unsafe { (parts.add(0x18).cast::<u64>().read_unaligned() as usize, parts.add(0x10).read()) };
    darner_hle::wcheap::released(memory, cpu_kind);
    original(parts)
}

/// Detours the write-combined heap's write windows (`gbuf_ring_lock_write`,
/// `tex_unlock`) and its buffers' release in the image at `base`, if it is
/// a build we have them for, and has the replacements of `tex_lock` and
/// `gbuf_create_resource` tell their events (`crate::pieces`): what they
/// say makes buffers there final for the host copies
/// (`darner_gpu::wcheap`). Call before the title runs.
pub fn wcheap_final(blake3_hex: &str, base: usize) {
    let Some(writes) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.wcheap) else {
        tracing::warn!("hook: none for this build (write-combined heap): nothing in the write-combined heap is final");
        return;
    };
    // The ends first: the release (without it a range would stay final
    // over memory handed to another owner), the unlock, then the lock's
    // event and the ring fill, then the creation's event. A failure leaves
    // the rest unplaced, and what is placed makes nothing final without
    // what follows it. The ring fill goes before the creation's event:
    // without it a ring member could not be told apart from a buffer the GPU
    // is given, and no creation is seen.
    let detours = [
        ("gbuf_release_parts", &writes.release, buffer_parts_released as *const () as usize, &RELEASE_PARTS),
        ("tex_unlock", &writes.unlock, tex_unlocking as *const () as usize, &TEX_UNLOCK),
        ("gbuf_ring_fill", &writes.ring_fill, ring_filled as *const () as usize, &RING_FILL),
    ];
    for (i, (name, f, hook, original)) in detours.into_iter().enumerate() {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; the hooks after it are not placed \
                     (write-combined heap)",
                    f.rva
                );
                if i == 2 {
                    crate::pieces::wcheap_hooked(false);
                }
                return;
            }
        }
    }
    crate::pieces::wcheap_hooked(true);
    // The rings whose members are taken: without a hook its rings'
    // members are mirrored ring members, as every other ring's.
    let hooks = [
        taken_rings_made::<0> as *const () as usize,
        taken_rings_made::<1> as *const () as usize,
        taken_rings_made::<2> as *const () as usize,
        taken_rings_made::<3> as *const () as usize,
    ];
    for ((f, hook), original) in writes.taken_rings.iter().zip(hooks).zip(&TAKEN_RINGS) {
        // SAFETY: as above.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a creation of taken rings at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a creation of taken rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    // The rings whose members are buffer objects: without a hook its rings'
    // members are mirrored ring members, as every other ring's with a
    // copy-destination bind.
    let hooks = [object_rings_made::<0> as *const () as usize];
    for ((f, hook), original) in writes.object_rings.iter().zip(hooks).zip(&OBJECT_RINGS) {
        // SAFETY: as above.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a creation of object rings at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a creation of object rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    // The open-lock diagnostic's rings and its detour of the ring lock.
    #[cfg(feature = "diagnostics")]
    {
        let watched = &writes.watched_rings;
        for ((global, name), &rva) in WATCHED_RINGS.iter().zip(watched.rings) {
            global.store(base + rva, Ordering::Relaxed);
            name.store(rva, Ordering::Relaxed);
        }
        darner_hle::wcheap::watch_rings(darner_hle::wcheap::RingWatch {
            tls_index: darner_loader::title_tls_index(),
            flags_at: watched.thread_flags,
            flags_mask: watched.thread_mask,
            live_counter: base + watched.live_counter,
            snapshot_counter: base + watched.snapshot_counter,
        });
        let f = &writes.ring_lock;
        let hook = ring_locked as *const () as usize;
        // SAFETY: as above.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &RING_LOCK) } {
            Ok(()) => tracing::debug!("hook: gbuf_ring_lock_write at title+{:#x} (write-combined heap, diagnostics)", f.rva),
            Err(e) => tracing::debug!(
                "hook: gbuf_ring_lock_write at title+{:#x} not placed: {e}; the watched rings' line is empty \
                 (write-combined heap, diagnostics)",
                f.rva
            ),
        }
    }
    // The release of a buffer on borrowed memory: without it no such
    // buffer is registered (`darner_gpu::wcheap::created_borrowed`), and
    // a piece ends only when its object is made again or the allocator
    // takes its memory back (so too where a failure above left this
    // unplaced).
    let f = &writes.buffer_release;
    let hook = buffer_released as *const () as usize;
    // SAFETY: as above.
    match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &BUFFER_RELEASE) } {
        Ok(()) => {
            darner_hle::wcheap::borrowed_releases_seen();
            tracing::debug!("hook: gbuf_release at title+{:#x} (write-combined heap; a piece's end)", f.rva);
        }
        Err(e) => tracing::warn!(
            "hook: gbuf_release at title+{:#x} not placed: {e}; no buffer on borrowed memory is registered \
             (write-combined heap), and no piece ends with its buffer object",
            f.rva
        ),
    }
}

/// The title's upscaler pick as it was, and where its caps are.
static PICK_MODE: AtomicUsize = AtomicUsize::new(0);
static UPSCALER_CAPS: AtomicUsize = AtomicUsize::new(0);

/// Maps the title's native upscaler mode pick using its capability byte and whether
/// a PC upscaler (DLSS/FSR) is answering in this run.
fn map_upscaler_mode(picked: u32, caps: u8, pc_upscaler_answers: bool) -> u32 {
    if pc_upscaler_answers {
        if picked == 6 && caps & 0x40 != 0 { 7 } else { picked }
    } else if picked == 7 {
        6
    } else {
        picked
    }
}

/// In place of `frame_upscaler_pick_mode() -> u32`: the function itself,
/// then where it picked the title's own upscaler (6) on a device that is
/// not a Series S, FidelityFX (7) under the same condition on the caps as
/// its Series S branch (0x40), read after the call (it fills them on first
/// use), while the settings have DLSS or FSR as the title last took them
/// (`darner_gpu::dlss` `answers`). FidelityFX is then answered by that.
/// When no PC upscaler answers (or the settings chose the title's own),
/// a native Series S FidelityFX pick (7) falls back to the title's own
/// TAA2 (6) so the console's un-translatable FSR4 shaders are not invoked.
extern "system" fn upscaler_mode_picked() -> u32 {
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which takes nothing and returns the mode in eax.
    let original: extern "system" fn() -> u32 = unsafe { std::mem::transmute(PICK_MODE.load(Ordering::Acquire)) };
    let picked = original();
    // SAFETY: the title's global, a byte in its mapped image.
    let caps = unsafe { (UPSCALER_CAPS.load(Ordering::Relaxed) as *const u8).read_volatile() };
    let answered = map_upscaler_mode(picked, caps, darner_hle::dlss::answers());
    darner_hle::dlss::mode_picked(picked, answered);
    answered
}

/// The title's viewport records, as addresses ([`camera_source`]).
static VIEWPORTS: std::sync::OnceLock<(darner_game::hooks::Viewports, usize, u32)> = std::sync::OnceLock::new();

/// The calling thread's block of the title's static thread-local data.
/// The title's code reads it as slot 0 of the thread's TLS array (it was
/// built as the process's executable); the loader maps the title as a
/// library with a TLS index of its own and redirects those loads
/// (`darner_loader::title_tls_index`), so code of ours that does what a
/// title function does takes the block from that index. Slot 0 is another
/// module's block: a write at a title offset there lands past its end, in
/// whatever the heap put behind it.
pub(crate) fn title_tls_block() -> usize {
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    let index = darner_loader::title_tls_index().unwrap_or(0) as usize;
    // SAFETY: the array has a slot for every TLS index of the process.
    unsafe { ((array + index * 8) as *const usize).read() }
}

/// The camera of the frame the calling thread draws, from the title's
/// viewport record: the one `pass_postfx_chain_q` takes its upscaler's
/// planes and field of view from, picked as it picks it (by the thread's
/// flags). For frame generation (`darner_gpu::dlssfg`), which checks it
/// against the dispatch.
fn camera() -> Option<darner_hle::dlssfg::Camera> {
    let (v, base, tls_index) = VIEWPORTS.get()?;
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    if array == 0 {
        return None;
    }
    // SAFETY: the thread's TLS array and, if the thread has one, the
    // title's static block in it (the dispatch is recorded by a thread of
    // the title's); the title's globals in its mapped image, the index
    // bounded so that the record read is inside it.
    unsafe {
        let block = ((array + 8 * *tls_index as usize) as *const usize).read();
        if block == 0 {
            return None;
        }
        let flags = ((block + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(flags & v.thread_mask != 0)]) as *const i32).read_volatile();
        if !(0..16).contains(&index) {
            return None;
        }
        let record = base + v.table + index as usize * v.record;
        let matrix = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, fov_degrees, aspect] = ((record + v.perspective) as *const [f32; 4]).read_volatile();
        Some(darner_hle::dlssfg::Camera { matrix, near, far, fov_degrees, aspect })
    }
}

/// Gives frame generation the title's camera, if this build's viewport
/// records are known; false if not. Call before the title runs.
pub fn camera_source(blake3_hex: &str, base: usize) -> bool {
    let Some(viewports) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.viewports) else {
        return false;
    };
    let Some(tls_index) = darner_loader::title_tls_index() else {
        return false;
    };
    let _ = VIEWPORTS.set((viewports, base, tls_index));
    darner_hle::dlssfg::set_camera_source(camera);
    true
}

/// The FidelityFX object's render size as it was.
static FSR_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);

/// The frame reset's callback that sets the sizes, as it was.
static RESET_SIZES: AtomicUsize = AtomicUsize::new(0);

/// The virtual HUD needs the frame boundary even when no external upscaler
/// is available. Reuse an upscaler-installed hook if one already exists.
pub fn frame_reset_for_hud(base: usize, mode: &darner_game::hooks::UpscalerMode) -> bool {
    if POST_FRAME_TOKEN.load(Ordering::Acquire) == 0 {
        tracing::warn!("HUD frame reset unavailable: render frame hook was not installed");
        return false;
    }
    if RESET_SIZES.load(Ordering::Acquire) != 0 {
        return true;
    }
    let f = &mode.reset_sizes;
    // SAFETY: this verified build's function is patched before title threads start.
    match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, reset_sizes as *const () as usize, &RESET_SIZES) } {
        Ok(()) => {
            darner_hle::dlss::reset_hooked(base + mode.reset_request);
            true
        }
        Err(e) => {
            tracing::warn!("HUD frame reset hook at title+{:#x} not placed: {e}", f.rva);
            false
        }
    }
}

/// In place of `frame_reset_cb_output_render_size()`: what the settings ask
/// of the upscaler is taken (`darner_gpu::dlss` `resetting`), then the function
/// itself, which asks the upscaler's pick and render size, as does every
/// callback of the reset after it.
extern "system" fn reset_sizes() {
    darner_hle::dlss::resetting();
    crate::hud_virtual::resetting();
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which takes nothing and returns nothing.
    let original: extern "system" fn() = unsafe { std::mem::transmute(RESET_SIZES.load(Ordering::Acquire)) };
    original()
}

/// In place of `frame_upscaler_fsr_render_size`: the function itself, then
/// a render size of ours over its results. On a device that is not a
/// Series S the function gives the output size, which no state of the
/// title renders at (its own upscaler renders at 0.6667 of the output on
/// both consoles, its Series S branch here too) and whose render targets
/// the title's write-combined heap has no room for.
/// The render size on the path DLSS or FSR answers is the part of the output size
/// the settings ask for, on the title's grid (`darner_gpu::dlss`
/// `render_size`); the title's own on its consoles is 0.6667, DLSS Quality.
extern "system" fn fsr_render_size(fsr: usize, width: *mut i32, height: *mut i32, out_width: i32, out_height: i32) -> i32 {
    type Original = extern "system" fn(usize, *mut i32, *mut i32, i32, i32) -> i32;
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was.
    let original: Original = unsafe { std::mem::transmute(FSR_RENDER_SIZE.load(Ordering::Acquire)) };
    original(fsr, width, height, out_width, out_height);
    let (w, h) = darner_hle::dlss::render_size(out_width, out_height);
    // SAFETY: the two results the title's function has just written.
    unsafe {
        width.write(w);
        height.write(h);
    }
    h
}

/// Detours only `frame_upscaler_pick_mode` in the image at `base` so that
/// Series S falls back from FidelityFX (7) to the title's own TAA2 (6)
/// when no PC upscaler is active (`DARNER_UPSCALER=off` or none ready).
pub fn upscaler_mode_pick_only(base: usize, mode: &darner_game::hooks::UpscalerMode) -> bool {
    if PICK_MODE.load(Ordering::Acquire) != 0 {
        return true;
    }
    UPSCALER_CAPS.store(base + mode.caps, Ordering::Relaxed);
    let f = &mode.pick;
    let entry = upscaler_mode_picked as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &PICK_MODE) } {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x}: fallback to the title's own upscaler when PC upscalers are off",
                f.rva
            );
            true
        }
        Err(e) => {
            tracing::warn!("upscaler: frame_upscaler_pick_mode at title+{:#x} not placed: {e}", f.rva);
            false
        }
    }
}

/// Detours the title's upscaler pick in the image at `base` so that the
/// FidelityFX path is taken (`DARNER_UPSCALER`), and that path's render size;
/// false if not placed, which leaves the pick as it was. Call before the
/// title runs.
pub fn upscaler_mode(base: usize, mode: &darner_game::hooks::UpscalerMode) -> bool {
    UPSCALER_CAPS.store(base + mode.caps, Ordering::Relaxed);
    // The render size first: the path is not taken without it.
    let f = &mode.render_size;
    let entry = fsr_render_size as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &FSR_RENDER_SIZE) } {
        Ok(()) => tracing::debug!(
            "hook: frame_upscaler_fsr_render_size at title+{:#x} (DARNER_UPSCALER): the settings' part of the output size",
            f.rva
        ),
        Err(e) => {
            println!("dlss           not used: frame_upscaler_fsr_render_size at title+{:#x} not placed: {e}", f.rva);
            darner_hle::dlss::not_used("a hook of the title's upscaler was not placed");
            return false;
        }
    }
    let f = &mode.pick;
    let entry = upscaler_mode_picked as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &PICK_MODE) } {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x} (DARNER_UPSCALER): the FidelityFX path, answered by DLSS or FSR",
                f.rva
            );
            // The frame reset last: a change of the settings while the
            // title runs needs it, the start does not.
            let f = &mode.reset_sizes;
            let entry = reset_sizes as *const () as usize;
            // SAFETY: as above.
            match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &RESET_SIZES) } {
                Ok(()) => {
                    darner_hle::dlss::reset_hooked(base + mode.reset_request);
                    tracing::debug!(
                        "hook: frame_reset_cb_output_render_size at title+{:#x} (DARNER_UPSCALER): the settings' \
                         upscaler and render size taken at the title's frame reset",
                        f.rva
                    );
                }
                Err(e) => tracing::warn!(
                    "upscaler: frame_reset_cb_output_render_size at title+{:#x} not placed: {e}; a change of upscaler \
                     or its render size waits for the next start",
                    f.rva
                ),
            }
            true
        }
        Err(e) => {
            println!("dlss           not used: frame_upscaler_pick_mode at title+{:#x} not placed: {e}", f.rva);
            darner_hle::dlss::not_used("a hook of the title's upscaler was not placed");
            false
        }
    }
}

/// `xmem_alloc_wc_256_or_break` and `xmem_free_bvh` as they were.
static BVH_ALLOC: AtomicUsize = AtomicUsize::new(0);
static BVH_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `xmem_alloc_wc_256_or_break(size)`: a host buffer's card address
/// (`darner_gpu::bvh::structure_block`), or what the function as it was makes, a block of the
/// write-combined heap.
extern "system" fn bvh_alloc(size: u64) -> u64 {
    darner_hle::bvh::structure_block(size, |size| {
        // SAFETY: the function as it was, which takes the size and returns the address.
        let original: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute(BVH_ALLOC.load(Ordering::Acquire)) };
        original(size)
    })
}

/// In place of `xmem_free_bvh(memory)`: the layer ends what it holds at the address
/// (`darner_gpu::bvh::structure_freed`), then the function as it was gives the memory back
/// unless it was a buffer of the layer's. The function returns nothing (it ends in jumps to
/// the two frees, or returns what a test left in `rax`; the callers read in the database call
/// it for nothing back), so 0 stands for it when it does not run.
extern "system" fn bvh_freed(memory: u64) -> u64 {
    if !darner_hle::bvh::structure_freed(memory) {
        return 0;
    }
    // SAFETY: the function as it was, which takes the address; its `rax` is passed back.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(BVH_FREE.load(Ordering::Acquire)) };
    original(memory)
}

/// Detours `xmem_alloc_wc_256_or_break` and `xmem_free_bvh` in the image at `base`, both or
/// neither (both entries compared first), and gives `darner_gpu::bvh` the structure arena's
/// global and the allocation-failure counts. True when both are in place: only then may the
/// builder's imports be hooked (`run.rs` `bvh_builder`), so that the title's structure memory
/// is the layer's buffers exactly when the layer builds the title's structures. Until the
/// imports are hooked the detours run the functions as they were. Call before the title runs.
pub fn bvh_memory(blake3_hex: &str, base: usize) -> bool {
    let hooks = darner_game::hooks::hooks(blake3_hex);
    let (Some(alloc), Some(free), Some(arena)) =
        (hooks.and_then(|h| h.bvh_alloc), hooks.and_then(|h| h.bvh_free), hooks.and_then(|h| h.bvh_arena))
    else {
        tracing::warn!("hook: none for this build (xmem_alloc_wc_256_or_break, xmem_free_bvh, g_mem_bvh_arena_q)");
        return false;
    };
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = [("xmem_alloc_wc_256_or_break", alloc), ("xmem_free_bvh", free)]
        .into_iter()
        .find(|(_, f)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f)) = differs {
        tracing::warn!("hook: {name} at title+{:#x} is not the code the table names", f.rva);
        return false;
    }
    darner_hle::bvh::arena_at(base + arena, hooks.and_then(|h| h.bvh_alloc_fail).map(|rva| base + rva));
    let placed = [
        ("xmem_alloc_wc_256_or_break", alloc, bvh_alloc as *const () as usize, &BVH_ALLOC),
        ("xmem_free_bvh", free, bvh_freed as *const () as usize, &BVH_FREE),
    ];
    for (name, f, hook, original) in placed {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`, its entry
        // compared above, and no title code runs yet. A detour placed before the other fails
        // runs the function as it was until the imports are hooked, which they then are not.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (host ray tracing)", f.rva),
            Err(e) => {
                tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                return false;
            }
        }
    }
    true
}

/// `desc_view_pool_free` as it was.
static VIEW_POOL_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `desc_view_pool_free(slot)`: the layer is told that the
/// slot is no texture's any more; the slot's record is made to read as no
/// view and the slot is held back from the title's pool until no list in
/// flight can name it, when the function as it was pushes it
/// (`darner_gpu::slotfree`); then the layer is told that the slot holds no
/// view (`darner_gpu::descriptor`). The function's `rax` was its
/// compare-and-exchange's leftover, which no caller reads:
/// `desc_view_free_slot` and `gbuf_release_parts` return nothing, and
/// `desc_view_free_slot_nocheck` leaves `rax` as it came when the view has
/// no slot.
extern "system" fn view_pool_freed(slot: u64) -> u64 {
    darner_hle::view_slot_freeing(slot);
    darner_hle::slotfree::defer(slot);
    darner_hle::view_slot_freed(slot);
    0
}

/// Detours `desc_view_pool_free` in the image at `base`, if it is a build
/// we have it for: a view slot the title frees is told to the layer, which
/// no device call does. Call before the title runs.
pub fn view_pool_free(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a freed view slot is found by the sweep of the buffer views picked by index";
    let Some(f) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.view_pool_free) else {
        tracing::warn!("hook: none for this build (desc_view_pool_free): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, view_pool_freed as *const () as usize, &VIEW_POOL_FREE) } {
        Ok(()) => {
            darner_hle::slotfree::placed(VIEW_POOL_FREE.load(Ordering::Acquire));
            tracing::debug!("hook: desc_view_pool_free at title+{:#x} (freed view slots, held back from the pool)", f.rva);
        }
        Err(e) => tracing::warn!("hook: desc_view_pool_free at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

/// In place of `tex_stream_band_from_thresholds(d2, thresholds, n, scale)`:
/// the title's band (`darner_game::hooks` `Hooks::stream_band` has its
/// rule), less the levels the texture detail asks for
/// (`darner_hle::cardmem::texture_drop`), at least 0.
///
/// The title asks for a texture's levels by band, one mip level a band, 3
/// the finest, from its distance against thresholds four times apart (two
/// times in distance). So every band less k is every streamed texture asked
/// for k levels coarser at every distance: the finest k levels of those
/// near the camera, and as far out as their bands reach. Scaling the
/// thresholds instead (the title's free-memory scale, the view's scale
/// terms) moves the bands outward but leaves the nearest textures whole, and
/// misses paths that build thresholds without that term or shrinks the
/// range of entities streamed at all. The title drops the
/// levels through its own jobs and sets its own views; a texture whose
/// class has fewer levels is capped by the title after this, as before.
extern "system" fn stream_band(d2: f32, thresholds: *const f32, n: u32, scale: f32) -> u32 {
    let x = d2 * scale;
    // With none the title reads nothing (the pointer need not be one).
    let i = if n == 0 {
        0
    } else {
        // SAFETY: the title's `n` thresholds, as the function it replaces
        // reads them.
        let thresholds = unsafe { std::slice::from_raw_parts(thresholds, n as usize) };
        thresholds.iter().position(|&t| t > x).unwrap_or(n as usize)
    };
    let band = 3u32.saturating_sub(i as u32);
    band.saturating_sub(darner_hle::cardmem::texture_drop())
}

/// Replaces the title's band choice of streamed textures in the image at
/// `base` ([`stream_band`]), if it is a build we have it for: the texture
/// detail of the menu then takes effect. Call before the title runs.
pub fn stream_band_choice(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the texture detail option does nothing";
    let Some(f) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_band) else {
        tracing::warn!("hook: none for this build (tex_stream_band_from_thresholds): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, its entry compared by
    // the call; the replacement has the function's signature and no title code runs yet.
    match unsafe { darner_loader::replace(base + f.rva, f.entry, stream_band as *const () as usize) } {
        Ok(()) => {
            darner_hle::cardmem::texture_drop_placed();
            tracing::debug!("hook: tex_stream_band_from_thresholds at title+{:#x} replaced (texture detail)", f.rva);
        }
        Err(e) => tracing::warn!("hook: tex_stream_band_from_thresholds at title+{:#x} not replaced: {e}; {WITHOUT}", f.rva),
    }
}

/// `frame_settings_mgr_apply` and `frame_settings_mgr_update` as they were.
static SETTINGS_APPLY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static SETTINGS_UPDATE: AtomicUsize = AtomicUsize::new(0);
/// `frame_settings_mgr_needs_update` as it was.
static SETTINGS_ASK: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_settings_mgr_apply(manager, settings, flag)`: the
/// layer's settings go into the block (`darner_hle::settings`), then the
/// function applies it. Every reader of the settings reads them from the
/// block this makes current.
extern "system" fn settings_applied(manager: usize, settings: usize, flag: u32) -> u64 {
    // SAFETY: the title's settings block, 0x6F8 bytes, which it is about to
    // read whole on this thread.
    unsafe { darner_hle::settings::applying(settings as *mut u8) };
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, usize, u32) -> u64 =
        unsafe { std::mem::transmute(SETTINGS_APPLY.load(Ordering::Acquire)) };
    original(manager, settings, flag)
}

/// In place of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted (`darner_hle::settings`). The function takes its one
/// argument in rcx and returns in al.
#[cfg(feature = "diagnostics")]
extern "system" fn settings_updated(manager: usize) -> u64 {
    // SAFETY: the title's settings manager.
    unsafe { darner_hle::settings::updating(manager) };
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_UPDATE.load(Ordering::Acquire)) };
    original(manager)
}

/// In place of `frame_settings_mgr_needs_update(manager)`, the condition
/// of the update's node: a change of the layer's settings that takes
/// effect in this run goes to the manager's set first
/// (`darner_hle::settings::asking`), then the condition answers with what
/// the set left pending. One argument in rcx; `al` returned.
extern "system" fn settings_asked(manager: usize) -> u64 {
    // SAFETY: the title's settings manager, at the entry of its update's
    // condition.
    unsafe { darner_hle::settings::asking(manager) };
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_ASK.load(Ordering::Acquire)) };
    original(manager)
}

/// `pass_rain_collision_render_prepare_q` as it was.
static RAIN_PREPARE: AtomicUsize = AtomicUsize::new(0);

/// In place of `pass_rain_collision_render_prepare_q(phase)`: the function
/// copies the phase's view for its depth draws, then the layer copies the
/// height range that goes with that view (`darner_hle::rainrange`).
extern "system" fn rain_collision_prepared(phase: usize) -> u64 {
    // SAFETY: the function as it was, with its own argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(RAIN_PREPARE.load(Ordering::Acquire)) };
    let result = original(phase);
    // SAFETY: the rain collision phase object, whose prepare this is.
    unsafe { darner_hle::rainrange::prepared(phase) };
    result
}

/// In place of `pass_rain_collision_phase_get()` at the height map build's
/// two calls: the load after each reads the copy's top or bottom.
extern "system" fn rain_height_range_read() -> usize {
    darner_hle::rainrange::read()
}

/// Whether `DARNER_RAIN_RANGE` (its value) leaves the rain height range as
/// the title has it: `0` does; on otherwise, as Darner ships it.
fn rain_range_off(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "0")
}

#[cfg(test)]
#[test]
fn the_rain_range_fix_is_on_unless_0() {
    assert!(!rain_range_off(None));
    assert!(!rain_range_off(Some("1")));
    assert!(!rain_range_off(Some("")));
    assert!(rain_range_off(Some("0")));
    assert!(rain_range_off(Some(" 0")));
}

/// Detours the rain collision phase's prepare and retargets the height
/// map build's two reads of the phase's height range in the image at
/// `base`, if it is a build we have them for: the build then turns a
/// frame's depth into heights with the range that depth was drawn with,
/// not with what the next tick has made of it (`darner_hle::rainrange`).
/// Call before the title runs.
pub fn rain_height_range(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the height map's build reads the range as the tick leaves it (heights off for a frame when it changes)";
    // `DARNER_RAIN_RANGE=0` (F1 > Advanced > Rain fog fix off): the title's code as it is.
    if rain_range_off(std::env::var("DARNER_RAIN_RANGE").ok().as_deref()) {
        tracing::info!("hook: rain height range left as the title has it (DARNER_RAIN_RANGE=0)");
        return;
    }
    let Some(r) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.rain_height_range.as_ref()) else {
        tracing::warn!("hook: none for this build (rain height range): {WITHOUT}");
        return;
    };
    for site in &r.reads {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`.
        if unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, 5) } != site.bytes {
            tracing::warn!("hook: the height map build's call at title+{:#x} is not the code the table names: {WITHOUT}", site.rva);
            return;
        }
    }
    darner_hle::rainrange::hooked(r);
    let f = &r.prepare;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        darner_loader::detour(base + f.rva, f.entry, f.rip_relative, rain_collision_prepared as *const () as usize, &RAIN_PREPARE)
    } {
        Ok(()) => tracing::debug!("hook: pass_rain_collision_render_prepare_q at title+{:#x} (the height range copied with the view)", f.rva),
        Err(e) => {
            tracing::warn!("hook: pass_rain_collision_render_prepare_q at title+{:#x} not placed: {e}; {WITHOUT}", f.rva);
            return;
        }
    }
    for site in &r.reads {
        // SAFETY: a direct call of this exact image, compared above; the hook has the called
        // function's signature; no title code runs yet.
        match unsafe { darner_loader::call_site(base + site.rva, &site.bytes, rain_height_range_read as *const () as usize) } {
            Ok(()) => tracing::debug!("hook: the height map build's call at title+{:#x} reads the copied height range", site.rva),
            Err(e) => panic!(
                "the height map build's call at title+{:#x} not changed after it was compared: {e}; its two reads would \
                 be of different ranges",
                site.rva
            ),
        }
    }
}

/// Detours the title's settings apply and its settings manager's update
/// in the image at `base`, if it is a build we have them for: the layer's
/// settings (the settings file and the menu, `darner_hle::settings`,
/// among them the frame-rate cap of `DARNER_FRAME_RATE`) reach the title
/// at its own points. Call before the title runs, after the settings are
/// loaded.
pub fn settings(blake3_hex: &str, base: usize) {
    let Some(m) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.settings.as_ref()) else {
        tracing::warn!("hook: none for this build (frame_settings_mgr_apply): the title's settings are not changed");
        return;
    };
    let f = &m.apply;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        darner_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_applied as *const () as usize, &SETTINGS_APPLY)
    } {
        Ok(()) => tracing::debug!("hook: frame_settings_mgr_apply at title+{:#x} (settings)", f.rva),
        Err(e) => {
            tracing::warn!("settings: frame_settings_mgr_apply at title+{:#x} not placed: {e}; the title's settings are not changed", f.rva);
            return;
        }
    }
    let f = &m.needs_update;
    // SAFETY: as above.
    let live = match unsafe {
        darner_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_asked as *const () as usize, &SETTINGS_ASK)
    } {
        Ok(()) => {
            tracing::debug!("hook: frame_settings_mgr_needs_update at title+{:#x} (settings changed while the title runs)", f.rva);
            true
        }
        Err(e) => {
            tracing::warn!("settings: frame_settings_mgr_needs_update at title+{:#x} not placed: {e}; every change waits for the next start", f.rva);
            false
        }
    };
    #[cfg(feature = "diagnostics")]
    {
        let f = &m.update;
        // SAFETY: as above.
        match unsafe {
            darner_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_updated as *const () as usize, &SETTINGS_UPDATE)
        } {
            Ok(()) => tracing::debug!("hook: frame_settings_mgr_update at title+{:#x} (counted)", f.rva),
            Err(e) => tracing::debug!("settings: frame_settings_mgr_update at title+{:#x} not placed: {e}; its calls are not counted", f.rva),
        }
    }
    darner_hle::settings::hooked(m, live);
}

/// Holds the title's world LOD scale at the value the layer's `lod_scale`
/// option asked for, in the image at `base`, if it is a build we have them
/// for (`darner_game::hooks::LodScale`). The title's LOD start-up stores 1.0
/// into it (+0x1df504d) and a subsystem init stores 0.0 (+0x5c7c855), and
/// its per-frame consumer divides by it, so either would leave the setting
/// ignored (or the distances infinite) for the rest of the session. The
/// check runs inside the settings manager update's condition, which the
/// title asks every frame in the world; when that is not hooked, a thread
/// every half second instead. The metres global beside it (+0x6b520b0) is
/// only written by the title's own settings apply and never clobbered, so
/// the hold never writes it. Call before the title runs, after
/// `settings`.
pub fn lod_scale(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the title's LOD start-up wins after it runs";
    let Some(r) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.lod_scale.as_ref()) else {
        tracing::warn!("hook: none for this build (lod scale hold): {WITHOUT}");
        return;
    };
    darner_hle::settings::lod_scale_at(base + r.scale);
    if darner_hle::settings::live() {
        return;
    }
    tracing::info!(
        "settings: the update's condition is not watched: object detail distance held by a thread"
    );
    let started = std::thread::Builder::new().name("darner-lod".to_owned()).spawn(|| loop {
        darner_hle::settings::lod_scale_once();
        std::thread::sleep(std::time::Duration::from_millis(500));
    });
    if let Err(error) = started {
        tracing::warn!(
            "settings: object detail distance is not held, its thread did not start: {error}"
        );
    }
}

#[cfg(test)]
mod lod_scale_tests {
    use super::RETAIL_BUILD;

    /// The two globals are where T0's sweep found every write and read of
    /// them: the scale the LOD start-up resets and the metres the apply
    /// makes of it.
    #[test]
    fn the_globals_are_where_the_title_keeps_them() {
        let r = darner_game::hooks::hooks(RETAIL_BUILD)
            .and_then(|h| h.lod_scale)
            .expect("the build's entry");
        assert_eq!(r.scale, 0x0a15_e200);
        assert_eq!(r.metres, 0x06b5_20b0);
    }
}

/// The title's camera selector as it was, the accessor of the object that
/// holds the view mode, and the mode's offset in it
/// (`darner_game::hooks::FirstPerson`).
static FIRST_PERSON_SELECT: AtomicUsize = AtomicUsize::new(0);
static FIRST_PERSON_STATE: AtomicUsize = AtomicUsize::new(0);
static FIRST_PERSON_MODE_AT: AtomicUsize = AtomicUsize::new(0);

/// At the entry of the title's camera selector, on its camera thread: the
/// view mode is held at first person or given back
/// (`darner_hle::firstperson`).
extern "C" fn first_person_selecting() {
    // SAFETY: the title's own accessor, which takes no arguments, called on the camera thread
    // as the title calls it.
    let state = unsafe { std::mem::transmute::<usize, extern "C" fn() -> usize>(FIRST_PERSON_STATE.load(Ordering::Acquire)) }();
    if state != 0 {
        // SAFETY: the live object whose view mode the title's own test reads.
        unsafe { darner_hle::firstperson::selecting((state + FIRST_PERSON_MODE_AT.load(Ordering::Acquire)) as *mut u32) };
    }
}

/// In place of the camera selector, whose arguments are not known: the
/// flags and every register a caller may pass something in are kept over
/// [`first_person_selecting`] (called with its shadow space, the stack on
/// 16 bytes), then the selector as it was runs with them.
#[unsafe(naked)]
extern "C" fn first_person_select() {
    core::arch::naked_asm!(
        "pushfq",
        "push rax",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 0x88",
        "movups [rsp + 0x20], xmm0",
        "movups [rsp + 0x30], xmm1",
        "movups [rsp + 0x40], xmm2",
        "movups [rsp + 0x50], xmm3",
        "movups [rsp + 0x60], xmm4",
        "movups [rsp + 0x70], xmm5",
        "call {selecting}",
        "movups xmm0, [rsp + 0x20]",
        "movups xmm1, [rsp + 0x30]",
        "movups xmm2, [rsp + 0x40]",
        "movups xmm3, [rsp + 0x50]",
        "movups xmm4, [rsp + 0x60]",
        "movups xmm5, [rsp + 0x70]",
        "add rsp, 0x88",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "popfq",
        "jmp qword ptr [rip + {original}]",
        selecting = sym first_person_selecting,
        original = sym FIRST_PERSON_SELECT,
    )
}

/// Detours the title's camera selector in the image at `base`, if it is a
/// build we have it for: the `first_person` option (the settings file, the
/// menu's row, F7) then switches the title's first-person view. Call
/// before the title runs.
pub fn first_person(blake3_hex: &str, base: usize) {
    let Some(p) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.first_person.as_ref()) else {
        tracing::warn!("hook: none for this build (camera selector): the first-person option does nothing");
        return;
    };
    FIRST_PERSON_STATE.store(base + p.view_state, Ordering::Release);
    FIRST_PERSON_MODE_AT.store(p.view_mode_at, Ordering::Release);
    let f = &p.select;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet; the hook keeps the selector's registers and stack.
    match unsafe {
        darner_loader::detour(base + f.rva, f.entry, f.rip_relative, first_person_select as *const () as usize, &FIRST_PERSON_SELECT)
    } {
        Ok(()) => tracing::debug!("hook: the camera selector at title+{:#x} (first-person view, F7 or the menu)", f.rva),
        Err(e) => tracing::warn!("hook: the camera selector at title+{:#x} not placed: {e}; the first-person option does nothing", f.rva),
    }
}

/// Takes out the title's limit on the camera's turn between two frames,
/// which made the motion vectors of fast turns far too short
/// (`darner_game::hooks::Hooks::turn_limit`; `DARNER_TURN_LIMIT=1` leaves it).
/// Call before the title runs.
pub fn turn_limit(blake3_hex: &str, base: usize) {
    let Some(l) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.turn_limit) else {
        tracing::warn!("hook: none for this build (turn limit): the motion vectors of fast turns stay short");
        return;
    };
    if darner_core::switch::on("DARNER_TURN_LIMIT") {
        tracing::info!("hook: the title's limit on the camera's turn between frames is left (DARNER_TURN_LIMIT)");
        return;
    }
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet; the bytes are checked before they are changed.
    match unsafe { darner_loader::patch(base + l.rva, l.old, l.new) } {
        Ok(()) => tracing::info!("hook: motion vectors follow the camera through fast turns (title+{:#x})", l.rva),
        Err(e) => tracing::warn!("hook: the turn limit at title+{:#x} not patched: {e}; the motion vectors of fast turns stay short", l.rva),
    }
}

/// The population density getters as they were (`darner_game::hooks::Population`).
static PED_DESIRED_SCALE: AtomicUsize = AtomicUsize::new(0);
static PED_DENSITY: AtomicUsize = AtomicUsize::new(0);
static PED_SCENARIO_DENSITY: AtomicUsize = AtomicUsize::new(0);
static VEHICLE_DENSITY: AtomicUsize = AtomicUsize::new(0);
static VEHICLE_PARKED_DENSITY: AtomicUsize = AtomicUsize::new(0);

/// What the density detours multiply by, as `f32` bits: the people pool's
/// share, people and vehicles. Written by `darner_hle::population` at every
/// change (it is handed them in [`population`]); here so each detour reads
/// its scale with one RIP-relative load.
static CROWD_CAP_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static CROWD_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static TRAFFIC_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());

/// A density detour: in place of a getter that returns its multiplier in
/// `xmm0`, the getter as it was runs (with the caller's registers, the
/// stack on 16 bytes and its shadow space), and what it returned is
/// multiplied by the scale. The flags are kept, as the getter's caller may
/// not expect a `vmulss` to leave them alone otherwise; no other register
/// but `xmm0` changes.
macro_rules! density_detour {
    ($name:ident, $original:ident, $scale:ident) => {
        #[unsafe(naked)]
        extern "C" fn $name() {
            core::arch::naked_asm!(
                "pushfq",
                "sub rsp, 0x20",
                "call qword ptr [rip + {original}]",
                "vmulss xmm0, xmm0, dword ptr [rip + {scale}]",
                "add rsp, 0x20",
                "popfq",
                "ret",
                original = sym $original,
                scale = sym $scale,
            )
        }
    };
}

density_detour!(ped_desired_scale, PED_DESIRED_SCALE, CROWD_CAP_SCALE);
density_detour!(ped_density, PED_DENSITY, CROWD_SCALE);
density_detour!(ped_scenario_density, PED_SCENARIO_DENSITY, CROWD_SCALE);
density_detour!(vehicle_density, VEHICLE_DENSITY, TRAFFIC_SCALE);
density_detour!(vehicle_parked_density, VEHICLE_PARKED_DENSITY, TRAFFIC_SCALE);

/// One group's detours in order, until one is not placed: how many were.
fn place_group(
    group: &[(&str, &darner_game::hooks::Function, usize, &AtomicUsize)],
    mut place: impl FnMut(&str, &darner_game::hooks::Function, usize, &AtomicUsize) -> bool,
) -> usize {
    group.iter().take_while(|&&(name, f, hook, original)| place(name, f, hook, original)).count()
}

/// Detours the title's population density getters in the image at `base`,
/// if it is a build we have them for: the crowd and traffic density options
/// then change how many people and vehicles spawn, while the title runs
/// (`darner_hle::population`). A group (people, vehicles) not placed whole
/// stays at the title's own density. Call before the title runs.
pub fn population(blake3_hex: &str, base: usize) {
    let Some(p) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.population.as_ref()) else {
        tracing::warn!("hook: none for this build (population densities): the crowd and traffic densities do nothing");
        darner_hle::population::mark_hooked(false, false);
        return;
    };
    let place = |name: &str, f: &darner_game::hooks::Function, hook: usize, original: &AtomicUsize| -> bool {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
        // code runs yet; each detour keeps the getter's registers but `xmm0`.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => {
                tracing::debug!("hook: {name} at title+{:#x} (population density)", f.rva);
                true
            }
            Err(e) => {
                tracing::warn!("hook: {name} at title+{:#x} not placed: {e} (population density)", f.rva);
                false
            }
        }
    };
    let people = [
        ("people pool share", &p.ped_desired_scale, ped_desired_scale as *const () as usize, &PED_DESIRED_SCALE),
        ("people density", &p.ped_density, ped_density as *const () as usize, &PED_DENSITY),
        ("scenario people density", &p.ped_scenario_density, ped_scenario_density as *const () as usize, &PED_SCENARIO_DENSITY),
    ];
    let vehicles = [
        ("vehicle density", &p.vehicle_density, vehicle_density as *const () as usize, &VEHICLE_DENSITY),
        ("parked vehicle density", &p.vehicle_parked_density, vehicle_parked_density as *const () as usize, &VEHICLE_PARKED_DENSITY),
    ];
    let people_placed = place_group(&people, place);
    let vehicles_placed = place_group(&vehicles, place);
    let (crowd, traffic) = (people_placed == people.len(), vehicles_placed == vehicles.len());
    if !crowd {
        tracing::warn!("hook: {people_placed} of {} people density getters placed: the crowd density stays at 100%", people.len());
    }
    if !traffic {
        tracing::warn!("hook: {vehicles_placed} of {} vehicle density getters placed: the traffic density stays at 100%", vehicles.len());
    }
    darner_hle::population::set_hook_targets(&CROWD_CAP_SCALE, &CROWD_SCALE, &TRAFFIC_SCALE);
    darner_hle::population::mark_hooked(crowd, traffic);
}

/// Mip streaming's decisions as they were, for the diagnostics counts
/// (`darner_gpu::texevents::mips`): add entry, eligible, lower caps,
/// records' expiry, handle release, record init, owner band (the swap-in's
/// count is taken by its replacement, `crate::mips`).
#[cfg(feature = "diagnostics")]
static MIP_COUNTS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

/// # Safety
/// Slot `i` of [`MIP_COUNTS`] holds the function as it was, of type `F`.
#[cfg(feature = "diagnostics")]
unsafe fn mip_original<F: Copy>(i: usize) -> F {
    let at = MIP_COUNTS[i].load(Ordering::Acquire);
    // SAFETY: by the contract, a function pointer of type `F`.
    unsafe { std::mem::transmute_copy(&at) }
}

/// In place of `tex_mip_job_add_entry_q(job, texinfo, target, prio)`:
/// four register arguments, nothing read above its return address; `rax`
/// (0 added, 1 the job's pages, 2 its ring) passed back.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_add_entry(job: u64, texinfo: u64, target: u64, prio: u64) -> u64 {
    use darner_hle::texevents::mips;
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(0) };
    let queued = mips::queued(texinfo as usize);
    let outcome = original(job, texinfo, target, prio);
    mips::asked(texinfo as usize, target as u8, queued, outcome as u32);
    outcome
}

/// In place of `tex_mip_request_eligible_q(class, slot, job, target,
/// force)`: the fifth argument is on the stack and is passed on there;
/// the result is al.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_eligible(class: u64, slot: u64, job: u64, target: u64, force: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(1) };
    let result = original(class, slot, job, target, force);
    darner_hle::texevents::mips::eligible(
        class as u32,
        slot as u16,
        job as usize,
        target as u8,
        force as u8 != 0,
        result as u8 != 0,
    );
    result
}

/// In place of `tex_stream_budget_lower_caps(&saved, shortfall, lo, hi)`.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_lower_caps(saved: u64, shortfall: u64, lo: u64, hi: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(2) };
    let read = || {
        if saved == 0 {
            return 0;
        }
        // SAFETY: the title's i64 the function adds to, alive through its call.
        unsafe { (saved as *const i64).read_unaligned() }
    };
    let before = read();
    let result = original(saved, shortfall, lo, hi);
    darner_hle::texevents::mips::lowered(shortfall as i64, read().wrapping_sub(before));
    result
}

/// In place of `tex_stream_records_expire_q(map)`: the thread marked while
/// it runs.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_expire(map: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(3) };
    darner_hle::texevents::mips::expiring(true);
    let result = original(map);
    darner_hle::texevents::mips::expiring(false);
    result
}

/// In place of `tex_stream_handle_release(&handle)`: a live handle counted
/// before the call (which clears it).
#[cfg(feature = "diagnostics")]
extern "system" fn mip_release(handle: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(4) };
    // SAFETY: the title's handle dword, alive through its own call.
    if handle != 0 && unsafe { (handle as *const u32).read_unaligned() } & 0x1FFF_FFFF != 0 {
        darner_hle::texevents::mips::released();
    }
    original(handle)
}

/// In place of `tex_stream_record_init_q`: seven arguments, the last three
/// on the stack (the sixth a float, passed on by its bits).
#[cfg(feature = "diagnostics")]
extern "system" fn mip_record_init(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(5) };
    darner_hle::texevents::mips::record_made();
    original(a, b, c, d, e, f, g)
}

/// In place of `tex_stream_owner_set_band(owner, band)`: the owner's band
/// (+13 bits 4-6) read before the call.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_set_band(owner: u64, band: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64) -> u64 = unsafe { mip_original(6) };
    // SAFETY: the title's owner, alive through its own call.
    let old = if owner != 0 { (unsafe { (owner as *const u8).add(13).read() } >> 4) & 7 } else { 4 };
    darner_hle::texevents::mips::band_set(old, band as u8);
    original(owner, band)
}

/// Diagnostics builds: detours mip streaming's decisions and the stream
/// records' life in the image at `base`, if it is a build we have them
/// for, for the counts that follow each mip slot and the stream memory's
/// state (`darner_gpu::texevents::mips`). Call before the title runs.
#[cfg(feature = "diagnostics")]
pub fn mip_counts(blake3_hex: &str, base: usize) {
    let Some(m) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.mip_counts) else {
        tracing::debug!("hook: none for this build (mip counts): mip slots are not followed");
        return;
    };
    darner_hle::texevents::mips::hooked(darner_hle::texevents::mips::Globals {
        slots: base + m.slots,
        classes: base + m.classes,
        limits: base + m.limits,
        starved: base + m.starved,
        pressure: base + m.pressure,
        reserve: base + m.reserve,
        used: base + m.used,
        budget: base + m.budget,
        step: base + m.step,
        view: base + m.view,
        scales: base + m.scales,
        mip_bias: base + m.mip_bias,
        motion: base + m.motion,
    });
    let detours: [(&str, &darner_game::hooks::Function, usize); 7] = [
        ("tex_mip_job_add_entry_q", &m.add_entry, mip_add_entry as *const () as usize),
        ("tex_mip_request_eligible_q", &m.eligible, mip_eligible as *const () as usize),
        ("tex_stream_budget_lower_caps", &m.lower_caps, mip_lower_caps as *const () as usize),
        ("tex_stream_records_expire_q", &m.expire, mip_expire as *const () as usize),
        ("tex_stream_handle_release", &m.release, mip_release as *const () as usize),
        ("tex_stream_record_init_q", &m.record_init, mip_record_init as *const () as usize),
        ("tex_stream_owner_set_band", &m.set_band, mip_set_band as *const () as usize),
    ];
    for (i, (name, f, hook)) in detours.into_iter().enumerate() {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &MIP_COUNTS[i]) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (mip counts)", f.rva),
            Err(e) => tracing::debug!("hook: {name} at title+{:#x} not placed: {e} (mip counts)", f.rva),
        }
    }
}

/// `tex_bink_writeback_frame_planes` as it was, and where its player's
/// fields are (`darner_game::hooks::VideoPlanes`).
static WRITEBACK: AtomicUsize = AtomicUsize::new(0);
static VIDEO_FIELDS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];

/// In place of `tex_bink_writeback_frame_planes(player)`: the function
/// itself (it only writes cache lines back), then, as it decides, the
/// present planes of the set just decoded are told to the texture events
/// (`darner_gpu::texevents::video_written`) with their window-A pointers,
/// or why it did nothing. Wrapped: one argument in rcx, nothing read above
/// its return address; the other argument registers are passed on as they
/// come and `rax` is passed back.
extern "system" fn planes_written_back(player: u64, b: u64, c: u64, d: u64) -> u64 {
    use darner_hle::texevents::VideoSkip;
    // SAFETY: the function as it was.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(WRITEBACK.load(Ordering::Acquire)) };
    let result = original(player, b, c, d);
    let field = |i: usize| VIDEO_FIELDS[i].load(Ordering::Relaxed);
    let [no_textures_at, state_at, playing, set_at, sets_at, set_stride, plane_stride, sets, planes] =
        std::array::from_fn(field);
    let p = player as *const u8;
    if p.is_null() {
        return result;
    }
    // SAFETY: the player the title passed, alive through its own call; the
    // offsets are the build's (`VideoPlanes`).
    let (no_textures, state) = unsafe { (p.add(no_textures_at).read(), p.add(state_at).read()) };
    if no_textures != 0 {
        darner_hle::texevents::video_skipped(VideoSkip::NoTextures);
        return result;
    }
    if usize::from(state) != playing {
        darner_hle::texevents::video_skipped(VideoSkip::NotPlaying);
        return result;
    }
    // SAFETY: as above.
    let set = unsafe { p.add(set_at).cast::<u32>().read_unaligned() };
    if set as usize >= sets {
        darner_hle::texevents::video_skipped(VideoSkip::SetIndex);
        return result;
    }
    let mut present = Vec::with_capacity(planes);
    for plane in 0..planes {
        // SAFETY: as above: the set's planes, 16 bytes each.
        let (buffer, allocate) = unsafe {
            let at = p.add(sets_at + set_stride * set as usize + plane_stride * plane);
            (at.cast::<u64>().read_unaligned(), at.add(8).cast::<u32>().read_unaligned())
        };
        if allocate != 0 && buffer != 0 {
            present.push((plane as u32, buffer as usize));
        }
    }
    darner_hle::texevents::video_written(pager_windows(), player as usize, set, &present);
    result
}

/// Detours the video player's write-back of a decoded frame's planes in
/// the image at `base`, if it is a build we have it for and the pager's
/// windows are known (`streamed_final` placed its detours: the plane
/// pointers are window-A addresses): each plane of the set just decoded
/// goes up whole into the host textures at its window-B address
/// (`darner_gpu::texevents`). Call after `streamed_final`, before the
/// title runs.
pub fn video_planes(blake3_hex: &str, base: usize) {
    let Some(v) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.video_planes) else {
        tracing::warn!("hook: none for this build (video planes): video planes get no statement of their write-back (texture events)");
        return;
    };
    if WINDOW_GLOBALS[0].load(Ordering::Relaxed) == 0 {
        tracing::warn!(
            "hook: tex_bink_writeback_frame_planes not placed: the pager's windows are not known; video \
             planes get no statement of their write-back (texture events)"
        );
        return;
    }
    let fields = [
        v.no_textures_at,
        v.state_at,
        usize::from(v.playing),
        v.set_at,
        v.sets_at,
        v.set_stride,
        v.plane_stride,
        v.sets as usize,
        v.planes as usize,
    ];
    for (slot, value) in VIDEO_FIELDS.iter().zip(fields) {
        slot.store(value, Ordering::Relaxed);
    }
    let f = &v.writeback;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe {
        darner_loader::detour(base + f.rva, f.entry, f.rip_relative, planes_written_back as *const () as usize, &WRITEBACK)
    } {
        Ok(()) => tracing::debug!("hook: tex_bink_writeback_frame_planes at title+{:#x} (texture events)", f.rva),
        Err(e) => tracing::warn!(
            "hook: tex_bink_writeback_frame_planes at title+{:#x} not placed: {e}; video planes get no \
             statement of their write-back (texture events)",
            f.rva
        ),
    }
}

/// TEMPORARY (phone audio): `aud_speech_line_play_q` and the two speech
/// prepares as they were.
#[cfg(feature = "diagnostics")]
static LINE_PLAY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_SOUND: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_WITH_DSP: AtomicUsize = AtomicUsize::new(0);

/// A title string of at most 96 bytes, or `-` for a null pointer.
#[cfg(feature = "diagnostics")]
fn title_str(at: usize) -> String {
    if at == 0 {
        return "-".into();
    }
    // SAFETY: a string the title reads in the same function.
    let bytes = (0..96).map(|i| unsafe { ((at + i) as *const u8).read() }).take_while(|&b| b != 0);
    String::from_utf8_lossy(&bytes.collect::<Vec<_>>()).into_owned()
}

/// In place of `aud_speech_line_play_q(line, params)`: the function, and a
/// line naming the line, its volume type and route, the player index the
/// route set, the result and the speech sound and owner it made, which the
/// prepare lines name.
#[cfg(feature = "diagnostics")]
extern "system" fn speech_line_play(line: usize, params: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { std::mem::transmute(LINE_PLAY.load(Ordering::Acquire)) };
    // SAFETY: the title's line and its sound parameters, which the function reads.
    let ((context, other, kind), route, player) = unsafe {
        let desc = ((line + 48) as *const usize).read();
        let names = if desc == 0 {
            ("-".to_string(), "-".to_string(), u32::MAX)
        } else {
            (
                title_str((desc as *const usize).read()),
                title_str(((desc + 8) as *const usize).read()),
                ((desc + 16) as *const u32).read(),
            )
        };
        (names, ((params + 96) as *const u32).read(), ((params + 404) as *const u8).read())
    };
    let result = original(line, params);
    // SAFETY: as above; the sound the function stored, live unless its state is 6.
    let (sound, owner) = unsafe {
        let sound = ((line + 24) as *const usize).read();
        let live = sound != 0 && ((sound + 532) as *const u32).read() != 6;
        (sound, if live { ((sound + 456) as *const usize).read() } else { 0 })
    };
    tracing::debug!(
        %context,
        %other,
        volume_type = kind,
        route = format_args!("{route:#010x}"),
        player,
        played = result as u8,
        sound = format_args!("{sound:#x}"),
        owner = format_args!("{owner:#x}"),
        "speech line"
    );
    result
}

/// The last result each speech owner's prepare gave, by function.
#[cfg(feature = "diagnostics")]
fn speech_prepared(which: &'static str, owner: usize, slot: usize, result: u32) {
    static LAST: std::sync::Mutex<Option<std::collections::HashMap<(&'static str, usize), u32>>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let before = last.get_or_insert_with(Default::default).insert((which, owner), result);
    if before != Some(result) {
        tracing::debug!(
            owner = format_args!("{owner:#x}"),
            slot = format_args!("{slot:#x}"),
            before = ?before,
            result,
            "speech {which}: result changed (0 ready, 1 pending, 2 failed)"
        );
    }
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_sound(owner: usize, slot: usize, a3: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(PREPARE_SOUND.load(Ordering::Acquire)) };
    let result = original(owner, slot, a3);
    speech_prepared("prepare", owner, slot, result as u32);
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_with_dsp(owner: usize, slot: usize, a3: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(PREPARE_WITH_DSP.load(Ordering::Acquire)) };
    let result = original(owner, slot, a3);
    speech_prepared("prepare with DSP presets", owner, slot, result as u32);
    result
}

/// TEMPORARY (phone audio): detours the title's speech line play and its
/// speech prepares, in a diagnostics build, to log what each line does.
/// Call before the title runs.
#[cfg(feature = "diagnostics")]
pub fn speech(blake3_hex: &str, base: usize) {
    let Some(s) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.speech) else {
        tracing::warn!("hook: none for this build (speech): no speech lines are logged");
        return;
    };
    let hooks: [(&str, darner_game::hooks::Function, usize, &AtomicUsize); 3] = [
        ("aud_speech_line_play_q", s.line_play, speech_line_play as *const () as usize, &LINE_PLAY),
        ("aud_speech_prepare_sound_q", s.prepare_sound, speech_prepare_sound as *const () as usize, &PREPARE_SOUND),
        ("aud_speech_prepare_with_dsp_q", s.prepare_with_dsp, speech_prepare_with_dsp as *const () as usize, &PREPARE_WITH_DSP),
    ];
    for (name, f, hook, original) in hooks {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (speech lines)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e} (speech lines)", f.rva),
        }
    }
}

static MAT_BUILD_HIT_REC_ORIG: AtomicUsize = AtomicUsize::new(0);
static MAT_PED_PATCH_ORIG: AtomicUsize = AtomicUsize::new(0);
static MAT_RESOLVE_TEX_FN: AtomicUsize = AtomicUsize::new(0);
static MAT_PED_HANDLE_IS_NULL_FN: AtomicUsize = AtomicUsize::new(0);
static MAT_PED_HANDLE_RESOLVE_FN: AtomicUsize = AtomicUsize::new(0);
static MAT_SHADER_TABLE_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static MAT_TEX_HEAP_BASE_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static MAT_ROUTE_IDX_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static MAT_HIT_RECORDS_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static MAT_GET_VEH_SHADER_FX_FN: AtomicUsize = AtomicUsize::new(0);
static MAT_GET_VEH_MOD_BY_CAT_FN: AtomicUsize = AtomicUsize::new(0);
static MAT_VEH_GET_PAINT_RGB_FN: AtomicUsize = AtomicUsize::new(0);

static VEH_PAINT_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<usize, [f32; 3]>>> =
    std::sync::OnceLock::new();
static PENDING_VEH_ROUTES: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<usize, Vec<usize>>>> =
    std::sync::OnceLock::new();

fn veh_paint_cache() -> &'static std::sync::Mutex<std::collections::HashMap<usize, [f32; 3]>> {
    VEH_PAINT_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::with_capacity(256)))
}

fn pending_veh_routes() -> &'static std::sync::Mutex<std::collections::HashMap<usize, Vec<usize>>> {
    PENDING_VEH_ROUTES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::with_capacity(64)))
}

#[inline]
fn pack_linear_rgb10(lin_rgb: [f32; 3]) -> u32 {
    let r10 = (lin_rgb[0].clamp(0.0, 1.0) * 1023.0).round() as u32;
    let g10 = (lin_rgb[1].clamp(0.0, 1.0) * 1023.0).round() as u32;
    let b10 = (lin_rgb[2].clamp(0.0, 1.0) * 1023.0).round() as u32;
    (r10 & 1023) | ((g10 & 1023) << 10) | ((b10 & 1023) << 20)
}

static PENDING_VEH_ROUTES_COUNT: AtomicUsize = AtomicUsize::new(0);

fn backfill_pending_vehicle_routes(dh_key: usize, lin_rgb: [f32; 3]) {
    if PENDING_VEH_ROUTES_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let routes = {
        let mut pending = pending_veh_routes().lock().unwrap_or_else(|e| e.into_inner());
        let removed = pending.remove(&dh_key);
        PENDING_VEH_ROUTES_COUNT.store(pending.len(), Ordering::Release);
        removed
    };
    if let Some(routes) = routes {
        let rgb10 = pack_linear_rgb10(lin_rgb);
        let mut patched = 0usize;
        for r in routes {
            if darner_gpu::rtxpt_v2::material_sidecar::patch_cbv_tint(r, rgb10) {
                patched += 1;
            }
        }
        if patched > 0 {
            static BACKFILL_LOG: AtomicU32 = AtomicU32::new(0);
            if BACKFILL_LOG.fetch_add(1, Ordering::Relaxed) < 12 {
                tracing::info!(
                    dh = format_args!("{dh_key:#x}"),
                    patched_routes = patched,
                    linear_rgb = ?lin_rgb,
                    "hook: backfilled delayed native vehicle paint RGB onto sidecar routes"
                );
            }
        }
    }
}

#[inline]
fn is_valid_user_ptr(addr: usize) -> bool {
    (0x1_0000..0x7FFF_FFFF_FFFF).contains(&addr) && (addr & 7) == 0
}

#[inline]
fn is_unset_veh_shader_rgb(rgb: [f32; 3]) -> bool {
    if !rgb.iter().all(|v| v.is_finite()) {
        return true;
    }
    let r = (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    r >= 253 && g <= 2 && (141..=145).contains(&b)
}

#[inline]
fn srgb_to_linear_f32(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
}

/// Resolves a live vehicle's primary paint RGB in linear space (`[0..1]`) from its `fwDrawData*`
/// (`dh` = `*(CVehicle + 0x28)` = `*(ctx + 0x08)` in `0x4EE0570`) and optional `CVehicle*` (`veh_opt`,
/// available in `0x22C3E0`). Checks `CCustomShaderEffectVehicle + 0x154` first (custom RGB paint),
/// then falls back to the equipped MetaVehicle primary paint swatch (`0xFDB5_08CB`).
///
/// # Safety
/// Caller must pass a valid live `fwDrawData*` (`dh`) for a vehicle (`etype == 1`) and, when
/// `Some`, its owning `CVehicle*`.
unsafe fn resolve_vehicle_primary_paint_linear(
    dh: *const u8,
    veh_opt: Option<*const u8>,
) -> Option<([f32; 3], &'static str)> {
    let dh_addr = dh as usize;
    if !is_valid_user_ptr(dh_addr) {
        return None;
    }
    let get_fx_addr = MAT_GET_VEH_SHADER_FX_FN.load(Ordering::Relaxed);
    if get_fx_addr != 0 {
        type GetFxFn = extern "system" fn(u64) -> u64;
        // SAFETY: `get_veh_shader_effect` (`0x4F5_6F90`) takes `fwDrawData*` (`dh`) directly and returns `CCustomShaderEffectVehicle*`.
        let get_fx: GetFxFn = unsafe { std::mem::transmute(get_fx_addr) };
        let fx = get_fx(dh_addr as u64) as usize;
        if is_valid_user_ptr(fx) {
            // SAFETY: `CCustomShaderEffectVehicle + 0x154` holds primary custom RGB `[f32; 3]` (`veh_shader_rgb`).
            let rgb = unsafe { *((fx + 0x154) as *const [f32; 3]) };
            if rgb.iter().all(|c| c.is_finite() && *c >= 0.0 && *c <= 1.05)
                && (rgb[0] > 0.001 || rgb[1] > 0.001 || rgb[2] > 0.001)
                && !is_unset_veh_shader_rgb(rgb)
            {
                return Some((
                    [
                        srgb_to_linear_f32(rgb[0]),
                        srgb_to_linear_f32(rgb[1]),
                        srgb_to_linear_f32(rgb[2]),
                    ],
                    "shader_fx",
                ));
            }
        }
    }

    let get_mod_addr = MAT_GET_VEH_MOD_BY_CAT_FN.load(Ordering::Relaxed);
    let get_rgb_addr = MAT_VEH_GET_PAINT_RGB_FN.load(Ordering::Relaxed);
    if let Some(veh) = veh_opt
        && is_valid_user_ptr(veh as usize)
        && get_mod_addr != 0
        && get_rgb_addr != 0
    {
        // SAFETY: `CVehicle + 0x9C` holds the live `u32` entity ID (`ped_entity_id`) in retail 1.0.2.1.
        let ent_id = unsafe { *(veh.add(0x9C) as *const u32) };
        if ent_id != 0 {
            type GetModByCatFn = extern "system" fn(*mut u32, u32, u32);
            type GetPaintRgbFn = extern "system" fn(u32, *mut u32, *mut u32, *mut u32) -> u8;
            // SAFETY: both RVAs (`0x124_4DC0`, `0x4AA_DA80`) are verified retail 1.0.2.1 read-only lookups.
            let get_mod: GetModByCatFn = unsafe { std::mem::transmute(get_mod_addr) };
            let get_rgb: GetPaintRgbFn = unsafe { std::mem::transmute(get_rgb_addr) };
            let mut item_hash: u32 = 0;
            // `0xFDB5_08CB` = `veh_paint_cat_primary`.
            get_mod(&mut item_hash, ent_id, 0xFDB5_08CB);
            if item_hash != 0 {
                let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                if get_rgb(item_hash, &mut r, &mut g, &mut b) != 0 {
                    let srgb = [
                        (r.min(255) as f32) / 255.0,
                        (g.min(255) as f32) / 255.0,
                        (b.min(255) as f32) / 255.0,
                    ];
                    return Some((
                        [
                            srgb_to_linear_f32(srgb[0]),
                            srgb_to_linear_f32(srgb[1]),
                            srgb_to_linear_f32(srgb[2]),
                        ],
                        "mod_swatch",
                    ));
                }
            }
        }
    }
    None
}

fn cache_vehicle_paint_if_needed(dh: *const u8, veh: *const u8) {
    let key = dh as usize;
    if !is_valid_user_ptr(key) {
        return;
    }
    let existing = {
        let cache = veh_paint_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache.get(&key).copied()
    };
    if let Some(lin_rgb) = existing {
        backfill_pending_vehicle_routes(key, lin_rgb);
        return;
    }
    // SAFETY: `dh` (`*(veh + 0x28)`) and `veh` are live pointers from `0x22C3E0` with `etype == 1`.
    if let Some((lin_rgb, source)) = unsafe { resolve_vehicle_primary_paint_linear(dh, Some(veh)) } {
        {
            let mut cache = veh_paint_cache().lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= 2048 {
                cache.clear();
            }
            cache.insert(key, lin_rgb);
        }
        backfill_pending_vehicle_routes(key, lin_rgb);
        static CACHE_LOG: AtomicU32 = AtomicU32::new(0);
        if CACHE_LOG.fetch_add(1, Ordering::Relaxed) < 16 {
            tracing::info!(
                dh = format_args!("{key:#x}"),
                source,
                linear_rgb = ?lin_rgb,
                "hook: cached native vehicle primary paint RGB (0x22C3E0)"
            );
        }
    } else {
        static CACHE_MISS_LOG: AtomicU32 = AtomicU32::new(0);
        if CACHE_MISS_LOG.fetch_add(1, Ordering::Relaxed) < 8 {
            // SAFETY: `veh` is a valid live `CVehicle*` from `0x22C3E0`.
            let ent_id = if is_valid_user_ptr(veh as usize) {
                unsafe { *(veh.add(0x9C) as *const u32) }
            } else {
                0
            };
            let mut item_hash: u32 = 0;
            let get_mod_addr = MAT_GET_VEH_MOD_BY_CAT_FN.load(Ordering::Relaxed);
            if ent_id != 0 && get_mod_addr != 0 {
                type GetModByCatFn = extern "system" fn(*mut u32, u32, u32);
                // SAFETY: verified retail read-only lookup (`0x124_4DC0`).
                let get_mod: GetModByCatFn = unsafe { std::mem::transmute(get_mod_addr) };
                get_mod(&mut item_hash, ent_id, 0xFDB5_08CB);
            }
            let mut fx_rgb = [-1.0f32; 3];
            let mut fx_rgb2 = [-1.0f32; 3];
            let get_fx_addr = MAT_GET_VEH_SHADER_FX_FN.load(Ordering::Relaxed);
            if get_fx_addr != 0 {
                type GetFxFn = extern "system" fn(u64) -> u64;
                // SAFETY: verified retail `get_veh_shader_effect` (`0x4F5_6F90`).
                let get_fx: GetFxFn = unsafe { std::mem::transmute(get_fx_addr) };
                let fx = get_fx(key as u64) as usize;
                if is_valid_user_ptr(fx) {
                    // SAFETY: `+0x154` / `+0x20C` (stride `0xB8` from `+0x128`) are `CCustomShaderEffectVehicle` primary/secondary RGB.
                    fx_rgb = unsafe { *((fx + 0x154) as *const [f32; 3]) };
                    fx_rgb2 = unsafe { *((fx + 0x20C) as *const [f32; 3]) };
                }
            }
            tracing::info!(
                dh = format_args!("{key:#x}"),
                veh = format_args!("{:#x}", veh as usize),
                ent_id,
                item_hash = format_args!("{item_hash:#x}"),
                fx_rgb = ?fx_rgb,
                fx_rgb2 = ?fx_rgb2,
                "hook: resolve_vehicle_primary_paint_linear returned None (0x22C3E0)"
            );
        }
    }
}

/// Resolves a ped `comp_table` texture handle (`+0x00` diffuse, `+0x08` 2D palette, `+0x18` alt diffuse)
/// into `(srv_slot, desc_ptr, tex_height)` using the exact two retail helpers called by `0x006A87C0`.
///
/// # Safety
/// Caller must guarantee `handle` comes from a valid live ped component entry and `tex_heap_base` is valid.
unsafe fn resolve_ped_comp_handle_srv(handle: u64, tex_heap_base: usize) -> (u32, usize, u16) {
    if handle == 0 || tex_heap_base == 0 {
        return (0, 0, 0);
    }
    let is_null_addr = MAT_PED_HANDLE_IS_NULL_FN.load(Ordering::Relaxed);
    let resolve_addr = MAT_PED_HANDLE_RESOLVE_FN.load(Ordering::Relaxed);
    if is_null_addr == 0 || resolve_addr == 0 {
        return (0, 0, 0);
    }
    type IsNullFn = extern "system" fn(u64) -> u8;
    type ResolveFn = extern "system" fn(u64) -> *const u8;
    // SAFETY: both addresses are verified retail functions with these exact ABIs (`0x006A87EB`, `0x006A87F7`).
    let is_null_fn: IsNullFn = unsafe { std::mem::transmute(is_null_addr) };
    if is_null_fn(handle) != 0 {
        return (0, 0, 0);
    }
    // SAFETY: `is_null_fn(handle) == 0` guarantees `resolve_fn` returns a valid `grcTexture*`.
    let resolve_fn: ResolveFn = unsafe { std::mem::transmute(resolve_addr) };
    let tex = resolve_fn(handle);
    let tex_addr = tex as usize;
    if tex_addr < 0x1_0000 || (tex_addr & 7) != 0 {
        return (0, 0, 0);
    }
    // SAFETY: `grcTexture` layout (`+0x3A` u16 height, `+0x28` view ptr, `view + 0x18` descriptor ptr) verified in `0x006A87FC`.
    unsafe {
        let tex_h = *(tex.add(0x3A) as *const u16);
        let view = *(tex.add(0x28) as *const *const u8);
        let view_addr = view as usize;
        if view_addr < 0x1_0000 || (view_addr & 7) != 0 {
            return (0, 0, tex_h);
        }
        let desc_ptr = *(view.add(0x18) as *const usize);
        if desc_ptr <= tex_heap_base {
            return (0, 0, tex_h);
        }
        let slot = ((desc_ptr - tex_heap_base) >> 5) as u32;
        if (16..1_000_000).contains(&slot) {
            (slot, desc_ptr, tex_h)
        } else {
            (0, 0, tex_h)
        }
    }
}

extern "system" fn mat_build_hit_record_detour(
    ctx: *const u8,
    out_rec: *mut u8,
    mask_a: u32,
    mask_b: u32,
    vb_srv_extra: u32,
    flag: u8,
) {
    type Original = extern "system" fn(*const u8, *mut u8, u32, u32, u32, u8);
    // SAFETY: `MAT_BUILD_HIT_REC_ORIG` holds the original `0x4EE0570` trampoline with this 6-arg ABI.
    let original: Original = unsafe { std::mem::transmute(MAT_BUILD_HIT_REC_ORIG.load(Ordering::Acquire)) };
    original(ctx, out_rec, mask_a, mask_b, vb_srv_extra, flag);

    if !darner_gpu::rtxpt_v2::is_enabled() || ctx.is_null() || out_rec.is_null() {
        return;
    }
    let resolve_addr = MAT_RESOLVE_TEX_FN.load(Ordering::Relaxed);
    let table_global = MAT_SHADER_TABLE_GLOBAL.load(Ordering::Relaxed);
    let heap_global = MAT_TEX_HEAP_BASE_GLOBAL.load(Ordering::Relaxed);
    let route_global = MAT_ROUTE_IDX_GLOBAL.load(Ordering::Relaxed);
    let recs_global = MAT_HIT_RECORDS_GLOBAL.load(Ordering::Relaxed);
    if resolve_addr == 0 || table_global == 0 || heap_global == 0 || route_global == 0 {
        return;
    }

    // SAFETY: all addresses are verified retail globals and `0x4EE0570` just validated `ctx` & filled `out_rec`.
    unsafe {
        let entity = *(ctx.add(0x08) as *const *const u8);
        let recs_base = if recs_global != 0 { *(recs_global as *const usize) } else { 0 };
        let rec_addr = out_rec as usize;
        let in_hit_table = recs_base != 0
            && rec_addr >= recs_base
            && (rec_addr - recs_base) < 16384 * 0x74
            && (rec_addr - recs_base).is_multiple_of(0x74);
        let route_idx = if in_hit_table {
            (rec_addr - recs_base) / 0x74
        } else {
            if entity.is_null() {
                return;
            }
            usize::from(*(route_global as *const u16)) & 0x3FFF
        };
        let out_rec_38 = *(out_rec.add(0x38) as *const u32);
        let diffuse_srv = (*(out_rec.add(0x34) as *const u32)) & 0x07FF_FFFF;
        let tex_heap_base = *(heap_global as *const usize);

        let entity_type = if !entity.is_null() { *entity.add(0x138) } else { 0xFF };
        let ped_table_offsets: Option<(usize, usize)> = if entity.is_null() {
            None
        } else {
            match entity_type {
                0 | 0x15 => Some((0x5C0, 0x868)),
                0x12 => Some((0x4C0, 0x768)),
                0x13 => Some((0x660, 0x908)),
                _ => None,
            }
        };
        let is_ped_entity = ped_table_offsets.is_some();
        let ctx_flags = *(ctx.add(0x8C) as *const u32);
        let mut ped_tint_srv = 0u32;
        let mut raw_ped_rows = 0x00FF_FFFFu32;
        let mut pal_desc_ptr = 0usize;
        let mut comp_table: *const u8 = std::ptr::null();
        let mut comp_count: usize = 0;
        let comp_idx = usize::from(*ctx.add(0x92));
        if let Some((tbl_off, cnt_off)) = ped_table_offsets
            && tex_heap_base != 0
        {
            comp_table = *(entity.add(tbl_off) as *const *const u8);
            comp_count = (*(entity.add(cnt_off) as *const u32) as usize).min(64);
            if !comp_table.is_null() && comp_idx < comp_count && !(ctx_flags == 0x1 && comp_idx == 0) {
                let candidate_rows = (*(comp_table.add(comp_idx * 0x80 + 0x54) as *const u32)) & 0x00FF_FFFF;
                if (candidate_rows & 0xFF) != 0xFF {
                    raw_ped_rows = candidate_rows;
                }
            }
            let ped_pal_tex = *(ctx.add(0x70) as *const *const u8);
            let pal_addr = ped_pal_tex as usize;
            if pal_addr >= 0x1_0000 && (pal_addr & 7) == 0 {
                let h = *(ped_pal_tex.add(0x3A) as *const u16);
                let view = *(ped_pal_tex.add(0x28) as *const *const u8);
                let view_addr = view as usize;
                if h > 1 && view_addr >= 0x1_0000 && (view_addr & 7) == 0 {
                    let desc_ptr = *(view.add(0x18) as *const usize);
                    if desc_ptr > tex_heap_base {
                        let slot = ((desc_ptr - tex_heap_base) >> 5) as u32;
                        if (36..1_000_000).contains(&slot) {
                            ped_tint_srv = slot;
                            pal_desc_ptr = desc_ptr;
                        }
                    }
                }
            }
            if ped_tint_srv == 0 {
                let rec_srv = (*(out_rec.add(0x3C) as *const u32)) & 0x07FF_FFFF;
                if (36..1_000_000).contains(&rec_srv) {
                    ped_tint_srv = rec_srv;
                    pal_desc_ptr = tex_heap_base + (rec_srv as usize) * 32;
                }
            }
        }

        let match_ped_comp_rows = |want_diff: u32, want_tint: u32| -> Option<(u32, u32, usize)> {
            if comp_table.is_null() || comp_count == 0 || tex_heap_base == 0 {
                return None;
            }
            let mut tint_only_hit: Option<(u32, u32, usize)> = None;
            for ci in 0..comp_count {
                let entry_ptr = comp_table.add(ci * 0x80);
                let rows = (*(entry_ptr.add(0x54) as *const u32)) & 0x00FF_FFFF;
                if (rows & 0xFF) == 0xFF {
                    continue;
                }
                let pal_hndl = *(entry_ptr.add(0x08) as *const u64);
                let (c_pal_srv, c_pal_desc, c_pal_h) = resolve_ped_comp_handle_srv(pal_hndl, tex_heap_base);
                if c_pal_srv < 36 || (c_pal_h != 0 && c_pal_h <= 1) {
                    continue;
                }
                let diff_hndl0 = *(entry_ptr.add(0x00) as *const u64);
                let diff_hndl1 = *(entry_ptr.add(0x18) as *const u64);
                let (c_diff0, _, _) = resolve_ped_comp_handle_srv(diff_hndl0, tex_heap_base);
                let (c_diff1, _, _) = resolve_ped_comp_handle_srv(diff_hndl1, tex_heap_base);
                if want_diff >= 36 && (c_diff0 == want_diff || c_diff1 == want_diff) {
                    return Some((rows, c_pal_srv, c_pal_desc));
                }
                if want_tint >= 36 && c_pal_srv == want_tint && tint_only_hit.is_none() {
                    tint_only_hit = Some((rows, c_pal_srv, c_pal_desc));
                }
            }
            tint_only_hit
        };

        let mirror_ped_pal = |srv: u32, desc: usize| {
            if srv < 36 || desc == 0 {
                return;
            }
            static MIRRORED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
            let first = {
                let mut seen = MIRRORED.lock().unwrap_or_else(|e| e.into_inner());
                if seen.contains(&srv) {
                    false
                } else {
                    if seen.len() < 128 {
                        seen.push(srv);
                    }
                    true
                }
            };
            if first {
                let _ = darner_gpu::descriptor::ensure_shader_view_mirrored(desc as u64, true);
            }
        };

        if (ctx_flags & 0x138) != 0 {
            if is_ped_entity
                && ((raw_ped_rows & 0xFF) == 0xFF || ped_tint_srv < 36)
                && let Some((rows, srv, desc)) = match_ped_comp_rows(diffuse_srv, ped_tint_srv)
            {
                raw_ped_rows = rows;
                ped_tint_srv = srv;
                pal_desc_ptr = desc;
            }
            let valid_ped_tint = is_ped_entity && ped_tint_srv >= 36 && (raw_ped_rows & 0xFF) != 0xFF;
            let mut flags = 1u32;
            if is_ped_entity {
                flags |= 1 << 6;
            }
            if valid_ped_tint {
                mirror_ped_pal(ped_tint_srv, pal_desc_ptr);
                flags |= (1 << 4) | ((raw_ped_rows & 0x00FF_FFFF) << 8);
            }
            darner_gpu::rtxpt_v2::material_sidecar::publish(
                route_idx,
                darner_gpu::rtxpt_v2::material_sidecar::RageMaterialSidecar {
                    tint_srv: if valid_ped_tint { ped_tint_srv } else { 0 },
                    diffuse_srv_check: diffuse_srv,
                    pbr_packed0: flags,
                    ..Default::default()
                },
            );
            return;
        }

        let shader = *(ctx as *const *const u8);
        let table = *(table_global as *const *const u8);
        if shader.is_null() || table.is_null() || tex_heap_base == 0 {
            return;
        }
        let def = *(shader as *const *const u8);
        if def.is_null() {
            return;
        }
        let type_id = *(def.add(0xD14) as *const u16);
        let inner = *(def as *const *const u8);
        let shader_params = *(shader.add(0x10) as *const *const u8);
        if inner.is_null() || shader_params.is_null() {
            return;
        }
        let param_count = usize::from(*inner.add(0x04));
        let param_descs = *(inner.add(0x50) as *const *const u8);
        if param_count == 0 || param_descs.is_null() {
            return;
        }

        let entry = table.add(usize::from(type_id) * 0x30);
        let entry_flags = *(entry as *const u32);
        let schema_kind = entry_flags & 3;
        let draw_bucket_mask = *(shader.add(0x3C) as *const u32);
        let out_rec_word0 = *(out_rec as *const u32);
        let raw_cutoff = *(out_rec.add(0x54) as *const f32);
        let has_alpha_cutoff = raw_cutoff > 0.0 && raw_cutoff.is_finite();
        // Pure forward alpha/glass shader (`RB_ALPHA` bit 1 or `RB_GLASS` bucket 4 without `RB_OPAQUE` bit 0
        // and without an alpha-test cutout threshold — `RB_ALPHA` tree foliage uses `raw_cutoff > 0`)
        // or RAGE native transparent-glass sentinel bit 14 (`word0 & 0x4000`, set from `entry_flags & 0x18000` in `0x4EE0570`).
        let is_alpha_glass = (!has_alpha_cutoff
            && (draw_bucket_mask & 1) == 0
            && (draw_bucket_mask & 0x12) != 0)
            || ((out_rec_word0 & 0x4000) != 0);
        type ResolveTex = extern "system" fn(*const u8, u16) -> *const u8;
        let resolve_tex: ResolveTex = std::mem::transmute(resolve_addr);

        let resolve_slot = |byte_off: usize| -> u32 {
            let idx = usize::from(*entry.add(byte_off));
            if idx == 0 || idx > param_count {
                return 0;
            }
            let pdesc = param_descs.add(idx * 16);
            if *pdesc.sub(4) != 0 {
                return 0;
            }
            let data_off = *(pdesc.sub(8) as *const u16);
            let tex = resolve_tex(shader_params, data_off);
            let tex_addr = tex as usize;
            if tex_addr < 0x1_0000 || (tex_addr & 7) != 0 {
                return 0;
            }
            let desc_ptr = *(tex.add(0x18) as *const usize);
            if desc_ptr <= tex_heap_base {
                return 0;
            }
            let slot = ((desc_ptr - tex_heap_base) >> 5) as u32;
            if (16..1_000_000).contains(&slot) { slot } else { 0 }
        };

        let bump_srv = resolve_slot(0x09);
        let s0 = resolve_slot(0x0A);
        let is_veh_schema1 = schema_kind == 1 && !is_ped_entity;
        let is_world_schema0 = schema_kind == 0 && !is_ped_entity && entity_type != 1;
        let diff_fmt = if (is_veh_schema1 || is_world_schema0) && diffuse_srv >= 36 {
            darner_gpu::descriptor::shader_view_dxgi_format(
                (tex_heap_base + (diffuse_srv as usize) * 32) as u64,
            )
        } else {
            None
        };
        // Vehicle chrome/trim shaders (`entity_type == 1 && schema_kind == 1`, e.g. wheel rims & fender trim)
        // have no albedo texture, so RAGE's first texture slot (`diffuse_srv`) binds a linear non-sRGB normal
        // or PRM mask map. On world/prop `schema_kind == 0`, detect genuine 2-channel BC5/R8G8/R16G16 mask
        // maps cleanly via their exact DXGI format instead of guessing from `tc.b == 0` in HLSL!
        let is_two_ch_linear_fmt = |fmt: u32| matches!(fmt, 33..=38 | 48..=52 | 82..=84);
        let diff_is_non_albedo = diffuse_srv >= 16
            && (diffuse_srv == bump_srv
                || diffuse_srv == s0
                || (is_veh_schema1
                    && diff_fmt.is_some_and(|fmt| !darner_gpu::descriptor::is_srgb_dxgi_format(fmt)))
                || (is_world_schema0 && diff_fmt.is_some_and(is_two_ch_linear_fmt)));
        // World/prop `schema_kind == 0` sRGB diffuse texture with a multi-bit alpha channel (`BC2`/`BC3`/`BC7`/`RGBA8`):
        // GTA VI encodes glass bottle opacity (`diffuse.a < 0.85`) directly in `diffuse.a` even on `OPAQUE` BLAS
        // geometry (`rawCutoff == 0`), so shadow rays check `diffuse.a` only when this format flag is set.
        let has_diffuse_alpha = is_world_schema0
            && diff_fmt.is_some_and(|fmt| {
                darner_gpu::descriptor::is_srgb_dxgi_format(fmt)
                    && darner_gpu::descriptor::has_multi_bit_alpha_dxgi_format(fmt)
            });
        let spec_srv = if s0 != 0 && (s0 != diffuse_srv || diff_is_non_albedo) {
            s0
        } else {
            resolve_slot(0x0E)
        };
        let spec2_srv = if spec_srv == s0 { resolve_slot(0x0E) } else { 0 };
        let emissive_srv = if schema_kind == 0 { resolve_slot(0x0B) } else { 0 };
        let shader_tint_srv = resolve_slot(0x2D);
        let mut tint_srv = if ped_tint_srv >= 36 {
            ped_tint_srv
        } else if shader_tint_srv >= 36 {
            pal_desc_ptr = tex_heap_base + (shader_tint_srv as usize) * 32;
            shader_tint_srv
        } else {
            0
        };

        let ctx_94 = *(ctx.add(0x94) as *const u32);
        let studio_off = ctx_94 & 0x00FF_FFFF;
        let is_studio_ped = is_ped_entity
            && schema_kind == 3
            && (ctx_flags & 2) != 0
            && ctx_94 != 0xFFFF_FFFF
            && out_rec_38 == studio_off
            && (studio_off as usize) + 3840 <= 4_915_200;

        if is_ped_entity
            && !is_studio_ped
            && ((raw_ped_rows & 0xFF) == 0xFF || tint_srv < 36)
            && let Some((rows, srv, desc)) = match_ped_comp_rows(diffuse_srv, tint_srv)
        {
            raw_ped_rows = rows;
            if srv >= 36 {
                tint_srv = srv;
                pal_desc_ptr = desc;
            }
        }
        let effective_ped_tint = is_ped_entity && !is_studio_ped && tint_srv >= 36 && (raw_ped_rows & 0xFF) != 0xFF;
        if effective_ped_tint {
            mirror_ped_pal(tint_srv, pal_desc_ptr);
        }

        let mut flags = 1u32;
        if bump_srv != 0 {
            flags |= 1 << 1;
        }
        if spec_srv != 0 {
            flags |= 1 << 2;
        }
        if emissive_srv != 0 {
            flags |= 1 << 3;
        }
        if is_ped_entity {
            flags |= 1 << 6;
        }
        if is_studio_ped {
            flags |= 1 << 5;
            static ONCE_SP: std::sync::Once = std::sync::Once::new();
            ONCE_SP.call_once(|| {
                tracing::info!(route_idx, studio_off, diffuse_srv, type_id, "hook: first StudioPed material captured (0x4EE0570)");
            });
        } else if effective_ped_tint {
            flags |= (1 << 4) | ((raw_ped_rows & 0x00FF_FFFF) << 8);
            static ONCE_PT: std::sync::Once = std::sync::Once::new();
            ONCE_PT.call_once(|| {
                tracing::info!(route_idx, tint_srv, raw_ped_rows = format_args!("{raw_ped_rows:#x}"), diffuse_srv, "hook: first ped 2D TintPaletteTex captured (0x4EE0570)");
            });
        }

        // Capture live RGB10 CBV tint for ped hair dye (`[ctx + 0x38]`: `[0..3]` root RGB, `[4..7]` tip RGB).
        let mut out_spec2 = spec2_srv;
        let mut missed_veh_dh: usize = 0;
        let rec_cutoff = *(out_rec.add(0x54) as *const f32);
        if is_ped_entity
            && !is_studio_ped
            && !effective_ped_tint
            && (diffuse_srv == 0 || (rec_cutoff.is_finite() && rec_cutoff > 0.0))
        {
            let hair_cbv = *(ctx.add(0x38) as *const *const f32);
            let haddr = hair_cbv as usize;
            if (0x1_0000..0x7FFF_FFFF_FFFF).contains(&haddr) && (haddr & 3) == 0 {
                let c0 = [*hair_cbv.add(0), *hair_cbv.add(1), *hair_cbv.add(2)];
                let c1 = [*hair_cbv.add(4), *hair_cbv.add(5), *hair_cbv.add(6)];
                if c0.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                    && c1.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                {
                    let tr = c0[0].max(c1[0]);
                    let tg = c0[1].max(c1[1]);
                    let tb = c0[2].max(c1[2]);
                    let tmax = tr.max(tg).max(tb);
                    if tmax > 0.002 && tmax <= 1.0 {
                        let r10 = (tr.clamp(0.0, 1.0) * 1023.0).round() as u32;
                        let g10 = (tg.clamp(0.0, 1.0) * 1023.0).round() as u32;
                        let b10 = (tb.clamp(0.0, 1.0) * 1023.0).round() as u32;
                        out_spec2 = (r10 & 1023) | ((g10 & 1023) << 10) | ((b10 & 1023) << 20);
                        flags |= 1 << 7;
                        static ONCE_HAIR: std::sync::Once = std::sync::Once::new();
                        ONCE_HAIR.call_once(|| {
                            tracing::info!(route_idx, diffuse_srv, rgb = ?[tr, tg, tb], "hook: first ped hair dye CBV captured (0x4EE0570)");
                        });
                    }
                }
            }
        } else if !is_ped_entity
            && (schema_kind == 1 || type_id == 478 || (entity_type == 1 && diffuse_srv == 31))
        {
            let cached = {
                let cache = veh_paint_cache().lock().unwrap_or_else(|e| e.into_inner());
                cache.get(&(entity as usize)).copied()
            };
            let resolved = cached
                .map(|c| (c, "cached"))
                .or_else(|| resolve_vehicle_primary_paint_linear(entity, None));
            if let Some((lin_rgb, source)) = resolved {
                out_spec2 = pack_linear_rgb10(lin_rgb);
                flags |= 1 << 7;
                static VEH_LOG_COUNT: AtomicU32 = AtomicU32::new(0);
                if VEH_LOG_COUNT.fetch_add(1, Ordering::Relaxed) < 6 {
                    tracing::info!(
                        route_idx,
                        entity_type,
                        type_id,
                        schema_kind,
                        diffuse_srv,
                        source,
                        linear_rgb = ?lin_rgb,
                        "hook: native vehicle paint RGB captured (0x4EE0570)"
                    );
                }
            } else {
                missed_veh_dh = entity as usize;
                static VEH_MISS_LOG: AtomicU32 = AtomicU32::new(0);
                if VEH_MISS_LOG.fetch_add(1, Ordering::Relaxed) < 6 {
                    tracing::info!(
                        route_idx,
                        entity = format_args!("{:#x}", entity as usize),
                        entity_type,
                        type_id,
                        schema_kind,
                        diffuse_srv,
                        "hook: vehicle paint lookup missed (0x4EE0570)"
                    );
                }
            }
        }

        darner_gpu::rtxpt_v2::material_sidecar::publish(
            route_idx,
            darner_gpu::rtxpt_v2::material_sidecar::RageMaterialSidecar {
                bump_srv,
                spec_srv,
                emissive_srv,
                spec2_srv: out_spec2,
                tint_srv: if is_studio_ped {
                    studio_off
                } else if effective_ped_tint {
                    tint_srv
                } else {
                    0
                },
                shader_type_flags: u32::from(type_id)
                    | ((schema_kind & 3) << 16)
                    | (u32::from(is_alpha_glass) << 18)
                    | (u32::from(diff_is_non_albedo) << 19)
                    | (u32::from(has_diffuse_alpha) << 20),
                pbr_packed0: flags,
                diffuse_srv_check: diffuse_srv,
            },
        );
        if missed_veh_dh != 0 {
            let late_hit = {
                let cache = veh_paint_cache().lock().unwrap_or_else(|e| e.into_inner());
                cache.get(&missed_veh_dh).copied()
            };
            if let Some(lin_rgb) = late_hit {
                darner_gpu::rtxpt_v2::material_sidecar::patch_cbv_tint(route_idx, pack_linear_rgb10(lin_rgb));
            } else {
                let mut pending = pending_veh_routes().lock().unwrap_or_else(|e| e.into_inner());
                if pending.len() >= 512 {
                    pending.clear();
                }
                let list = pending.entry(missed_veh_dh).or_default();
                if list.len() < 64 && !list.contains(&route_idx) {
                    list.push(route_idx);
                }
                PENDING_VEH_ROUTES_COUNT.store(pending.len(), Ordering::Release);
            }
        }

        static LOG_COUNT: AtomicU64 = AtomicU64::new(0);
        let n = LOG_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n == 2048 || n == 32768 {
            let (writes, with_bump, with_spec, with_emissive, with_ped_tint, with_studio_ped, with_cbv_tint) =
                darner_gpu::rtxpt_v2::material_sidecar::stats();
            tracing::info!(
                writes,
                with_bump,
                with_spec,
                with_emissive,
                with_ped_tint,
                with_studio_ped,
                with_cbv_tint,
                sample_route = route_idx,
                sample_type_id = type_id,
                sample_diff = diffuse_srv,
                "hook: RTXPT v2 material sidecar capture stats (0x4EE0570)"
            );
        }
    }
}

extern "system" fn mat_ped_patch_hit_record_detour(
    hit_rec: *mut u8,
    table: *const u8,
    count: u32,
    packed: u32,
) {
    type Original = extern "system" fn(*mut u8, *const u8, u32, u32);
    // SAFETY: `MAT_PED_PATCH_ORIG` holds the original `0x006A87C0` trampoline with this 4-arg ABI.
    let original: Original = unsafe { std::mem::transmute(MAT_PED_PATCH_ORIG.load(Ordering::Acquire)) };
    original(hit_rec, table, count, packed);

    if !darner_gpu::rtxpt_v2::is_enabled() || hit_rec.is_null() || table.is_null() {
        return;
    }
    let comp_idx = ((packed >> 16) & 0xFF) as usize;
    if comp_idx >= count as usize {
        return;
    }
    let recs_global = MAT_HIT_RECORDS_GLOBAL.load(Ordering::Relaxed);
    let route_global = MAT_ROUTE_IDX_GLOBAL.load(Ordering::Relaxed);
    // SAFETY: `0x006A87C0` just validated `hit_rec` and `table[comp_idx]`, and both globals are verified retail addresses.
    unsafe {
        let raw_ped_rows = (*(table.add(comp_idx * 0x80 + 0x54) as *const u32)) & 0x00FF_FFFF;
        let diffuse_srv = (*(hit_rec.add(0x34) as *const u32)) & 0x07FF_FFFF;
        let tint_srv = (*(hit_rec.add(0x3C) as *const u32)) & 0x07FF_FFFF;
        if !(36..1_000_000).contains(&tint_srv) || (raw_ped_rows & 0xFF) == 0xFF {
            return;
        }
        let heap_global = MAT_TEX_HEAP_BASE_GLOBAL.load(Ordering::Relaxed);
        if heap_global != 0 {
            let tex_heap_base = *(heap_global as *const usize);
            if tex_heap_base != 0 {
                let _ = darner_gpu::descriptor::ensure_shader_view_mirrored(
                    (tex_heap_base + (tint_srv as usize) * 32) as u64,
                    false,
                );
            }
        }
        let recs_base = if recs_global != 0 { *(recs_global as *const usize) } else { 0 };
        let rec_addr = hit_rec as usize;
        let route_idx = if recs_base != 0
            && rec_addr >= recs_base
            && (rec_addr - recs_base) < 16384 * 0x74
            && (rec_addr - recs_base).is_multiple_of(0x74)
        {
            (rec_addr - recs_base) / 0x74
        } else if route_global != 0 {
            usize::from(*(route_global as *const u16)) & 0x3FFF
        } else {
            return;
        };
        darner_gpu::rtxpt_v2::material_sidecar::patch_ped_tint(
            route_idx,
            diffuse_srv,
            tint_srv,
            raw_ped_rows,
        );
    }
}

/// Installs the `0x4EE0570` / `0x006A87C0` material sidecar capture detours whenever RTXPT v2 is armed
/// (including live-suite runs that start in stock and switch to RTXPT v2 mid-session).
pub fn material_sidecar(blake3_hex: &str, base: usize) {
    if !darner_gpu::rtxpt_v2::is_armed() {
        return;
    }
    let Some(m) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.material_sidecar) else {
        tracing::warn!("hook: none for this build (material_sidecar)");
        return;
    };
    MAT_RESOLVE_TEX_FN.store(base + m.resolve_tex_rva, Ordering::Release);
    MAT_PED_HANDLE_IS_NULL_FN.store(base + m.ped_handle_is_null_rva, Ordering::Release);
    MAT_PED_HANDLE_RESOLVE_FN.store(base + m.ped_handle_resolve_rva, Ordering::Release);
    MAT_SHADER_TABLE_GLOBAL.store(base + m.shader_table_global, Ordering::Release);
    MAT_TEX_HEAP_BASE_GLOBAL.store(base + m.tex_heap_base_global, Ordering::Release);
    MAT_ROUTE_IDX_GLOBAL.store(base + m.route_idx_global, Ordering::Release);
    MAT_HIT_RECORDS_GLOBAL.store(base + m.hit_records_global, Ordering::Release);
    MAT_GET_VEH_SHADER_FX_FN.store(base + m.get_veh_shader_effect_rva, Ordering::Release);
    MAT_GET_VEH_MOD_BY_CAT_FN.store(base + m.get_veh_mod_by_cat_rva, Ordering::Release);
    MAT_VEH_GET_PAINT_RGB_FN.store(base + m.veh_get_paint_item_rgb_rva, Ordering::Release);

    let hooks = [
        (
            "rt_build_hit_record",
            m.build_hit_record,
            mat_build_hit_record_detour as *const () as usize,
            &MAT_BUILD_HIT_REC_ORIG,
        ),
        (
            "rt_patch_ped_hit_record",
            m.ped_patch_hit_record,
            mat_ped_patch_hit_record_detour as *const () as usize,
            &MAT_PED_PATCH_ORIG,
        ),
    ];
    for (name, f, hook, original) in hooks {
        // SAFETY: verified retail image hash mapped at `base`, before title code starts.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::info!("hook: {name} at title+{:#x} (RTXPT v2 material sidecar)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva),
        }
    }
}

// --- Native GTA VI `SceneBVH` Quality & HD LOD0 Promotion (RTXPT v2) ---

static BVH_BUDGET_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_SCENE_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_ADD_ENTITY_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_COLLECT_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_VEHICLE_COLLECT_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_UNIFIED_MODE: AtomicU32 = AtomicU32::new(0);
static BVH_FORCE_ALWAYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BVH_TARGET_TIER: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_ENTITY_CAP: AtomicU32 = AtomicU32::new(0);
static BVH_STOCK_SOFT_CAP: AtomicU32 = AtomicU32::new(0);
static BVH_APPLIED_PT_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0); // 0=unset, 1=stock, 2=pt
static BVH_CFG_SNAPSHOTS: std::sync::Mutex<Option<([u8; 0x170], [u8; 0x170])>> = std::sync::Mutex::new(None);
static BVH_CODE_PATCHES: std::sync::OnceLock<Vec<(usize, &'static [u8], &'static [u8])>> = std::sync::OnceLock::new();
static BVH_CODE_PATCHES_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline]
fn bvh_tweaks_active() -> bool {
    BVH_UNIFIED_MODE.load(Ordering::Relaxed) != 0
        && (BVH_FORCE_ALWAYS.load(Ordering::Relaxed) || darner_gpu::rtxpt_v2::is_enabled())
}

fn sync_bvh_code_patches(want_pt: bool) {
    let Some(patches) = BVH_CODE_PATCHES.get() else {
        return;
    };
    let cur = BVH_CODE_PATCHES_ACTIVE.load(Ordering::Acquire);
    if cur == want_pt {
        return;
    }
    let mut all_ok = true;
    for &(addr, old, new) in patches {
        let (from, to) = if want_pt { (old, new) } else { (new, old) };
        // SAFETY: called strictly on the single BVH render thread inside `bvh_scene_collect_detour`
        // before `original(scene)` kicks that frame's collect jobs, on verified retail RVAs.
        if let Err(e) = unsafe { darner_loader::patch(addr, from, to) } {
            tracing::warn!(addr = format_args!("{addr:#x}"), want_pt, error = %e, "hook: live BVH code patch toggle failed");
            all_ok = false;
        }
    }
    if all_ok {
        BVH_CODE_PATCHES_ACTIVE.store(want_pt, Ordering::Release);
    }
}
static BVH_PASS1_GLASS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static BVH_USE_PREBUILT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);
static BVH_GRID_CELL_M_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_PROXY_FLAGS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);
static BVH_IMPOSTOR_CULL_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_DYN_CULL_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_INTERIOR_CULL_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_INTERIOR_CULL_FLAG_ADDR: AtomicUsize = AtomicUsize::new(0);
static BVH_MAIN_SCENE_PTR: AtomicUsize = AtomicUsize::new(0);
static BVH_CONFIG_AT: AtomicUsize = AtomicUsize::new(0);
static BVH_PREBUILT_ENABLE: AtomicUsize = AtomicUsize::new(0);
static BVH_ARENA_BYTES_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static BVH_DYN_VB_BYTES_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static BVH_STATIC_SCALE_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static BVH_MAP_LOD_CAP_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static BVH_LOD0_VEHICLE: AtomicU64 = AtomicU64::new(0);
static BVH_LOD0_PED: AtomicU64 = AtomicU64::new(0);
static BVH_LOD0_COMP: AtomicU64 = AtomicU64::new(0);
static BVH_VEH_COLLECT_LOD0: AtomicU64 = AtomicU64::new(0);
static BVH_CLUTTER_PROMOTE_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BVH_CLUTTER_INIT_RT_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_CLUTTER_PHASE_VIS_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_CLUTTER_GET_DRAWABLE_FN: AtomicUsize = AtomicUsize::new(0);
static BVH_CLUTTER_RT_SHADER_IDX_FN: AtomicUsize = AtomicUsize::new(0);
static BVH_CLUTTER_PROMOTED_MODELS: AtomicU64 = AtomicU64::new(0);
static BVH_CLUTTER_PROMOTED_ENTITIES: AtomicU64 = AtomicU64::new(0);
/// Live squared-distance threshold (IEEE-754 non-negative `f32` bits) for bypassing `rt_scene_collect`'s
/// `5m x 5m` winner-take-all grid eviction (`0x32635FF`). Updated every frame on the BVH render thread:
/// `0` in vanilla Stock (never bypasses), `15.0^2` outdoors in PT, `1e12` indoors in PT.
static BVH_GRID_BYPASS_DIST_SQ_BITS: AtomicU32 = AtomicU32::new(0);

/// Builds the 35-byte position-independent x86-64 stub for `0x32635FF` (`cmp dword ptr [rsp+0x198], 0`).
/// Sets `ZF = 1` (skipping `5m x 5m` grid eviction) when `distSq < *limit_ptr`; preserves all registers!
fn build_grid_bypass_stub(limit_ptr: usize) -> [u8; 35] {
    let p = (limit_ptr as u64).to_le_bytes();
    [
        0x50, // push rax
        0x48, 0xB8, p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7], // movabs rax, limit_ptr
        0x8B, 0x00, // mov eax, dword ptr [rax]
        0x39, 0x84, 0x24, 0x6C, 0x01, 0x00, 0x00, // cmp dword ptr [rsp+0x16C], eax (distSq vs limit)
        0x58, // pop rax (preserves CF)
        0x73, 0x03, // jae .vanilla (+3 -> 0x1A)
        0x39, 0xE4, // cmp esp, esp (ZF = 1 -> bypass grid eviction)
        0xC3, // ret
        // .vanilla (0x1A):
        0x83, 0xBC, 0x24, 0xA0, 0x01, 0x00, 0x00, 0x00, // cmp dword ptr [rsp+0x1A0], 0 (original check)
        0xC3, // ret
    ]
}

/// Promotes small `< 10 cm..3 m` asset-excluded opaque/cutout props (`rt_flags == 0`, e.g. tabletop
/// lighters, mugs, bottles, ashtrays) at model load time before `CBaseModelInfo::InitRaytracingFlags`
/// (`0x52EC7A0`) runs so GTA VI builds real hit records (`0x52ED350`) and on-demand DXR GPU BLASes
/// (`0x291A00`) directly from `grmGeometry` VB/IB.
extern "system" fn clutter_init_rt_flags_detour(model_info: *mut u8) {
    type Orig = extern "system" fn(*mut u8);
    // SAFETY: `BVH_CLUTTER_INIT_RT_ORIG` stores the verified `0x52EC7A0` detour trampoline.
    let original: Orig = unsafe { std::mem::transmute(BVH_CLUTTER_INIT_RT_ORIG.load(Ordering::Acquire)) };
    if BVH_CLUTTER_PROMOTE_ENABLED.load(Ordering::Relaxed) && !model_info.is_null() {
        let get_drawable_addr = BVH_CLUTTER_GET_DRAWABLE_FN.load(Ordering::Relaxed);
        let rt_shader_idx_addr = BVH_CLUTTER_RT_SHADER_IDX_FN.load(Ordering::Relaxed);
        if get_drawable_addr != 0 && rt_shader_idx_addr != 0 {
            // SAFETY: `model_info` is a live `CBaseModelInfo*` passed to `InitRaytracingFlags`;
            // offsets `+0x2C` (bounding radius), `+0x94` (bucket mask), `+0x99` (type), `+0xBA` (RT bit 7),
            // `rmcDrawable +0x10/+0x50/+0x80`, `grmModel +0x20/+0x34/+0x36`, `grmShader +0x00/+0x3C`,
            // and `grmShaderDef +0xD14` are verified directly from `0x52EC7A0`/`0x52ED040`/`0x52ED350`.
            unsafe {
                let radius = model_info.add(0x2C).cast::<f32>().read();
                let kind_bits = model_info.add(0x99).read() & 7;
                if radius.is_finite() && (0.005..=3.0).contains(&radius) && kind_bits != 4 {
                    type GetDrawable = extern "system" fn(*mut u8) -> *mut u8;
                    type GetRtShaderIdx = extern "system" fn(u32) -> u32;
                    let get_drawable: GetDrawable = std::mem::transmute(get_drawable_addr);
                    let get_rt_shader_idx: GetRtShaderIdx = std::mem::transmute(rt_shader_idx_addr);
                    let drawable = get_drawable(model_info);
                    if !drawable.is_null() {
                        let lod0_mask = drawable.add(0x80).cast::<u32>().read();
                        // Retail `0x52ED425`: opaque bucket = `0x0001`, cutout bucket = `0x0008`
                        // (reject decal/alpha-blend/water buckets `0x0006`).
                        let is_opaque_or_cutout = (lod0_mask & 0x0009) != 0;
                        if (lod0_mask & 0x2000) == 0 && is_opaque_or_cutout {
                            let lod0 = drawable.add(0x50).cast::<*const u8>().read();
                            let shader_group = drawable.add(0x10).cast::<*const u8>().read();
                            if !lod0.is_null() && !shader_group.is_null() {
                                let model_count = usize::from(lod0.add(0x08).cast::<u16>().read());
                                let models_arr = lod0.cast::<*const *mut u8>().read();
                                let shaders_arr = shader_group.add(0x10).cast::<*const *mut u8>().read();
                                let shader_count = usize::from(shader_group.add(0x18).cast::<u16>().read());
                                if !models_arr.is_null()
                                    && !shaders_arr.is_null()
                                    && model_count > 0
                                    && model_count <= 64
                                    && shader_count > 0
                                    && shader_count <= 512
                                {
                                    let mut any_promoted = false;
                                    for m in 0..model_count {
                                        let grm_model = *models_arr.add(m);
                                        if grm_model.is_null() {
                                            continue;
                                        }
                                        let geom_count = usize::from(grm_model.add(0x36).cast::<u16>().read());
                                        let shader_indices = grm_model.add(0x20).cast::<*const u16>().read();
                                        if shader_indices.is_null() || geom_count == 0 || geom_count > 64 {
                                            continue;
                                        }
                                        let mut model_promoted = false;
                                        for g in 0..geom_count {
                                            let si = usize::from(*shader_indices.add(g));
                                            if si >= shader_count {
                                                continue;
                                            }
                                            let grm_shader = *shaders_arr.add(si);
                                            if grm_shader.is_null() {
                                                continue;
                                            }
                                            let sh_mask = grm_shader.add(0x3C).cast::<u32>().read();
                                            let sh_ok = (sh_mask & 0x0009) != 0 && (sh_mask & 0x0006) == 0;
                                            if !sh_ok || (sh_mask & 0x2000) != 0 {
                                                continue;
                                            }
                                            let shader_def = grm_shader.cast::<*const u8>().read();
                                            if shader_def.is_null() {
                                                continue;
                                            }
                                            let shader_type_id =
                                                u32::from(shader_def.add(0xD14).cast::<u16>().read());
                                            if (get_rt_shader_idx(shader_type_id) & 0x3FF) != 0x3FF {
                                                grm_shader.add(0x3C).cast::<u32>().write(sh_mask | 0x2000);
                                                model_promoted = true;
                                            }
                                        }
                                        if model_promoted {
                                            let flags = grm_model.add(0x34).read();
                                            grm_model.add(0x34).write(flags | 0x20);
                                            any_promoted = true;
                                        }
                                    }
                                    if any_promoted {
                                        drawable.add(0x80).cast::<u32>().write(lod0_mask | 0x2000);
                                        let mi_mask = model_info.add(0x94).cast::<u32>().read();
                                        model_info.add(0x94).cast::<u32>().write(mi_mask | 0x2000);
                                        let mi_ba = model_info.add(0xBA).read();
                                        model_info.add(0xBA).write(mi_ba | 0x80);
                                        let n = BVH_CLUTTER_PROMOTED_MODELS.fetch_add(1, Ordering::Relaxed) + 1;
                                        if n == 1 || n == 32 || n.is_multiple_of(512) {
                                            tracing::info!(
                                                promoted_models = n,
                                                radius,
                                                "hook: promoted small clutter drawable into SceneBVH (0x52EC7A0)"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    original(model_info);
}

/// Preserves `CEntity+0x98` bit 7 (`0x0080` = `VIS_PHASE_MASK_RAYTRACING`) for small RT-capable props
/// whose `.ymap` placement omitted `renderFlags & 2` (`0x5291538`).
extern "system" fn clutter_init_phase_vis_detour(entity: *mut u8, a2: u32, a3: u32, a4: u32) {
    type Orig = extern "system" fn(*mut u8, u32, u32, u32);
    // SAFETY: `BVH_CLUTTER_PHASE_VIS_ORIG` holds the verified `0x5291290` detour trampoline.
    let original: Orig = unsafe { std::mem::transmute(BVH_CLUTTER_PHASE_VIS_ORIG.load(Ordering::Acquire)) };
    original(entity, a2, a3, a4);
    if BVH_CLUTTER_PROMOTE_ENABLED.load(Ordering::Relaxed) && !entity.is_null() {
        // SAFETY: `entity` is a live `CEntity*`; `+0x20` is `CBaseModelInfo*` (`0x52912A0`) and
        // `+0x98` is `u16 m_phaseVisFlags` (`0x529153E`).
        unsafe {
            let vis = entity.add(0x98).cast::<u16>().read();
            if vis != 0 && (vis & 0x0080) == 0 {
                let model_info = entity.add(0x20).cast::<*const u8>().read();
                if !model_info.is_null() && (model_info.add(0xBA).read() & 0x80) != 0 {
                    let radius = model_info.add(0x2C).cast::<f32>().read();
                    if radius.is_finite() && (0.005..=3.0).contains(&radius) {
                        entity.add(0x98).cast::<u16>().write(vis | 0x0080);
                        let n = BVH_CLUTTER_PROMOTED_ENTITIES.fetch_add(1, Ordering::Relaxed) + 1;
                        if n == 1 || n == 64 || n.is_multiple_of(2048) {
                            tracing::info!(
                                promoted_entities = n,
                                radius,
                                "hook: preserved RT phase vis bit on small clutter entity (0x5291290)"
                            );
                        }
                    }
                }
            }
        }
    }
}

fn parse_bvh_tier(raw: &str) -> Option<u32> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "low" => Some(0),
        "1" | "med" | "medium" => Some(1),
        "2" | "high" => Some(2),
        "3" | "ultra" => Some(3),
        "4" | "custom" | "max" | "pt" => Some(4),
        _ => None,
    }
}

fn parse_bvh_bool_env(name: &str) -> Option<bool> {
    match std::env::var(name).ok()?.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "off" => Some(false),
        "1" | "true" | "on" => Some(true),
        _ => None,
    }
}

fn parse_bvh_f32_env(name: &str, min: f32, max: f32) -> Option<f32> {
    let v: f32 = std::env::var(name).ok()?.trim().parse().ok()?;
    v.is_finite().then(|| v.clamp(min, max))
}

fn parse_bvh_u32_env(name: &str, min: u32, max: u32) -> Option<u32> {
    let v: u32 = std::env::var(name).ok()?.trim().parse().ok()?;
    Some(v.clamp(min, max))
}

extern "system" fn bvh_budget_init_detour(quality: u32) {
    let unified = BVH_UNIFIED_MODE.load(Ordering::Acquire) != 0;
    let target = BVH_TARGET_TIER.load(Ordering::Acquire);
    let effective = if unified {
        3
    } else if target <= 4 {
        if target >= 3 { 3 } else { target }
    } else {
        quality
    };
    type Original = extern "system" fn(u32);
    // SAFETY: `BVH_BUDGET_ORIG` holds the original `budget_init` trampoline with this ABI.
    let original: Original = unsafe { std::mem::transmute(BVH_BUDGET_ORIG.load(Ordering::Acquire)) };
    original(effective);

    let mut arena_mib = if effective == 3 { 700u64 } else if effective == 0 { 250 } else { 500 };
    if unified {
        let desired_mib = u64::from(parse_bvh_u32_env("DARNER_BVH_ARENA_MIB", 700, 2048).unwrap_or(1536));
        let arena_addr = BVH_ARENA_BYTES_GLOBAL.load(Ordering::Acquire);
        if arena_addr != 0 {
            // SAFETY: `arena_addr` is the title's live `u64` BVH arena byte-size global written by `budget_init`.
            unsafe { (arena_addr as *mut u64).write(desired_mib * 1024 * 1024) };
            arena_mib = desired_mib;
        }
        let dyn_vb_addr = BVH_DYN_VB_BYTES_GLOBAL.load(Ordering::Acquire);
        if dyn_vb_addr != 0 {
            // SAFETY: `dyn_vb_addr` is the title's live `u32` dynamic BLAS VB budget (24 MiB prevents OMM BLAS thrash).
            unsafe { (dyn_vb_addr as *mut u32).write(0x180_0000) };
        }
        let map_lod_addr = BVH_MAP_LOD_CAP_GLOBAL.load(Ordering::Acquire);
        if map_lod_addr != 0
            && let Some(cap) = parse_bvh_u32_env("DARNER_BVH_MAP_LOD_CAP", 1, 5)
        {
            // SAFETY: `map_lod_addr` is the title's live `u32` map-LOD tier cap; keep default 1 unless overridden.
            unsafe { (map_lod_addr as *mut u32).write(cap) };
        }
        let scale_addr = BVH_STATIC_SCALE_GLOBAL.load(Ordering::Acquire);
        if scale_addr != 0
            && let Some(scale) = parse_bvh_u32_env("DARNER_BVH_STATIC_SCALE", 0, 8)
        {
            // SAFETY: `scale_addr` is the title's `u8` new-static-BLAS-per-frame multiplier (`0x100 + (v << 8)`).
            unsafe { (scale_addr as *mut u8).write(scale as u8) };
        }
    }
    // NOTE: `BVH_PREBUILT_ENABLE` (`0x840D8E1`) is actually GTA VI's retail GPU skinning shader-table
    // & dynamic-VB hit-record pipeline flag (`0x325E81D`, `0x32612B2`, `0x4EE034D`), set to `1` on
    // ALL retail quality tiers! NEVER clear it to `0` (clearing it dispatches wrong skinning shaders
    // and leaves animated/cloth BLAS hit records pointing at unskinned static VBs).
    let prebuilt = u8::from(parse_bvh_bool_env("DARNER_BVH_PREBUILT").unwrap_or(true));
    BVH_USE_PREBUILT.store(prebuilt, Ordering::Release);
    tracing::info!(
        title_quality = quality,
        effective_budget_tier = effective,
        unified,
        arena_mib,
        use_prebuilt_bvh4 = prebuilt,
        "hook: BVH memory budget initialized"
    );
}

extern "system" fn bvh_scene_apply_detour(quality: u32) {
    let unified = BVH_UNIFIED_MODE.load(Ordering::Acquire) != 0;
    let target = BVH_TARGET_TIER.load(Ordering::Acquire);
    // Stay on Stock's native tier (`quality`) unless explicitly overridden via `DARNER_BVH_TIER`:
    // forcing Tier 4 + `grid_cell_m = 0.0` + `cull_deg = 0.65` + far 3D trees added a +4.5 ms CPU
    // wall on the title's BVH scene-collect thread while Stock Tier 2 + surgical Ped/MLO/Vehicle
    // LOD0 promotion delivers identical visuals and matches Stock's CPU frame time.
    let effective = if target <= 4 { target } else { quality };
    type Original = extern "system" fn(u32);
    // SAFETY: `BVH_SCENE_ORIG` holds the original `scene_apply` trampoline with this ABI.
    let original: Original = unsafe { std::mem::transmute(BVH_SCENE_ORIG.load(Ordering::Acquire)) };

    let ptr_addr = BVH_MAIN_SCENE_PTR.load(Ordering::Acquire);
    let cfg_off = BVH_CONFIG_AT.load(Ordering::Acquire);

    // 1. Run GTA VI's native Stock `scene_apply(quality)` first so we capture the exact vanilla
    //    `0x170`-byte BVH config and `soft_cap` to restore whenever switching back to Stock (`Mode::Off`).
    original(quality);
    let mut stock_cfg = [0u8; 0x170];
    let mut have_stock_cfg = false;
    if ptr_addr != 0 {
        // SAFETY: `ptr_addr` is the title's live `g_rtMainScene` pointer global; `original(quality)` just populated it.
        let scene = unsafe { *(ptr_addr as *const *mut u8) };
        if !scene.is_null() {
            // SAFETY: `scene + cfg_off` is the live `0x170`-byte config struct; `+0x104` is Stock's `soft_cap`.
            unsafe {
                std::ptr::copy_nonoverlapping(scene.add(cfg_off), stock_cfg.as_mut_ptr(), 0x170);
                let sc = scene.add(0x104).cast::<u32>().read();
                if sc > 0 {
                    BVH_STOCK_SOFT_CAP.store(sc, Ordering::Release);
                }
            }
            have_stock_cfg = true;
        }
    }

    // 2. Apply explicit target tier (`DARNER_BVH_TIER`) if requested, then apply surgical PT config.
    if effective != quality {
        original(effective);
    }

    if ptr_addr == 0 {
        return;
    }
    // SAFETY: `ptr_addr` is the title's live `g_rtMainScene` pointer global; original just ran on it.
    let scene = unsafe { *(ptr_addr as *const *mut u8) };
    if scene.is_null() {
        return;
    }
    // SAFETY: `scene + cfg_off` points to the live `0x170`-byte update-thread config struct.
    let cfg = unsafe { scene.add(cfg_off) };
    let prebuilt = u8::from(parse_bvh_bool_env("DARNER_BVH_PREBUILT").unwrap_or(true));
    BVH_USE_PREBUILT.store(prebuilt, Ordering::Release);
    // SAFETY: offset +0x63 is the `use_prebuilt_bvh4` boolean byte in the config struct.
    unsafe { cfg.add(0x63).write(prebuilt) };
    let pass1_glass = BVH_PASS1_GLASS.load(Ordering::Acquire);
    if unified {
        // SAFETY: verified live config offsets copied to `scene+0x2B0..0x420` on the render thread.
        unsafe {
            cfg.add(0x60).write(pass1_glass); // keep Pass 1 BVH glass off by default (native `t_RageGlassLayer` handles glass)
            cfg.add(0xD0).cast::<u32>().write(0); // clear ped LOD bias (0 CPU cost, crisp HD ped shadows)
        }
    }
    if let Some(grid_cell_m) = parse_bvh_f32_env("DARNER_BVH_GRID_CELL_M", 0.0, 20.0) {
        BVH_GRID_CELL_M_BITS.store(grid_cell_m.to_bits(), Ordering::Release);
        // SAFETY: offset +0x4C holds spatial grid cell size in metres.
        unsafe { cfg.add(0x4C).cast::<f32>().write(grid_cell_m) };
    }
    if let Some(proxy_flags) = std::env::var("DARNER_BVH_PROXY_FLAGS")
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .or_else(|| unified.then_some(0))
    {
        BVH_PROXY_FLAGS.store(proxy_flags, Ordering::Release);
        // SAFETY: offset +0x15A holds tree proxy flags (0 = real HD 3D tree meshes instead of low-res
        // cross-card / 3D canopy impostor blobs). Auto-reverts to Stock Tier-2 snapshot on Stock switch.
        unsafe { cfg.add(0x15A).write(proxy_flags) };
    }
    if let Some(impostor_cull_deg) = parse_bvh_f32_env("DARNER_BVH_IMPOSTOR_DEG", 0.1, 30.0)
        .or_else(|| unified.then_some(2.5))
    {
        BVH_IMPOSTOR_CULL_DEG_BITS.store(impostor_cull_deg.to_bits(), Ordering::Release);
        // SAFETY: offset +0x150 holds tree impostor angular cull threshold (2.5 deg keeps real 3D trees in shadows/reflections).
        unsafe { cfg.add(0x150).cast::<f32>().write(impostor_cull_deg) };
    }
    if let Some(cull_deg) = parse_bvh_f32_env("DARNER_BVH_CULL_DEG", 0.01, 5.0) {
        let count = if unified { 16usize } else { 15usize };
        // SAFETY: offsets +0x00..+0x40 hold the 16 angular cull threshold floats.
        for i in 0..count {
            unsafe { cfg.add(i * 4).cast::<f32>().write(cull_deg) };
        }
        BVH_DYN_CULL_DEG_BITS.store(cull_deg.to_bits(), Ordering::Release);
        if unified {
            BVH_INTERIOR_CULL_DEG_BITS.store(cull_deg.to_bits(), Ordering::Release);
        }
    } else if unified {
        // Surgical interior-only small-prop BVH retention (`0x000A8B99` / `0x055AB63E` exact disassembly):
        // `cfg + 0x00..0x3C` is a 16-entry `f32[16]` per-`VIS_ENTITY_TYPE` angular-cull table.
        // Slot 10 (`cfg + 0x28`) and slot 12 (`cfg + 0x30`) are ALSO indexed outdoors (`0x1455AB73B`),
        // so lowering them unconditionally outdoors explodes `entity_count` (`2000 -> 7058`) and
        // `tlas_instances` (`4000 -> 11008`, overflowing 8192 `t_RageAttributes`!).
        // Instead, `bvh_scene_collect_detour` applies tight interior thresholds (`0x28 = 0.35 deg`,
        // `0x30 = 0.20 deg`, `0x3C = 0.15 deg`) ONLY when live `*(u8*)0x148527E00 != 0` (camera
        // inside an interior), while keeping `0x28`/`0x30` at vanilla Stock (`1.50 deg`) outdoors
        // and lowering only strictly interior-only slot 15 (`0x3C = 0.15 deg`) globally!
        let dyn_cull = parse_bvh_f32_env("DARNER_BVH_DYN_CULL_DEG", 0.01, 5.0).unwrap_or(0.35);
        let int_cull = parse_bvh_f32_env("DARNER_BVH_INTERIOR_CULL_DEG", 0.01, 5.0).unwrap_or(0.20);
        BVH_DYN_CULL_DEG_BITS.store(dyn_cull.to_bits(), Ordering::Release);
        BVH_INTERIOR_CULL_DEG_BITS.store(int_cull.to_bits(), Ordering::Release);
        // SAFETY: `cfg + 0x3C` (slot 15, strictly interior-only override) is a live `f32` in the config.
        unsafe {
            cfg.add(0x3C).cast::<f32>().write(int_cull.min(0.15));
        }
    }
    if let Some(lod_scale) = parse_bvh_f32_env("DARNER_BVH_LOD_SCALE", 0.25, 8.0)
        .or_else(|| unified.then_some(1.8))
    {
        // SAFETY: offsets +0x90, +0xB0, +0xC0 hold three 4-float LOD distance tables.
        for base_off in [0x90usize, 0xB0, 0xC0] {
            for i in 0..4usize {
                let p = unsafe { cfg.add(base_off + i * 4).cast::<f32>() };
                let v = unsafe { p.read() };
                unsafe { p.write((v * lod_scale).min(1024.0)) };
            }
        }
    }
    if let Some(cap) = parse_bvh_u32_env("DARNER_BVH_HIGH_LOD_CAP", 1, 4096)
        .or_else(|| unified.then_some(128))
    {
        // SAFETY: offsets +0x70 and +0x80 hold the per-scene high-LOD entity caps (Stock Tier 2 is only 8).
        unsafe {
            cfg.add(0x70).cast::<u32>().write(cap);
            cfg.add(0x80).cast::<u32>().write(cap);
        }
    }
    if let Some(range_m) = parse_bvh_f32_env("DARNER_BVH_RANGE_M", 64.0, 1024.0)
        .or_else(|| unified.then_some(220.0))
    {
        // SAFETY: offset +0x74 holds the primary BVH range in metres.
        unsafe { cfg.add(0x74).cast::<f32>().write(range_m) };
    }
    if let Some(dyn_m) = parse_bvh_f32_env("DARNER_BVH_DYN_BLAS_M", 16.0, 512.0) {
        // SAFETY: offset +0x48 holds the dynamic/instanced high-detail BLAS range in metres.
        unsafe { cfg.add(0x48).cast::<f32>().write(dyn_m) };
    }
    if let Some(detail_m) = parse_bvh_f32_env("DARNER_BVH_DETAIL_M", 8.0, 256.0) {
        // SAFETY: offset +0x54 holds the animated BVH skinning distance threshold in metres.
        unsafe { cfg.add(0x54).cast::<f32>().write(detail_m) };
    }
    if let Some(near_m) = parse_bvh_f32_env("DARNER_BVH_NEAR_M", 32.0, 256.0) {
        // SAFETY: offset +0x5C holds the near high-detail BVH threshold in metres.
        unsafe { cfg.add(0x5C).cast::<f32>().write(near_m) };
    }
    if let Some(fol_m) = parse_bvh_f32_env("DARNER_BVH_FOLIAGE_M", 16.0, 512.0) {
        // SAFETY: offset +0x164 holds the instanced foliage near-detail threshold in metres.
        unsafe { cfg.add(0x164).cast::<f32>().write(fol_m) };
    }
    // Snapshot both Stock & PT `0x170`-byte configs so live `Stock <-> PT` switching restores vanilla
    // GTA VI BVH quality/culling/LOD tables with zero leftover PT tweaks.
    if have_stock_cfg {
        let mut pt_cfg = [0u8; 0x170];
        // SAFETY: `cfg` points to the live `0x170`-byte config struct we just populated.
        unsafe { std::ptr::copy_nonoverlapping(cfg, pt_cfg.as_mut_ptr(), 0x170) };
        *BVH_CFG_SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner()) = Some((stock_cfg, pt_cfg));
        if !bvh_tweaks_active() {
            // SAFETY: restoring Stock's exact `0x170`-byte config when starting in Stock mode.
            unsafe { std::ptr::copy_nonoverlapping(stock_cfg.as_ptr(), cfg, 0x170) };
            BVH_APPLIED_PT_STATE.store(1, Ordering::Release);
        } else {
            BVH_APPLIED_PT_STATE.store(2, Ordering::Release);
        }
    }
    // SAFETY: read back applied config fields for diagnostic logging.
    let (cull_deg, grid_cur, range_m, high_lod_cap, bucket4, prebuilt_cur, imp_cur, proxy_cur) = unsafe {
        (
            cfg.cast::<f32>().read(),
            cfg.add(0x4C).cast::<f32>().read(),
            cfg.add(0x74).cast::<f32>().read(),
            cfg.add(0x80).cast::<u32>().read(),
            cfg.add(0x60).read(),
            cfg.add(0x63).read(),
            cfg.add(0x150).cast::<f32>().read(),
            cfg.add(0x15A).read(),
        )
    };
    let (stock_cull_deg, stock_range_m, stock_imp_deg, stock_proxy_flags) = if have_stock_cfg {
        (
            f32::from_le_bytes([stock_cfg[0], stock_cfg[1], stock_cfg[2], stock_cfg[3]]),
            f32::from_le_bytes([stock_cfg[0x74], stock_cfg[0x75], stock_cfg[0x76], stock_cfg[0x77]]),
            f32::from_le_bytes([stock_cfg[0x150], stock_cfg[0x151], stock_cfg[0x152], stock_cfg[0x153]]),
            stock_cfg[0x15A],
        )
    } else {
        (0.0, 0.0, 0.0, 0)
    };
    tracing::info!(
        title_quality = quality,
        applied_tier = effective,
        unified,
        cull_deg,
        grid_cell_m = grid_cur,
        range_m,
        high_lod_cap,
        pass1_glass = bucket4,
        prebuilt = prebuilt_cur,
        impostor_cull_deg = imp_cur,
        proxy_flags = proxy_cur,
        stock_cull_deg,
        stock_range_m,
        stock_imp_deg,
        stock_proxy_flags,
        stock_soft_cap = BVH_STOCK_SOFT_CAP.load(Ordering::Relaxed),
        "hook: main RT scene BVH config applied"
    );
}

extern "system" fn bvh_scene_add_entity_detour(
    scene: *mut u8,
    entity: *const u8,
    vis_flags: u64,
    lod_mask_ptr: *const u16,
    a5: usize,
    a6: usize,
    a7: usize,
    a8: usize,
) {
    type Original = extern "system" fn(*mut u8, *const u8, u64, *const u16, usize, usize, usize, usize);
    // SAFETY: `BVH_ADD_ENTITY_ORIG` holds the original `0x22C3E0` trampoline with this 8-arg ABI.
    let original: Original = unsafe { std::mem::transmute(BVH_ADD_ENTITY_ORIG.load(Ordering::Acquire)) };
    if BVH_UNIFIED_MODE.load(Ordering::Relaxed) == 0 || scene.is_null() || entity.is_null() {
        original(scene, entity, vis_flags, lod_mask_ptr, a5, a6, a7, a8);
        return;
    }
    // SAFETY: `0x22C405` dereferences `[entity+0x28]` (`CDrawableEntity*`) and `+0x138` (`u8` entity type).
    let cd = unsafe { entity.add(0x28).cast::<*const u8>().read() };
    if cd.is_null() {
        original(scene, entity, vis_flags, lod_mask_ptr, a5, a6, a7, a8);
        return;
    }
    // SAFETY: `cd` is a valid non-null `CDrawableEntity*`; `+0x138` is its `u8` entity type.
    let etype = unsafe { cd.add(0x138).read() };
    // Fast-path: 95%+ of `0x22C3E0` calls are static world props (`etype` not ped/vehicle/MLO-comp).
    // Tail-call immediately without touching `main_scene`, `soft_cap`, or atomic counters.
    if !matches!(etype, 0 | 1 | 0x15 | 0x19) {
        original(scene, entity, vis_flags, lod_mask_ptr, a5, a6, a7, a8);
        return;
    }
    if !bvh_tweaks_active() {
        original(scene, entity, vis_flags, lod_mask_ptr, a5, a6, a7, a8);
        return;
    }
    if etype == 1 {
        cache_vehicle_paint_if_needed(cd, entity);
    }
    let ptr_addr = BVH_MAIN_SCENE_PTR.load(Ordering::Relaxed);
    // SAFETY: `ptr_addr` is the title's live `g_rtMainScene` pointer global.
    let main_scene = if ptr_addr != 0 { unsafe { *(ptr_addr as *const *mut u8) } } else { std::ptr::null_mut() };
    if scene != main_scene {
        original(scene, entity, vis_flags, lod_mask_ptr, a5, a6, a7, a8);
        return;
    }
    let desired_cap = BVH_ENTITY_CAP.load(Ordering::Relaxed);
    if desired_cap > 0 {
        // SAFETY: `scene` is the live `SceneBVH`; `+0x98` is capacity and `+0x104` is soft cap.
        unsafe {
            let cap = scene.add(0x98).cast::<u32>().read();
            let desired = desired_cap.min(cap.max(8192));
            let soft = scene.add(0x104).cast::<u32>();
            let cur_soft = soft.read();
            if BVH_STOCK_SOFT_CAP.load(Ordering::Relaxed) == 0 && cur_soft > 0 && cur_soft < desired {
                BVH_STOCK_SOFT_CAP.store(cur_soft, Ordering::Release);
            }
            if cur_soft < desired {
                soft.write(desired);
            }
        }
    }
    // CRITICAL (`0x22C5A9..0x22C5D6`): NEVER replace a non-null `lod_mask_ptr` with `NULL`!
    // Bits `[12:5]` of `*lod_mask_ptr` carry the entity's live sub-mesh/part visibility bitmask
    // (e.g. active cutscene/prop bed state vs hidden alternate variations), and `NULL` defaults
    // `ebp = 0xFF000000`, spawning ALL 8 hidden variations simultaneously on top of the real mesh!
    // Preserve upper bits `[15:5]` bit-for-bit while promoting bits `[4:0]` (`forced_lod = 0`).
    let forced_lod0: u16 = if lod_mask_ptr.is_null() {
        0x1FE1 // bits [12:5] = 0xFF (matches NULL `ebp = 0xFF000000`), bits [4:0] = 1 (`entry_lod = 0`)
    } else {
        // SAFETY: caller passed a live `*const u16` LOD+flags mask to `0x22C3E0`.
        (unsafe { *lod_mask_ptr } & !0x001F) | 1
    };
    let effective_mask = match etype {
        0x19 => {
            // Composite / MLO interior prop groups (`0x515F6E0`): `forced_lod = 0` selects HD child
            // drawables (`0x5160CB0`) while preserving upper visibility bits `[15:5]`.
            BVH_LOD0_COMP.fetch_add(1, Ordering::Relaxed);
            if lod_mask_ptr.is_null() { lod_mask_ptr } else { &forced_lod0 as *const u16 }
        }
        0 | 0x15 => {
            BVH_LOD0_PED.fetch_add(1, Ordering::Relaxed);
            &forced_lod0 as *const u16
        }
        1 => {
            BVH_LOD0_VEHICLE.fetch_add(1, Ordering::Relaxed);
            if lod_mask_ptr.is_null() { lod_mask_ptr } else { &forced_lod0 as *const u16 }
        }
        _ => lod_mask_ptr,
    };
    original(scene, entity, vis_flags, effective_mask, a5, a6, a7, a8);
}

extern "system" fn bvh_scene_collect_detour(scene: *mut u8) {
    type Original = extern "system" fn(*mut u8);
    // SAFETY: `BVH_COLLECT_ORIG` holds the original `0x3261FD0` trampoline (`fn(*mut u8)`).
    let original: Original = unsafe { std::mem::transmute(BVH_COLLECT_ORIG.load(Ordering::Acquire)) };
    if BVH_UNIFIED_MODE.load(Ordering::Relaxed) != 0 && !scene.is_null() {
        let ptr_addr = BVH_MAIN_SCENE_PTR.load(Ordering::Relaxed);
        // SAFETY: `ptr_addr` is the title's live `g_rtMainScene` pointer global.
        let main_scene = if ptr_addr != 0 { unsafe { *(ptr_addr as *const *mut u8) } } else { std::ptr::null_mut() };
        if scene == main_scene {
            let want_pt = bvh_tweaks_active();
            let target_state = if want_pt { 2u8 } else { 1u8 };
            let prev_state = BVH_APPLIED_PT_STATE.swap(target_state, Ordering::AcqRel);
            let cfg_off = BVH_CONFIG_AT.load(Ordering::Relaxed);
            if prev_state != target_state {
                sync_bvh_code_patches(want_pt);
                if let Some((stock_cfg, pt_cfg)) = *BVH_CFG_SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner()) {
                    let src = if want_pt { &pt_cfg } else { &stock_cfg };
                    // SAFETY: `scene + cfg_off` (`+0x140`) and the render-thread copy `scene + 0x2B0`
                    // are both live `0x170`-byte BVH config structs owned by the render thread before
                    // `original(scene)`. Copying the FULL `0x170` bytes ensures `high_lod_cap` (8 vs 128),
                    // `range_m` (128 vs 220), and all 3 LOD distance tables (`1.0x` vs `1.8x`) revert
                    // 100% bit-for-bit on Stock switch!
                    unsafe {
                        std::ptr::copy_nonoverlapping(src.as_ptr(), scene.add(cfg_off), 0x170);
                        std::ptr::copy_nonoverlapping(src.as_ptr(), scene.add(0x2B0), 0x170);
                        let cap = scene.add(0x98).cast::<u32>().read();
                        let stock_sc = BVH_STOCK_SOFT_CAP.load(Ordering::Relaxed);
                        let pt_cap = BVH_ENTITY_CAP.load(Ordering::Relaxed);
                        let target_sc = if want_pt && pt_cap > 0 {
                            pt_cap.min(cap.max(8192))
                        } else if stock_sc > 0 {
                            stock_sc
                        } else {
                            cap
                        };
                        scene.add(0x104).cast::<u32>().write(target_sc);
                    }
                    tracing::info!(
                        want_pt,
                        "hook: SceneBVH switched live between vanilla Stock and RTXPT v2 HD LOD0 config"
                    );
                }
            }
            if want_pt {
                let int_flag_addr = BVH_INTERIOR_CULL_FLAG_ADDR.load(Ordering::Relaxed);
                // SAFETY: `int_flag_addr` is GTA VI's live `u8` interior-camera flag (`0x148527E00`).
                let in_interior = int_flag_addr != 0 && unsafe { *(int_flag_addr as *const u8) } != 0;
                // Bypass `5m x 5m` grid eviction indoors (all interior props) and within 15 m outdoors.
                BVH_GRID_BYPASS_DIST_SQ_BITS.store(
                    if in_interior { 1.0e12f32.to_bits() } else { (15.0f32 * 15.0f32).to_bits() },
                    Ordering::Relaxed,
                );
                // SAFETY: `scene` is the live main `SceneBVH`; offsets verified in `0x32621AE`/`0x32620D0`/`0x3263D98`.
                unsafe {
                    let cap = scene.add(0x98).cast::<u32>().read();
                    let count = scene.add(0x9C).cast::<u32>().read();
                    let dyn_cull_bits = BVH_DYN_CULL_DEG_BITS.load(Ordering::Relaxed);
                    let int_cull_bits = BVH_INTERIOR_CULL_DEG_BITS.load(Ordering::Relaxed);
                    // Only apply tight `cfg + 0x28` (slot 10) & `cfg + 0x30` (slot 12) thresholds while
                    // the camera is actually inside an interior (`0x148527E00 != 0`), keeping outdoor
                    // `entity_count` flat (~2000, zero 8192-attribute overflow or CPU stall!).
                    if dyn_cull_bits != u32::MAX {
                        let v = if in_interior { f32::from_bits(dyn_cull_bits) } else { 1.50 };
                        scene.add(0x2D8).cast::<f32>().write(v);
                    }
                    if int_cull_bits != u32::MAX {
                        let int_cull_f = f32::from_bits(int_cull_bits);
                        scene.add(0x2E0).cast::<f32>().write(if in_interior { int_cull_f } else { 1.50 });
                        scene.add(0x2EC).cast::<f32>().write(int_cull_f.min(0.15));
                    }
                    let grid_bits = BVH_GRID_CELL_M_BITS.load(Ordering::Relaxed);
                    if grid_bits != u32::MAX {
                        scene.add(0x2FC).cast::<f32>().write(f32::from_bits(grid_bits));
                    }
                    scene.add(0x310).write(BVH_PASS1_GLASS.load(Ordering::Relaxed));
                    scene.add(0x313).write(BVH_USE_PREBUILT.load(Ordering::Relaxed));
                    scene.add(0x380).cast::<u32>().write(0);
                    let imp_bits = BVH_IMPOSTOR_CULL_DEG_BITS.load(Ordering::Relaxed);
                    if imp_bits != u32::MAX {
                        scene.add(0x400).cast::<f32>().write(f32::from_bits(imp_bits));
                    }
                    let proxy = BVH_PROXY_FLAGS.load(Ordering::Relaxed);
                    if proxy != u8::MAX {
                        scene.add(0x40A).write(proxy);
                    }

                    static COLLECT_COUNT: AtomicU64 = AtomicU64::new(0);
                    let n = COLLECT_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n == 120 {
                        tracing::info!(
                            collect_n = n,
                            entity_count = count,
                            entity_cap = cap,
                            promoted_ped = BVH_LOD0_PED.load(Ordering::Relaxed),
                            promoted_comp = BVH_LOD0_COMP.load(Ordering::Relaxed),
                            promoted_vehicle = BVH_LOD0_VEHICLE.load(Ordering::Relaxed),
                            veh_collect_lod0 = BVH_VEH_COLLECT_LOD0.load(Ordering::Relaxed),
                            clutter_models = BVH_CLUTTER_PROMOTED_MODELS.load(Ordering::Relaxed),
                            clutter_entities = BVH_CLUTTER_PROMOTED_ENTITIES.load(Ordering::Relaxed),
                            "hook: live SceneBVH render config overridden (0x3261FD0)"
                        );
                    }
                }
            } else {
                // Vanilla Stock: never bypass `5m x 5m` grid eviction.
                BVH_GRID_BYPASS_DIST_SQ_BITS.store(0, Ordering::Relaxed);
            }
        }
    }
    original(scene);
}

extern "system" fn bvh_vehicle_collect_detour(
    scene: *mut u8,
    entry: *const u8,
    a3: u32,
    lod: u32,
    a5: u8,
) {
    type Original = extern "system" fn(*mut u8, *const u8, u32, u32, u8);
    // SAFETY: `BVH_VEHICLE_COLLECT_ORIG` holds the original `0x006A8870` trampoline with this 5-arg ABI.
    let original: Original = unsafe { std::mem::transmute(BVH_VEHICLE_COLLECT_ORIG.load(Ordering::Acquire)) };
    let mut effective_lod = lod;
    if bvh_tweaks_active() && !scene.is_null() && lod == 1 {
        let ptr_addr = BVH_MAIN_SCENE_PTR.load(Ordering::Relaxed);
        // SAFETY: `ptr_addr` is the title's live `g_rtMainScene` pointer global.
        let main_scene = if ptr_addr != 0 { unsafe { *(ptr_addr as *const *mut u8) } } else { std::ptr::null_mut() };
        if scene == main_scene {
            effective_lod = 0;
            let n = BVH_VEH_COLLECT_LOD0.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n == 256 || n.is_multiple_of(50_000) {
                tracing::info!(veh_collect_lod0 = n, "hook: promoted nearby vehicle to HD LOD0 in SceneBVH (0x6A8870)");
            }
        }
    }
    original(scene, entry, a3, effective_lod, a5);
}

/// Installs native GTA VI `SceneBVH` quality & LOD0 hooks whenever RTXPT v2 is armed
/// (default ON for RTXPT v2; disable with `DARNER_BVH_QUALITY=0` or `DARNER_BVH_UNIFIED=0`).
pub fn bvh_quality(blake3_hex: &str, base: usize) {
    let explicit_disable = parse_bvh_bool_env("DARNER_BVH_QUALITY") == Some(false)
        || parse_bvh_bool_env("DARNER_BVH_UNIFIED") == Some(false);
    if explicit_disable {
        return;
    }
    let rtxpt_armed = darner_gpu::rtxpt_v2::is_armed();
    let explicit_enable = parse_bvh_bool_env("DARNER_BVH_QUALITY") == Some(true)
        || parse_bvh_bool_env("DARNER_BVH_UNIFIED") == Some(true);
    let explicit_tier = std::env::var("DARNER_BVH_TIER").ok().and_then(|v| parse_bvh_tier(&v));
    if !rtxpt_armed && !explicit_enable && explicit_tier.is_none() {
        return;
    }
    let unified = rtxpt_armed || explicit_enable;
    let target = explicit_tier.unwrap_or(u32::MAX);
    let Some(b) = darner_game::hooks::hooks(blake3_hex).and_then(|h| h.bvh_quality) else {
        tracing::warn!("hook: none for this build (bvh_quality)");
        return;
    };
    let pass1_glass = u8::from(parse_bvh_bool_env("DARNER_BVH_PASS1_GLASS").unwrap_or(false));
    BVH_UNIFIED_MODE.store(u32::from(unified), Ordering::Release);
    BVH_FORCE_ALWAYS.store(explicit_enable || explicit_tier.is_some(), Ordering::Release);
    BVH_TARGET_TIER.store(target, Ordering::Release);
    BVH_PASS1_GLASS.store(pass1_glass, Ordering::Release);
    BVH_ENTITY_CAP.store(parse_bvh_u32_env("DARNER_BVH_ENTITY_CAP", 4096, 16384).unwrap_or(0), Ordering::Release);
    BVH_MAIN_SCENE_PTR.store(base + b.main_scene_ptr, Ordering::Release);
    BVH_CONFIG_AT.store(b.config_at, Ordering::Release);
    BVH_PREBUILT_ENABLE.store(base + b.prebuilt_enable, Ordering::Release);
    BVH_ARENA_BYTES_GLOBAL.store(base + b.arena_bytes_global, Ordering::Release);
    BVH_DYN_VB_BYTES_GLOBAL.store(base + b.dyn_vb_bytes_global, Ordering::Release);
    BVH_STATIC_SCALE_GLOBAL.store(base + b.static_build_scale_global, Ordering::Release);
    BVH_MAP_LOD_CAP_GLOBAL.store(base + b.map_lod_cap_global, Ordering::Release);

    let mut hooks: Vec<(&str, darner_game::hooks::Function, usize, &AtomicUsize)> = vec![
        ("rt_bvh_memory_budget_init", b.budget_init, bvh_budget_init_detour as *const () as usize, &BVH_BUDGET_ORIG),
        ("rt_main_scene_apply_quality", b.scene_apply, bvh_scene_apply_detour as *const () as usize, &BVH_SCENE_ORIG),
    ];
    if unified {
        hooks.push((
            "rt_scene_add_entity",
            b.scene_add_entity,
            bvh_scene_add_entity_detour as *const () as usize,
            &BVH_ADD_ENTITY_ORIG,
        ));
        hooks.push((
            "rt_scene_collect",
            b.scene_collect,
            bvh_scene_collect_detour as *const () as usize,
            &BVH_COLLECT_ORIG,
        ));
        hooks.push((
            "rt_vehicle_collect",
            b.vehicle_collect,
            bvh_vehicle_collect_detour as *const () as usize,
            &BVH_VEHICLE_COLLECT_ORIG,
        ));
        let p = b.near_tree_outer_cull;
        let ped_lod = b.ped_rt_lod_override;
        let mut patches: Vec<(usize, &'static [u8], &'static [u8])> = vec![
            (base + ped_lod.rva, ped_lod.old, ped_lod.new),
            // Retail `0x1450ECFD0` (`0x50ED210`): `je +0x10E` skips ALL exterior entities (beach house
            // exterior roof, porch overhang, eaves, yard shade trees!) whenever `*(f32*)0x14AB48F28 > 0.5`.
            // NOP-ing this jump ONLY while RTXPT v2 is active keeps nearby exterior roofs/overhangs in
            // `SceneBVH` (killing 22x cyan floor leaks & 45x unshadowed exterior porch sun) and auto-reverts
            // to 100% vanilla Stock on mode switch!
            (base + 0x050ED210, &[0x0F, 0x84, 0x0E, 0x01, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]),
        ];
        BVH_INTERIOR_CULL_FLAG_ADDR.store(base + 0x08527E00, Ordering::Release);
        // Keep `near_tree_outer_cull` (`0x3264C25`) disabled by default when `proxy_flags = 0` so real
        // HD 3D trees stay in `SceneBVH` past `outerDist` instead of falling back to low-res impostors
        // (verified `oracle-v9i` vs `oracle-v9k`). Auto-reverts to vanilla Stock bytes on Stock switch.
        if parse_bvh_bool_env("DARNER_BVH_NEAR_TREE_CULL_OFF").unwrap_or(true) {
            patches.push((base + p.rva, p.old, p.new));
        }
        // Native 360-deg + adjacent-MLO-room local light collection (`0x148FDC530`, 384-light heap):
        // Removes frustum & MLO-portal culling in `CollectLightEntitiesWorker` (`0x14327DD30`) and
        // `CullLightsCore` (`0x144E68F50`) while keeping isotropic 360-deg spherical distance fade
        // (`0x14327E130`) and closest-sphere-distance priority heap eviction (`0x140228A10`), so
        // GTA VI natively emits all nearby interior & off-screen lights on every frame (zero spin
        // dropouts, auto-reverts to 100% vanilla Stock bytes when switching to Stock!).
        if parse_bvh_bool_env("DARNER_LIGHT_OMNI").unwrap_or(true) {
            patches.push((base + 0x0327_DFB9, &[0x0F, 0x84, 0xD1, 0x02, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            patches.push((base + 0x0327_E00E, &[0x0F, 0x84, 0x7C, 0x02, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            patches.push((base + 0x0327_E069, &[0x0F, 0x84, 0x21, 0x02, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            patches.push((base + 0x04E6_919A, &[0x76, 0xAD], &[0x90, 0x90]));
            patches.push((base + 0x04E6_91F3, &[0x0F, 0x85, 0x50, 0xFF, 0xFF, 0xFF], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
        }
        // True MLO `roomId` tagging for ALL static indoor props/furniture/cabinets/rafters/lampshades
        // (`CEntityDrawHandler::UpdatePerFrame` `0x14008EEE0`, +0 entities, +0 VRAM, auto-reverts on Stock!)
        // + 100% RT-only flag-4 portal unlock (`CRenderPhaseRaytracing::GetScanFlags` `0x140A1C5E0` bit 8):
        // - `0x0008_EFD0` (5B): always refresh interior status even when static prop ctor left bit 0x40 == 0
        // - `0x0008_F012` / `0x0008_F020` (6B+6B): remove `{1,13,16}` type filter on built-in `CEntity+0xA4` room fallback
        // - `0x00A1_C5EA` (1B): set bit 8 (`0x100`) on `CRenderPhaseRaytracing` ONLY (verified ONLY tested at `0x145240379`)
        if parse_bvh_bool_env("DARNER_MLO_ROOMID").unwrap_or(true) {
            patches.push((base + 0x0008_EFD0, &[0xF6, 0xC2, 0x40, 0x75, 0x0D], &[0x90, 0x90, 0x90, 0xEB, 0x0D]));
            patches.push((base + 0x0008_F012, &[0x0F, 0x87, 0x9F, 0x00, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            patches.push((base + 0x0008_F020, &[0x0F, 0x83, 0x91, 0x00, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            patches.push((base + 0x00A1_C5EA, &[0x00], &[0x01]));
        }
        // Load-time `< 10 cm` clutter BVH promotion (`0x52EC7A0` + `0x5291290`) & near/interior
        // `5m x 5m` grid eviction bypass (`0x32635FF`, 35B zero-clobber stub; auto-disabled on Stock).
        if parse_bvh_bool_env("DARNER_BVH_CLUTTER_PROMOTE").unwrap_or(true) {
            BVH_CLUTTER_PROMOTE_ENABLED.store(true, Ordering::Release);
            BVH_CLUTTER_GET_DRAWABLE_FN.store(base + 0x04E9_1330, Ordering::Release);
            BVH_CLUTTER_RT_SHADER_IDX_FN.store(base + 0x052E_D320, Ordering::Release);
            hooks.push((
                "clutter_init_rt_flags",
                darner_game::hooks::Function {
                    rva: 0x052E_C7A0,
                    entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE],
                    rip_relative: &[],
                },
                clutter_init_rt_flags_detour as *const () as usize,
                &BVH_CLUTTER_INIT_RT_ORIG,
            ));
            hooks.push((
                "clutter_init_phase_vis",
                darner_game::hooks::Function {
                    rva: 0x0529_1290,
                    entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28],
                    rip_relative: &[],
                },
                clutter_init_phase_vis_detour as *const () as usize,
                &BVH_CLUTTER_PHASE_VIS_ORIG,
            ));
            let stub = build_grid_bypass_stub(
                (&BVH_GRID_BYPASS_DIST_SQ_BITS as *const AtomicU32) as usize,
            );
            // SAFETY: verified 8-byte `cmp dword ptr [rsp+0x198], 0` at `0x32635FF` before title code runs;
            // 35-byte stub fits within `SLOT=48` and preserves every register while setting `ZF=1` on bypass.
            match unsafe {
                darner_loader::call_stub(
                    base + 0x0326_35FF,
                    &[0x83, 0xBC, 0x24, 0x98, 0x01, 0x00, 0x00, 0x00],
                    &stub,
                )
            } {
                Ok(()) => tracing::info!("hook: installed near/interior 5m grid bypass stub at title+0x32635ff"),
                Err(e) => tracing::warn!("hook: 5m grid bypass stub at title+0x32635ff not placed: {e}"),
            }
        }
        let _ = BVH_CODE_PATCHES.set(patches);
        if bvh_tweaks_active() {
            sync_bvh_code_patches(true);
            tracing::info!(
                tree_rva = format_args!("{:#x}", p.rva),
                ped_rva = format_args!("{:#x}", ped_lod.rva),
                "hook: RTXPT v2 HD 3D-tree + Ped LOD0 code patches enabled (auto-reverts when switching to Stock)"
            );
        }
    }
    for (name, f, hook, original) in hooks {
        // SAFETY: verified retail image hash mapped at `base`, before title code starts.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::info!("hook: {name} at title+{:#x} (BVH tier={target}, unified={unified})", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{build_grid_bypass_stub, fence_reached, map_upscaler_mode};

    #[test]
    fn grid_bypass_stub_fits_slot_and_targets_exact_offsets() {
        let addr = 0x1122_3344_5566_7788usize;
        let stub = build_grid_bypass_stub(addr);
        assert_eq!(stub.len(), 35);
        assert!(stub.len() <= 48);
        assert_eq!(&stub[3..11], &(addr as u64).to_le_bytes());
        // `jae +3` at offset 0x15 (next IP 0x17) must land on `.vanilla` (`0x1A`: `cmp [rsp+0x1A0], 0`).
        assert_eq!(stub[0x15], 0x73);
        assert_eq!(stub[0x16], 0x03);
        assert_eq!(&stub[0x1A..0x22], &[0x83, 0xBC, 0x24, 0xA0, 0x01, 0x00, 0x00, 0x00]);
        assert_eq!(stub[0x22], 0xC3);
    }

    #[test]
    fn fence_wait_uses_the_titles_wrapping_comparison() {
        assert!(fence_reached(42, 42));
        assert!(!fence_reached(41, 42));
        assert!(fence_reached(1, u64::MAX - 1));
        assert!(!fence_reached(0x0080_0000_0000_0000, 0));
    }

    #[test]
    fn map_upscaler_mode_handles_series_s_fallback_and_pc_upscaler() {
        // Without a PC upscaler answering, Series S native mode 7 falls back to TAA2 (6).
        assert_eq!(map_upscaler_mode(7, 0x40, false), 6);
        assert_eq!(map_upscaler_mode(7, 0x00, false), 6);
        assert_eq!(map_upscaler_mode(6, 0x40, false), 6);

        // With a ready PC upscaler answering, mode 6 with cap bit 0x40 maps to 7,
        // mode 6 without cap bit stays 6, and native mode 7 stays 7.
        assert_eq!(map_upscaler_mode(6, 0x40, true), 7);
        assert_eq!(map_upscaler_mode(6, 0x00, true), 6);
        assert_eq!(map_upscaler_mode(7, 0x40, true), 7);

        // Unrelated modes remain unchanged in both directions.
        for mode in [0, 1, 5, 8] {
            assert_eq!(map_upscaler_mode(mode, 0x40, false), mode);
            assert_eq!(map_upscaler_mode(mode, 0x40, true), mode);
        }
    }
}
