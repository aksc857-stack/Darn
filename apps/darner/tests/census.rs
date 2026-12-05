use std::path::Path;
use std::process::Command;

#[test]
fn census_fails_when_a_requested_path_is_missing() {
    let valid = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let missing = valid.with_extension("missing-census-input");
    assert!(!missing.exists());

    let output = Command::new(env!("CARGO_BIN_EXE_darner"))
        .arg("census")
        .args([&valid, &missing])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "census succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("Cargo.missing-census-input"), "{stderr}");
}

#[test]
fn census_accepts_a_valid_path_with_no_pe_images() {
    let valid = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let output = Command::new(env!("CARGO_BIN_EXE_darner"))
        .arg("census")
        .arg(valid)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("0 images scanned, 0 unreadable"));
}

#[test]
fn census_totals_the_images_column() {
    // The CLI's own binary is a real PE32+ image, so scanning it fills the
    // table instead of leaving it empty. Each row's last cell is the number of
    // images importing that DLL; the TOTAL row must carry that column's sum
    // like the four to its left.
    let exe = Path::new(env!("CARGO_BIN_EXE_darner"));
    let output = Command::new(exe).arg("census").arg(exe).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("1 images scanned, 0 unreadable"),
        "{stdout}"
    );

    let table: Vec<&str> = stdout
        .lines()
        .skip_while(|line| !line.starts_with("dll "))
        .skip(1)
        .take_while(|line| !line.is_empty())
        .collect();
    let (total, rows) = table.split_last().expect("the table has no TOTAL row");
    let cells = total
        .strip_prefix("TOTAL")
        .unwrap_or_else(|| panic!("last table row is not TOTAL: {total:?}"));
    let totals: Vec<usize> = cells
        .split_whitespace()
        .map(|cell| cell.parse().unwrap())
        .collect();
    assert_eq!(totals.len(), 5, "TOTAL must show five columns: {total:?}");

    let images: usize = rows
        .iter()
        .map(|row| {
            row.split_whitespace()
                .last()
                .unwrap()
                .parse::<usize>()
                .unwrap()
        })
        .sum();
    assert_eq!(totals[4], images, "TOTAL's images cell is the column's sum");
    assert!(images > 1, "the CLI imports more than one DLL: {images}");
}
