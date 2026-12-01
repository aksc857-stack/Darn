//! Opt-in unattended runs on a desktop that is never displayed. Audio is
//! muted before title code starts; rendering and audio mixing still run.

use anyhow::{Context, Result};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IAudioSessionManager, IMMDeviceEnumerator, ISimpleAudioVolume,
    MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::StationsAndDesktops::{
    GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;

/// Keep empty, muted process sessions alive until the title opens its streams.
pub(crate) struct Background {
    _volumes: Vec<ISimpleAudioVolume>,
}

pub(crate) fn prepare() -> Result<Option<Background>> {
    if std::env::var_os("DARNER_BENCH_BACKGROUND").is_none_or(|v| v != "1") {
        return Ok(None);
    }
    // The launcher assigns STARTUPINFO.lpDesktop at process creation. Merely
    // changing this thread's desktop would leave later GUI threads on the
    // process's original desktop. Refuse to run if the launcher was bypassed.
    // SAFETY: queries of our own thread and valid COM interfaces, with sized
    // output buffers; no title/audio streams have started yet.
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId())?;
        let mut name = [0u16; 256];
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            None,
        )?;
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        anyhow::ensure!(
            String::from_utf16_lossy(&name[..end]).starts_with("Darner-bench-"),
            "background benchmarks must be started by scripts/benchmark.ps1"
        );

        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .context("benchmark audio COM")?;
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut volumes = Vec::new();
        for i in 0..devices.GetCount()? {
            let device = devices.Item(i)?;
            let manager: IAudioSessionManager = device.Activate(CLSCTX_ALL, None)?;
            // A null GUID and flags=0 name this process's default session,
            // not the endpoint/master volume or another application's audio.
            let volume = manager.GetSimpleAudioVolume(None, 0)?;
            volume.SetMute(true, std::ptr::null())?;
            anyhow::ensure!(volume.GetMute()?.as_bool(), "benchmark audio did not mute");
            volumes.push(volume);
        }
        println!(
            "benchmark      inactive desktop; {} process audio endpoints muted",
            volumes.len()
        );
        Ok(Some(Background { _volumes: volumes }))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "own process on the ordinary desktop with DARNER_BENCH_BACKGROUND=1; no game or GPU"]
    fn background_mode_refuses_an_unisolated_desktop_before_audio_setup() {
        assert_eq!(std::env::var("DARNER_BENCH_BACKGROUND").as_deref(), Ok("1"));
        let Err(error) = super::prepare() else { panic!("ordinary desktop was accepted"); };
        assert!(error.to_string().contains("background benchmarks must be started by scripts/benchmark.ps1"), "{error:#}");
    }
}
