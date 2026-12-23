use std::fs::{self, OpenOptions};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

use assert_cmd::Command;
use zipit_testkit::{compare_trees, noise};

fn game(parent: &Path) -> std::path::PathBuf {
    let game = parent.join("MyGame");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::write(game.join("readme.txt"), "hello").unwrap();
    fs::write(game.join("data/level.bin"), noise("level", 300_000)).unwrap();
    game
}

/// Runs zipit in `cwd`; returns exit code, stdout and stderr.
fn zipit(cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::cargo_bin("zipit").unwrap().current_dir(cwd).args(args).output().unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (out.status.code().unwrap(), text(out.stdout), text(out.stderr))
}

#[test]
fn pack_then_extract_with_default_names() {
    let dir = tempfile::tempdir().unwrap();
    let game = game(dir.path());
    let (code, out, err) = zipit(dir.path(), &["pack", "MyGame"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("MyGame.zipit: ") && out.contains(", was 293.0 KB ("), "{out}");
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::rename(dir.path().join("MyGame.zipit"), elsewhere.join("MyGame.zipit")).unwrap();
    let (code, out, err) = zipit(dir.path(), &["extract", r"elsewhere\MyGame.zipit"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("2 files") && out.contains("293.0 KB"), "{out}");
    assert_eq!(compare_trees(&game, &elsewhere.join("MyGame")), Ok(()));
}

#[test]
fn pack_dot_uses_the_real_folder_name() {
    let dir = tempfile::tempdir().unwrap();
    let game = game(dir.path());
    let (code, _, err) = zipit(&game, &["pack", "."]);
    assert_eq!(code, 0, "{err}");
    assert!(dir.path().join("MyGame.zipit").is_file());
}

#[test]
fn pack_drive_root_asks_for_a_name() {
    let dir = tempfile::tempdir().unwrap();
    let (code, _, err) = zipit(dir.path(), &["pack", r"C:\"]);
    assert_eq!(code, 2);
    assert!(err.contains("-o"), "{err}");
}

#[test]
fn packing_an_archive_asks_for_a_name() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["backup.zipit", "photo.jpg", "photo.ZIPIT"] {
        fs::write(dir.path().join(name), "precious").unwrap();
    }
    for args in [&["pack", "backup.zipit"][..], &["pack", "photo.jpg", "photo.ZIPIT"]] {
        let (code, _, err) = zipit(dir.path(), args);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("-o") && !err.contains("--overwrite"), "{err}");
    }
}

#[test]
fn refuses_to_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    fs::write(dir.path().join("MyGame.zipit"), "precious").unwrap();
    let (code, _, err) = zipit(dir.path(), &["pack", "MyGame"]);
    assert_eq!(code, 1);
    assert!(err.contains("MyGame.zipit") && err.contains("--overwrite"), "{err}");
    assert_eq!(fs::read(dir.path().join("MyGame.zipit")).unwrap(), b"precious");

    assert_eq!(zipit(dir.path(), &["pack", "MyGame", "--overwrite"]).0, 0);
    let (code, _, err) = zipit(dir.path(), &["extract", "MyGame.zipit"]);
    assert_eq!(code, 1);
    assert!(err.contains("readme.txt") && err.contains("--overwrite"), "{err}");
    assert_eq!(zipit(dir.path(), &["extract", "MyGame.zipit", "--skip-existing"]).0, 0);
    assert_eq!(zipit(dir.path(), &["extract", "MyGame.zipit", "--overwrite"]).0, 0);
    assert_eq!(
        zipit(dir.path(), &["extract", "MyGame.zipit", "--overwrite", "--skip-existing"]).0,
        2
    );
}

#[test]
fn skipped_files_give_exit_code_3() {
    let dir = tempfile::tempdir().unwrap();
    let game = game(dir.path());
    let _hold = OpenOptions::new().read(true).share_mode(0).open(game.join("readme.txt")).unwrap();
    let (code, _, err) = zipit(dir.path(), &["pack", "MyGame"]);
    assert_eq!(code, 3);
    assert!(err.contains("readme.txt"), "{err}");
    let old = fs::read(dir.path().join("MyGame.zipit")).unwrap();
    let (code, out, err) = zipit(dir.path(), &["pack", "MyGame", "--overwrite"]);
    assert_eq!(code, 3);
    assert!(out.starts_with("MyGame (2).zipit: "), "{out}");
    assert!(err.contains("MyGame.zipit was not replaced"), "{err}");
    assert!(fs::read(dir.path().join("MyGame.zipit")).unwrap() == old);
}

#[test]
fn list_shows_sizes_and_names() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    zipit(dir.path(), &["pack", "MyGame"]);
    let (code, out, _) = zipit(dir.path(), &["list", "MyGame.zipit"]);
    assert_eq!(code, 0);
    let line = |name: &str| out.lines().find(|l| l.ends_with(name)).unwrap_or_default().to_owned();
    assert!(line("data/level.bin").contains("293.0 KB"), "{out}");
    assert!(line("readme.txt").contains("5 B"), "{out}");
}

#[test]
fn test_reports_ok_or_damaged() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    zipit(dir.path(), &["pack", "MyGame"]);
    let (code, out, _) = zipit(dir.path(), &["test", "MyGame.zipit"]);
    assert_eq!((code, out.contains("OK")), (0, true), "{out}");

    // The noise file is stored as is, so a byte in the middle belongs to it.
    let archive = dir.path().join("MyGame.zipit");
    let file = OpenOptions::new().read(true).write(true).open(&archive).unwrap();
    let mut byte = [0];
    file.seek_read(&mut byte, 150_000).unwrap();
    file.seek_write(&[byte[0] ^ 1], 150_000).unwrap();
    drop(file);
    let (code, out, err) = zipit(dir.path(), &["test", "MyGame.zipit"]);
    assert_eq!(code, 3);
    assert!(err.contains("level.bin") && !err.contains("readme.txt"), "{err}");
    assert!(!out.contains("OK"));
}

#[test]
fn not_an_archive_is_a_clear_message() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("photo.jpg"), "not really").unwrap();
    let (code, _, err) = zipit(dir.path(), &["extract", "photo.jpg"]);
    assert_eq!(code, 1);
    assert!(err.contains("photo.jpg is not an archive zipit can open"), "{err}");
    assert_eq!(zipit(dir.path(), &["list", "missing.zipit"]).0, 1);
}

#[test]
fn only_accepts_both_kinds_of_slash() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    zipit(dir.path(), &["pack", "MyGame"]);
    for (name, dest) in [(r"data\level.bin", "x"), ("data/level.bin", "y"), (r".\data\", "z")] {
        let (code, _, err) =
            zipit(dir.path(), &["extract", "MyGame.zipit", "--only", name, "-o", dest]);
        assert_eq!(code, 0, "{name}: {err}");
        assert!(dir.path().join(dest).join("data/level.bin").is_file());
        assert!(!dir.path().join(dest).join("readme.txt").exists());
    }
}

#[test]
fn several_inputs_are_named_after_the_first() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    fs::write(dir.path().join("notes.txt"), "x").unwrap();
    let (code, _, err) = zipit(dir.path(), &["pack", "MyGame", "notes.txt"]);
    assert_eq!(code, 0, "{err}");
    let (_, out, _) = zipit(dir.path(), &["list", "MyGame.zipit"]);
    assert!(out.contains("MyGame/readme.txt") && out.contains("notes.txt"), "{out}");
}

/// The shell turns `"MyGame\"` into a name that ends with a quote.
#[test]
fn a_quote_left_by_the_shell_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    let (code, _, err) = zipit(dir.path(), &["pack", "MyGame\""]);
    assert_eq!(code, 0, "{err}");
    assert!(dir.path().join("MyGame.zipit").is_file());
}

#[test]
fn a_single_file_loses_its_extension() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("notes.txt"), "x").unwrap();
    assert_eq!(zipit(dir.path(), &["pack", "notes.txt"]).0, 0);
    assert_eq!(zipit(dir.path(), &["extract", "notes.zipit"]).0, 0);
    assert!(dir.path().join("notes/notes.txt").is_file());
}
