//! darner.exe's export directory: what Windows and mods look up in it by name (build.rs).
#![cfg(all(windows, target_env = "msvc"))]

/// The names in a PE32+ file's export directory.
fn export_names(exe: &[u8]) -> Vec<String> {
    let u16_at = |at: usize| u16::from_le_bytes(exe[at..at + 2].try_into().unwrap()) as usize;
    let u32_at = |at: usize| u32::from_le_bytes(exe[at..at + 4].try_into().unwrap()) as usize;
    let pe = u32_at(0x3c);
    assert_eq!(&exe[pe..pe + 4], b"PE\0\0");
    let sections = u16_at(pe + 6);
    let optional = pe + 24;
    let first_section = optional + u16_at(pe + 20);
    // The file offset of an address in the image.
    let offset = |rva: usize| -> usize {
        (0..sections)
            .map(|i| first_section + 40 * i)
            .find_map(|s| {
                let (virtual_size, address, raw) = (u32_at(s + 8), u32_at(s + 12), u32_at(s + 20));
                (address..address + virtual_size).contains(&rva).then(|| rva - address + raw)
            })
            .expect("the address is in a section")
    };
    // PE32+: the data directories start at 112, exports first.
    let directory = u32_at(optional + 112);
    assert_ne!(directory, 0, "darner.exe exports nothing");
    let exports = offset(directory);
    let (count, names) = (u32_at(exports + 24), offset(u32_at(exports + 32)));
    (0..count)
        .map(|i| {
            let at = offset(u32_at(names + 4 * i));
            let end = exe[at..].iter().position(|&b| b == 0).unwrap();
            String::from_utf8_lossy(&exe[at..at + end]).into_owned()
        })
        .collect()
}

#[test]
fn exports_the_direct3d_version_and_the_mods_controller() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_darner")).expect("darner.exe is built for the tests");
    let names = export_names(&exe);
    for name in ["D3D12SDKVersion", "D3D12SDKPath", "darner_controller"] {
        assert!(names.iter().any(|n| n == name), "{name} is not exported: {names:?}");
    }
}
