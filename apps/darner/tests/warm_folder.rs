#![cfg(windows)]

use std::{fs, path::Path, process::Command};

fn write_book(dir: &Path, count: u8) {
    fs::create_dir_all(dir).unwrap();
    let mut book = Vec::new();
    for n in 0..count {
        let mut recipe = vec![n; 16];
        recipe.extend([1, 5]);
        recipe.extend([7; 32]);
        recipe.push(0);
        book.extend((recipe.len() as u32).to_le_bytes());
        book.extend(recipe);
    }
    fs::write(dir.join("known-pipelines.bin"), book).unwrap();
    fs::write(dir.join("known-shaders.bin"), []).unwrap();
}

#[test]
fn parent_and_workers_read_the_selected_pipeline_book() {
    let root = tempfile::tempdir().unwrap();
    let title = root.path().join("title");
    let cache = root.path().join("cache");
    let data = root.path().join("data");
    let saved = root.path().join("saved pipelines");
    let override_dir = root.path().join("override pipelines");
    fs::create_dir(&title).unwrap();
    fs::create_dir_all(data.join("00000000")).unwrap();
    write_book(&cache.join("pipelines"), 1);
    write_book(&saved, 2);
    write_book(&override_dir, 3);

    let mut warm = Command::new(env!("CARGO_BIN_EXE_darner"));
    warm.args(["warm", "--jobs", "1"])
        .current_dir(root.path())
        .env("LOCALAPPDATA", root.path())
        .env("DARNER_HOME", root.path().join("home"))
        .env("DARNER_DATA_DIR", &data)
        .env("DARNER_GAME_DIR", &title)
        .env("DARNER_CACHE_DIR", &cache)
        .env_remove("DARNER_PIPELINE_CACHE_DIR")
        .env_remove("DARNER_CACHE_DIR_PICKED");
    let check = |command: &mut Command, count| {
        let output = command.output().unwrap();
        let log = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{log} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(log.contains(&format!("{count} pipelines known,")), "{log}");
        // Every selected recipe is reported back by the child, even though
        // these synthetic records deliberately have no usable host shader.
        assert!(log.contains(&format!("{count} made in ")), "{log}");
    };
    check(&mut warm, 1);
    fs::write(
        data.join("00000000/settings.ini"),
        format!("pipeline_cache_dir = {}\n", saved.display()),
    )
    .unwrap();
    check(&mut warm, 2);
    check(warm.env("DARNER_PIPELINE_CACHE_DIR", override_dir), 3);
}
