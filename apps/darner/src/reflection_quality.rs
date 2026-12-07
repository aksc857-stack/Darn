use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use anyhow::{Result, bail, ensure};
use darner_loader::callhook::{Regs, hook_entry};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const QUALITY_AT: usize = 0x4c4;
const CURRENT_AT: usize = 0x848;
const TITLE_QUALITY: i32 = -1;
const UNREAD: i32 = i32::MIN;

static ASKED: AtomicI32 = AtomicI32::new(TITLE_QUALITY);
static MANAGER: AtomicUsize = AtomicUsize::new(0);
static LAST_CURRENT: AtomicI32 = AtomicI32::new(UNREAD);

pub(super) fn install(image: &darner_loader::LoadedImage, hash: &str) -> Result<()> {
    let Some(quality) = std::env::var_os("DARNER_DIAG_REFLECTION_QUALITY") else {
        return Ok(());
    };
    let quality = match quality.to_str() {
        Some("title") => TITLE_QUALITY,
        Some("low") => 0,
        Some("ultra") => 3,
        _ => bail!("DARNER_DIAG_REFLECTION_QUALITY requires title, low or ultra"),
    };
    ensure!(hash == BUILD, "Reflection quality requires the matching retail title");
    let sites: [(usize, usize, &str, darner_loader::callhook::Before); 2] = [
        (0x4f_6c90, 8, "d00e32ab3bc181b7f5942f0d8fab2e5cab33ca1db2f216fca55275195d6b5587", read_current),
        (0x1d7_0c40, 12, "8fe52c87864b237cf47f2e11697db6ab381c38d6ada94e602efd3be6726081bf", set_incoming),
    ];
    let mut matched = Vec::new();
    for (rva, len, digest, callback) in sites {
        ensure!(rva + len <= image.info().size_of_image as usize, "Reflection quality hook outside title image");
        let address = image.base() + rva;
        // SAFETY: the matching image contains this code range.
        let bytes = unsafe { std::slice::from_raw_parts(address as *const u8, len) };
        ensure!(blake3::hash(bytes).to_hex().as_str() == digest, "Reflection quality hook mismatch at {rva:#x}");
        matched.push((address, bytes.to_vec(), callback));
    }
    ASKED.store(quality, Ordering::Relaxed);
    for (address, bytes, callback) in matched {
        // SAFETY: the validated instructions are position independent. Title threads have not started.
        unsafe { hook_entry(address, &bytes, callback) }?;
    }
    Ok(())
}

unsafe extern "C" fn set_incoming(regs: *mut Regs) {
    // SAFETY: the hook receives saved registers. RDX is the title's writable settings block.
    let (manager, field) = unsafe { ((*regs).rcx as usize, ((*regs).rdx as usize + QUALITY_AT) as *mut i32) };
    // SAFETY: the setting is an aligned I32 in the incoming block.
    let before = unsafe { field.read() };
    let quality = ASKED.load(Ordering::Relaxed);
    let applied = if quality == TITLE_QUALITY { before } else { quality };
    if applied != before {
        // SAFETY: the apply thread owns the incoming block.
        unsafe { field.write(applied) };
    }
    let previous = MANAGER.swap(manager, Ordering::Release);
    if previous != manager || applied != before {
        eprintln!("Reflection quality at title apply before={before} applied={applied}");
    }
}

unsafe extern "C" fn read_current(regs: *mut Regs) {
    // SAFETY: the hook receives saved registers. RCX is the settings manager.
    let manager = unsafe { (*regs).rcx as usize };
    if manager == 0 || manager != MANAGER.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: the manager stores the active settings block inline. The aligned I32 is read once.
    let current = unsafe { ((manager + CURRENT_AT + QUALITY_AT) as *const i32).read_volatile() };
    if current != LAST_CURRENT.swap(current, Ordering::Relaxed) {
        let asked = ASKED.load(Ordering::Relaxed);
        let confirmed = asked == TITLE_QUALITY || current == asked;
        eprintln!("Reflection quality in active title settings current={current} asked={asked} confirmed={confirmed}");
    }
}
