//! Fingerprint of the translator's own source, for the shader cache key
//! (`darner-gpu`'s `shader_cache`): a rebuilt executable whose translator did
//! not change keeps its cached translations. Also lists every `DARNER_*`
//! switch the translator reads, whose values join the key at run time.
//! Reads only this crate's `src` folder; writes nothing but cargo directives.

use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// FNV-1a, 64 bits, two lanes with different offsets: a mismatch only costs
/// a cache miss, so this need not be cryptographic.
fn fnv(state: &mut [u64; 2], bytes: &[u8]) {
    for &b in bytes {
        for (i, s) in state.iter_mut().enumerate() {
            *s ^= u64::from(b) ^ (i as u64 * 0x9e);
            *s = s.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

fn main() {
    // Read when the script runs, not baked in when it is compiled: worktrees sharing a target
    // folder can be given one compiled script, which then scanned another tree's sources (the
    // switch list missed DARNER_LEGACY_FINITE and three more, and the source hash was another's).
    let src = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR")).join("src");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let mut list = Vec::new();
    files(&src, &mut list);
    list.sort();
    let mut state = [0xcbf2_9ce4_8422_2325u64, 0x8422_2325_cbf2_9ce4u64];
    let mut switches = std::collections::BTreeSet::new();
    for p in &list {
        let rel = p.strip_prefix(&src).unwrap_or(p).to_string_lossy().replace('\\', "/");
        let text = std::fs::read(p).unwrap_or_default();
        fnv(&mut state, rel.as_bytes());
        fnv(&mut state, &(text.len() as u64).to_le_bytes());
        fnv(&mut state, &text);
        let s = String::from_utf8_lossy(&text);
        let mut rest = &s[..];
        while let Some(at) = rest.find("\"DARNER_") {
            let tail = &rest[at + 1..];
            let end = tail
                .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
                .unwrap_or(tail.len());
            if tail[end..].starts_with('"') {
                switches.insert(tail[..end].to_string());
            }
            rest = &tail[end..];
        }
    }
    println!("cargo:rustc-env=DARNER_SHADER_SOURCE_HASH={:016x}{:016x}", state[0], state[1]);
    let joined: Vec<_> = switches.into_iter().collect();
    println!("cargo:rustc-env=DARNER_SHADER_SWITCHES={}", joined.join(","));
    stage_test_agility();
}

/// Optional Windows 10 SM 6.6 unit-test support: when `DARNER_TEST_AGILITY_DIR`
/// points to a folder containing Microsoft's `D3D12Core.dll`, detects its SDK
/// version from `VS_FIXEDFILEINFO` (overridable via `DARNER_TEST_AGILITY_VERSION`),
/// stages the runtime DLLs into `target/<profile>/deps/D3D12/`, and enables
/// `cfg(darner_test_agility)` so test binaries export `D3D12SDKVersion` and
/// `D3D12SDKPath` without affecting library/binary targets or default builds.
fn stage_test_agility() {
    println!("cargo:rustc-check-cfg=cfg(darner_test_agility)");
    println!("cargo:rerun-if-env-changed=DARNER_TEST_AGILITY_DIR");
    println!("cargo:rerun-if-env-changed=DARNER_TEST_AGILITY_VERSION");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let Some(dir) = std::env::var_os("DARNER_TEST_AGILITY_DIR")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
    else {
        return;
    };
    let core = dir.join("D3D12Core.dll");
    println!("cargo:rerun-if-changed={}", core.display());
    let Ok(bytes) = std::fs::read(&core) else {
        println!(
            "cargo:warning=DARNER_TEST_AGILITY_DIR ({}) has no D3D12Core.dll; skipping test Agility SDK setup",
            dir.display()
        );
        return;
    };
    let version = std::env::var("DARNER_TEST_AGILITY_VERSION")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&v| v >= 600)
        .or_else(|| agility_version(&bytes));
    let Some(version) = version else {
        println!(
            "cargo:warning=could not read Agility SDK version from {}; set DARNER_TEST_AGILITY_VERSION",
            core.display()
        );
        return;
    };
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    // OUT_DIR is `target/<profile>/build/<pkg>-<hash>/out` -> 3 parents up is `target/<profile>`.
    if let Some(profile_dir) = out_dir.parent().and_then(Path::parent).and_then(Path::parent) {
        let stage_dir = profile_dir.join("deps").join("D3D12");
        if std::fs::create_dir_all(&stage_dir).is_ok() {
            for dll in [
                "D3D12Core.dll",
                "d3d12SDKLayers.dll",
                "D3D12StateObjectCompiler.dll",
                "d3d10warp.dll",
            ] {
                let src = dir.join(dll);
                if !src.is_file() {
                    continue;
                }
                let dst = stage_dir.join(dll);
                let same = std::fs::metadata(&src)
                    .ok()
                    .zip(std::fs::metadata(&dst).ok())
                    .is_some_and(|(a, b)| {
                        a.len() == b.len() && a.modified().ok() == b.modified().ok()
                    });
                if !same {
                    let _ = std::fs::copy(&src, &dst);
                }
            }
        }
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        let def = out_dir.join("darner-test-agility.def");
        let _ = std::fs::write(&def, "EXPORTS\nD3D12SDKVersion DATA\nD3D12SDKPath DATA\n");
        println!("cargo:rustc-link-arg-tests={}", def.display());
    }
    println!("cargo:rustc-cfg=darner_test_agility");
    println!("cargo:rustc-env=TEST_AGILITY_SDK_VERSION={version}");
}

/// Reads `1.<sdk>.<patch>.0` from a PE file's `VS_FIXEDFILEINFO` block.
fn agility_version(dll: &[u8]) -> Option<u32> {
    let signature = 0xFEEF_04BD_u32.to_le_bytes();
    let at = dll.windows(4).position(|w| w == signature)?;
    let most = u32::from_le_bytes(dll.get(at + 8..at + 12)?.try_into().ok()?);
    let (major, minor) = (most >> 16, most & 0xffff);
    (major == 1 && minor >= 600).then_some(minor)
}
