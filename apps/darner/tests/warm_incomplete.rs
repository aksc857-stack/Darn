#![cfg(windows)]

use std::{fs, process::Command};

#[test]
fn an_unanswered_pipeline_cannot_complete_a_warm() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let title = root.path().join("title");
    fs::create_dir(&title).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_darner"))
            .args(args)
            .current_dir(root.path())
            .env("LOCALAPPDATA", root.path())
            .env("DARNER_HOME", &home)
            .env("DARNER_GAME_DIR", &title)
            .env_remove("DARNER_CACHE_DIR")
            .env_remove("DARNER_CONFIG")
            .env_remove("DARNER_CACHE_DIR_PICKED")
            .env_remove("DARNER_PIPELINE_CACHE_DIR")
            .output()
            .unwrap()
    };
    // Prime the translator stamp before creating the synthetic pipeline book.
    assert!(run(&["warm", "--jobs", "1"]).status.success());
    let pipelines = home.join("cache/pipelines");
    let marked = || {
        home.join("warmed")
            .read_dir()
            .is_ok_and(|mut entries| entries.next().is_some())
    };
    // A recorded compute recipe whose companion shader journal is missing.
    let mut recipe = vec![0; 16];
    recipe.extend([1, 5]);
    recipe.extend([7; 32]);
    recipe.push(0);
    let mut journal = (recipe.len() as u32).to_le_bytes().to_vec();
    journal.extend(recipe);
    fs::write(pipelines.join("known-pipelines.bin"), journal).unwrap();
    let preload = ["preload", "--all", "--jobs", "1"];
    let missing = run(&preload);
    assert!(!marked(), "the next launch must still be able to retry");
    assert!(
        !missing.status.success(),
        "a worker exited without answering the recipe"
    );
    assert!(String::from_utf8_lossy(&missing.stderr).contains("preload is incomplete"));

    // With a readable journal the child can answer "no host pipeline".
    // This is a legitimate result and should finish the pass.
    fs::write(pipelines.join("known-shaders.bin"), []).unwrap();
    let answered = run(&preload);
    assert!(
        answered.status.success(),
        "{}",
        String::from_utf8_lossy(&answered.stderr)
    );
    assert!(marked());
}
