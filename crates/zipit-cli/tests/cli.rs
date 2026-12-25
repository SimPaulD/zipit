use std::fs::{self, OpenOptions};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use zipit_testkit::{check_small_tree, compare_trees, noise};

fn game(parent: &Path) -> std::path::PathBuf {
    let game = parent.join("MyGame");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::write(game.join("readme.txt"), "hello").unwrap();
    fs::write(game.join("data/level.bin"), noise("level", 300_000)).unwrap();
    game
}

/// Runs zipit in `cwd`; returns exit code, stdout and stderr.
fn zipit(cwd: &Path, args: &[&str]) -> (i32, String, String) {
    zipit_with(cwd, args, "")
}

/// Also types something.
fn zipit_with(cwd: &Path, args: &[&str], typed: &str) -> (i32, String, String) {
    let mut command = Command::cargo_bin("zipit").unwrap();
    let out = command.current_dir(cwd).args(args).write_stdin(typed).output().unwrap();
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
fn a_type_zipit_cannot_create_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    for ending in ["rar", "iso"] {
        let (code, _, err) = zipit(dir.path(), &["pack", "MyGame", "-o", &format!("a.{ending}")]);
        let want = format!("zipit can't create .{ending} files. Choose .zipit, .zip, .7z or .tar");
        assert_eq!((code, err.trim_end()), (2, &*want));
    }
    // Without an ending, it is a .zipit.
    assert_eq!(zipit(dir.path(), &["pack", "MyGame", "-o", "backup"]).0, 0);
    assert!(fs::read(dir.path().join("backup")).unwrap().starts_with(b"ZIPIT"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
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
fn only_can_be_given_several_times() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    zipit(dir.path(), &["pack", "MyGame"]);
    fs::write(dir.path().join("MyGame/third"), "").unwrap();
    let only = ["extract", "MyGame.zipit", "-o", "x", "--only", "readme.txt", "--only", "data"];
    let (code, out, err) = zipit(dir.path(), &only);
    assert_eq!((code, &*err), (0, ""));
    assert!(out.starts_with("Extracting readme.txt, data to "), "{out}");
    assert!(
        dir.path().join("x/data/level.bin").is_file() && dir.path().join("x/readme.txt").is_file()
    );
    let (code, _, err) = zipit(dir.path(), &[&only[..], &["--only", "fourth"]].concat());
    assert_eq!(code, 1);
    assert!(err.contains("fourth"), "{err}");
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

fn sample(name: &str) -> String {
    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../zipit-core/tests/fixtures");
    samples.canonicalize().unwrap().join(name).to_str().unwrap().replace(r"\\?\", "")
}

#[test]
fn every_type_can_be_listed_tested_and_extracted() {
    let dir = tempfile::tempdir().unwrap();
    for (i, name) in [
        r"tar\nanazip.tar",
        r"tar\windows.tar.gz",
        r"tar\windows.tar.bz2",
        r"tar\windows.tar.xz",
        r"tar\windows.tar.zst",
        r"zip\nanazip-deflate.zip",
        r"zip\nanazip-parts.zip.002",
        r"7z\nanazip-lzma2.7z",
        r"7z\nanazip-parts.7z.003",
    ]
    .iter()
    .enumerate()
    {
        let archive = sample(name);
        let (code, out, err) = zipit(dir.path(), &["list", &archive]);
        assert_eq!((code, &*err), (0, ""), "{name}");
        assert!(out.contains("日本語.txt"), "{name}: {out}");
        let (code, out, err) = zipit(dir.path(), &["test", &archive]);
        assert_eq!((code, &*err), (0, ""), "{name}");
        assert!(out.starts_with("OK: "), "{name}: {out}");
        let dest = format!("{i}");
        let (code, _, err) = zipit(dir.path(), &["extract", &archive, "-o", &dest]);
        assert_eq!((code, &*err), (0, ""), "{name}");
        check_small_tree(&dir.path().join(dest), Duration::from_secs(2)).unwrap();
    }
    let archive = sample(r"rar\rar5_multiarchive_solid.part02.rar");
    let (code, _, err) = zipit(dir.path(), &["extract", &archive, "-o", "rar"]);
    assert_eq!((code, &*err), (0, ""));
    assert_eq!(fs::read_dir(dir.path().join("rar")).unwrap().count(), 9);
}

#[test]
fn a_document_is_an_archive_if_the_user_says_so() {
    let dir = tempfile::tempdir().unwrap();
    fs::copy(sample(r"zip\nanazip-deflate.zip"), dir.path().join("report.docx")).unwrap();
    assert_eq!(zipit(dir.path(), &["extract", "report.docx"]).0, 0);
    check_small_tree(&dir.path().join("report"), Duration::from_secs(2)).unwrap();
}

#[test]
fn a_password_is_asked_for_and_never_shown() {
    let dir = tempfile::tempdir().unwrap();
    for (name, password) in [
        (r"zip\nanazip-password-aes.zip", "correct horse"),
        (r"7z\nanazip-password-solid.7z", "correct horse"),
        (r"7z\nanazip-password-hidden.7z", "correct horse"),
        (r"rar\rar4_solid_encrypted.rar", "password"),
        (r"rar\rar5_encrypted_filenames.rar", "password"),
    ] {
        let archive = sample(name);
        let hides_names = name.contains("hidden") || name.contains("filenames");
        for command in ["test", "extract", "list"] {
            let args = [command, &archive, "-o", "out", "--overwrite"];
            let args = if command == "extract" { &args[..] } else { &args[..2] };
            let is_asked = command != "list" || hides_names;
            let (code, out, err) = zipit_with(dir.path(), args, &format!("{password}\r\n"));
            assert_eq!(code, 0, "{command} {name}: {err}");
            assert_eq!(err.contains("Password: "), is_asked, "{command} {name}: {err}");
            assert!(!out.contains("correct horse") && !err.contains("correct horse"), "{out}{err}");
            if !is_asked {
                continue;
            }
            let (code, out, err) = zipit_with(dir.path(), args, "wrong one\n");
            assert_eq!((code, &*out), (1, ""), "{command} {name}: {err}");
            assert!(err.contains("That password is wrong"), "{name}: {err}");
            assert!(!err.contains("wrong one"), "{name}: {err}");
            for nothing in ["", "\n"] {
                let (code, _, err) = zipit_with(dir.path(), args, nothing);
                assert_eq!(code, 1, "{command} {name}: {err}");
                assert!(err.contains("This archive needs a password"), "{name}: {err}");
            }
        }
    }
}

#[test]
fn archives_are_created_with_a_password_and_in_parts() {
    let dir = tempfile::tempdir().unwrap();
    let game = game(dir.path());
    let typed = "pä55 word\r\npä55 word\r\n";
    let args = ["pack", "MyGame", "-o", "a.7z", "--password", "--split", "100kb"];
    let (code, out, err) = zipit_with(dir.path(), &args, typed);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("Password: ") && err.contains("Again: "), "{err}");
    assert!(!out.contains("pä55") && !err.contains("pä55"), "{out}{err}");
    assert!(out.starts_with("a.7z.001: ") && out.contains("In 3 parts"), "{out}");
    assert_eq!(fs::metadata(dir.path().join("a.7z.001")).unwrap().len(), 100 << 10);
    let (code, _, err) =
        zipit_with(dir.path(), &["extract", "a.7z.001", "-o", "out"], "pä55 word\n");
    assert_eq!(code, 0, "{err}");
    assert_eq!(compare_trees(&game, &dir.path().join("out")), Ok(()));
}

/// The program for it is installed beside zipit, and built with everything else.
#[test]
fn archives_that_extract_themselves() {
    let dir = tempfile::tempdir().unwrap();
    let game = game(dir.path());
    let (code, out, err) = zipit(dir.path(), &["pack", "MyGame", "--exe"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("MyGame.exe: "), "{out}");
    assert_eq!(zipit(dir.path(), &["extract", "MyGame.exe", "-o", "out"]).0, 0);
    assert_eq!(compare_trees(&game, &dir.path().join("out")), Ok(()));
    let args = ["pack", "MyGame", "-o", "b.EXE", "--split", "100k"];
    let (code, out, err) = zipit(dir.path(), &args);
    assert_eq!(code, 0, "{err}");
    let want = "It needs the 3 parts of b.zipit. Keep them in the same folder.";
    assert!(out.contains(want), "{out}");
    let (code, _, err) = zipit(dir.path(), &["pack", "MyGame", "--exe", "-o", "a.zip"]);
    assert_eq!((code, err.contains("has to end in .exe")), (2, true), "{err}");
}

#[test]
fn a_password_that_was_typed_wrong_locks_nothing() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    let args = ["pack", "MyGame", "--password"];
    for (typed, code, want) in [
        ("one\ntwo\n", 1, "The two passwords are different."),
        ("one\n", 1, "The two passwords are different."),
        ("", 1, "Nothing was typed."),
        ("\n\n", 1, "Nothing was typed."),
    ] {
        let (found, _, err) = zipit_with(dir.path(), &args, typed);
        assert_eq!((found, err.contains(want)), (code, true), "{typed:?}: {err}");
    }
    let args = ["pack", "MyGame", "--password", "-o", "a.tar.gz"];
    let (code, _, err) = zipit_with(dir.path(), &args, "");
    assert_eq!(code, 2);
    // Without asking first.
    assert!(err.contains("can have a password") && !err.contains("Password: "), "{err}");
    let (code, _, err) = zipit(dir.path(), &["pack", "MyGame", "--split", "5 apples"]);
    assert_eq!(code, 2);
    assert!(err.contains("a size like 700MB or 4GB"), "{err}");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn originals_that_stay_are_mentioned() {
    let dir = tempfile::tempdir().unwrap();
    let game = game(dir.path());
    let args = ["pack", "MyGame", "-o", r"MyGame\a.zip", "--recycle"];
    let (code, _, err) = zipit(dir.path(), &args);
    assert_eq!(code, 3, "{err}");
    let want = "The originals stay where they are, because the new archive is in the same folder.";
    assert!(err.contains(want), "{err}");
    assert!(game.join("readme.txt").exists());
}

#[test]
fn what_an_archive_lacks_is_listed() {
    let dir = tempfile::tempdir().unwrap();
    let whole = fs::read(sample(r"tar\nanazip.tar")).unwrap();
    fs::write(dir.path().join("cut.tar"), &whole[..whole.len() / 2]).unwrap();
    for args in [&["list", "cut.tar"][..], &["test", "cut.tar"], &["extract", "cut.tar"]] {
        let (code, _, err) = zipit(dir.path(), args);
        assert_eq!(code, 3, "{args:?} {err}");
        assert!(err.contains("the archive is cut short or damaged"), "{args:?} {err}");
    }
}

#[test]
fn a_folder_with_the_archives_name_is_not_doubled() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    let tar = std::process::Command::new(r"C:\Windows\System32\tar.exe")
        .args(["-cf", "MyGame.tar", "MyGame"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(tar.success());
    let game = dir.path().join("MyGame");
    fs::remove_dir_all(&game).unwrap();
    let (code, out, err) = zipit(dir.path(), &["extract", "MyGame.tar"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.lines().any(|line| line.ends_with(&format!("to {}", game.display()))), "{out}");
    assert_eq!(fs::read(game.join("readme.txt")).unwrap(), b"hello");
    // Into a folder that was named, everything goes as it is.
    assert_eq!(zipit(dir.path(), &["extract", "MyGame.tar", "-o", r"x\MyGame"]).0, 0);
    assert!(dir.path().join(r"x\MyGame\MyGame\readme.txt").is_file());
}

#[test]
fn archives_can_be_changed() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    for (name, data) in [("new.txt", "new"), ("photos/1.jpg", "one"), ("photos/2.jpg", "two")] {
        fs::create_dir_all(dir.path().join("photos")).unwrap();
        fs::write(dir.path().join(name), data).unwrap();
    }
    for archive in ["My Notes.zip", "My Notes.7z", "My Notes.zipit", "My Notes.tar.gz"] {
        assert_eq!(zipit(dir.path(), &["pack", "MyGame", "-o", archive]).0, 0);
        let files = || {
            let (code, out, err) = zipit(dir.path(), &["list", archive]);
            assert_eq!(code, 0, "{err}");
            let lines = out.lines().filter(|line| !line.ends_with('/'));
            let mut names: Vec<_> = lines.filter_map(|line| line.get(12..)).collect();
            names.pop();
            names.sort();
            names.join(" ")
        };
        let run = |args: &[&str], said: &str| {
            let (code, out, err) = zipit(dir.path(), args);
            let size = fs::metadata(dir.path().join(archive)).unwrap().len();
            let size = zipit_core::words::size(size);
            assert_eq!((code, &*err), (0, ""), "{args:?}");
            assert_eq!(out, format!("{said} {archive} is now {size}.\n"));
        };
        run(&["add", archive, "new.txt", r".\photos"], "Added 3 files.");
        assert_eq!(files(), "data/level.bin new.txt photos/1.jpg photos/2.jpg readme.txt");
        run(&["add", archive, "new.txt", "--to", r"data\deep\"], "Added 1 file.");
        run(&["add", archive, "new.txt", "--overwrite"], "Added 1 file.");
        run(&["delete", archive, r".\data\level.bin", "PHOTOS/"], "Deleted 3 files.");
        assert_eq!(files(), "data/deep/new.txt new.txt readme.txt");
        let said = "Renamed data/deep to more.";
        run(&["rename", archive, r"data\deep\", "more"], said);
        assert_eq!(files(), "more/new.txt new.txt readme.txt");
        run(&["delete", archive, "data"], "Deleted 1 item.");
    }
}

#[test]
fn a_change_that_is_not_possible_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    assert_eq!(zipit(dir.path(), &["pack", "MyGame", "-o", "a.zip"]).0, 0);
    fs::copy(sample("rar/rar.rar"), dir.path().join("a.rar")).unwrap();
    let before = ["a.zip", "a.rar"].map(|name| fs::read(dir.path().join(name)).unwrap());
    for (args, code, says) in [
        (&["delete", "a.zip", "readme.txt", "none.txt"][..], 1, "none.txt"),
        (&["rename", "a.zip", "none.txt", "b.txt"], 1, "none.txt"),
        (&["rename", "a.zip", "readme.txt", "a:b"], 1, "a:b"),
        (&["add", "a.zip", "not here"], 1, "not here"),
        (&["add", "a.zip", r"MyGame\readme.txt"], 1, "--overwrite"),
        (&["add", "a.zip"], 2, "PATHS"),
        (&["delete", "a.zip"], 2, "PATHS"),
        (&["delete", "none.zip", "a"], 1, "none.zip"),
        (
            &["delete", "a.rar", "x"],
            1,
            "zipit can't change .rar files, because only WinRAR may create them",
        ),
    ] {
        let (got, out, err) = zipit(dir.path(), args);
        assert_eq!((got, &*out), (code, ""), "{args:?}: {err}");
        assert!(err.contains(says), "{args:?}: {err}");
    }
    let after = ["a.zip", "a.rar"].map(|name| fs::read(dir.path().join(name)).unwrap());
    assert!(after == before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn changing_a_locked_archive_asks_for_the_password() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    for archive in ["a.zip", "a.7z", "a.zipit"] {
        let args = ["pack", "MyGame", "-o", archive, "--password"];
        assert_eq!(zipit_with(dir.path(), &args, "secret\nsecret\n").0, 0);
        let args = ["delete", archive, "readme.txt"];
        let (code, _, err) = zipit_with(dir.path(), &args, "wrong\n");
        assert_eq!(code, 1);
        assert!(err.contains("That password is wrong."), "{err}");
        let (code, _, err) = zipit_with(dir.path(), &args, "secret\n");
        assert_eq!(code, 0, "{err}");
        let (code, out, _) = zipit_with(dir.path(), &["test", archive], "secret\n");
        assert!(code == 0 && out.starts_with("OK: 1 file,"), "{out}");
    }
}

/// Of "abc".
const SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

#[test]
fn checksums_are_printed_like_sha256sum_does() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("a b.txt"), "abc").unwrap();
    fs::write(dir.path().join("sub/empty"), "").unwrap();
    let (code, out, err) = zipit(dir.path(), &["checksum", "a b.txt", r"sub\empty"]);
    assert_eq!((code, &*err), (0, ""));
    let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    // Programs from Linux only find files whose folders are written like this.
    assert_eq!(out, format!("{SHA256}  a b.txt\n{empty}  sub/empty\n"));
    let (code, out, _) = zipit(dir.path(), &["checksum", "--kind", "md5", "a b.txt"]);
    assert_eq!((code, &*out), (0, "900150983cd24fb0d6963f7d28e17f72  a b.txt\n"));

    // One that is missing doesn't stop the others.
    let (code, out, err) = zipit(dir.path(), &["checksum", "no", "a b.txt", "sub"]);
    assert_eq!((code, out), (3, format!("{SHA256}  a b.txt\n")));
    assert!(err.starts_with("2 items skipped or damaged:\n  no: "), "{err}");
    assert_eq!(zipit(dir.path(), &["checksum", "no"]).0, 1);
}

#[test]
fn a_file_is_compared_with_a_published_checksum() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a"), "abc").unwrap();
    let compare = |text: &str| zipit(dir.path(), &["checksum", "a", "--compare", text]);
    let (code, out, err) = compare(&format!("SHA256: {}", SHA256.to_uppercase()));
    assert_eq!((code, &*out, &*err), (0, "The same SHA-256.\n", ""));
    let (code, out, err) = compare("900150983cd24fb0d6963f7d28e17f73");
    let want = "Different: the MD5 of this file is 900150983cd24fb0d6963f7d28e17f72.\n";
    assert_eq!((code, &*out, &*err), (1, "", want));
    let (code, _, err) = compare("hello");
    assert_eq!((code, &*err), (2, "\"hello\" isn't a complete checksum\n"));
    fs::write(dir.path().join("b"), "abc").unwrap();
    assert_eq!(zipit(dir.path(), &["checksum", "a", "b", "--compare", SHA256]).0, 2);
}

/// With this much free space, as far as the program knows.
fn zipit_tight(cwd: &Path, args: &[&str], free: u64) -> (i32, String, String) {
    let mut command = Command::cargo_bin("zipit").unwrap();
    let command = command.current_dir(cwd).args(args).env("ZIPIT_TEST_FREE", free.to_string());
    let out = command.output().unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (out.status.code().unwrap(), text(out.stdout), text(out.stderr))
}

#[test]
fn extract_and_delete_on_the_way() {
    let dir = tempfile::tempdir().unwrap();
    let game = game(dir.path());
    zipit(dir.path(), &["pack", "MyGame"]);
    // The name is taken by the original.
    let args = ["extract", "MyGame.zipit", "--delete-as-it-goes"];
    let (code, out, err) = zipit(dir.path(), &args);
    assert_eq!(code, 0, "{err}");
    let mut lines = out.lines();
    let first = lines.next().unwrap();
    assert!(first.starts_with("Testing 2 files, 293.0 KB, then extracting to "), "{out}");
    assert!(first.ends_with(r"\MyGame (2)"), "{out}");
    let last = "Extracted 2 files, 293.0 KB, and deleted MyGame.zipit";
    assert_eq!(lines.collect::<Vec<_>>(), [last]);
    assert_eq!(compare_trees(&game, &dir.path().join("MyGame (2)")), Ok(()));
    assert!(!dir.path().join("MyGame.zipit").exists());

    zipit(dir.path(), &["pack", "MyGame"]);
    let (code, _, err) = zipit(dir.path(), &[&args[..], &["-o", "MyGame"]].concat());
    assert_eq!(code, 1);
    assert_eq!(err, "MyGame already exists. --delete-as-it-goes needs a new folder.\n");
    assert!(dir.path().join("MyGame.zipit").exists());
    for other in [&["--only", "readme.txt"][..], &["--overwrite"], &["--skip-existing"]] {
        assert_eq!(zipit(dir.path(), &[&args[..], other].concat()).0, 2, "{other:?}");
    }
}

#[test]
fn too_little_space_mentions_it() {
    let dir = tempfile::tempdir().unwrap();
    game(dir.path());
    let (few, enough) = (200_000, 400_000_000);
    fs::write(dir.path().join("MyGame/large.bin"), noise("x", 1_000_000)).unwrap();
    for name in ["a.zipit", "a.tar.gz"] {
        zipit(dir.path(), &["pack", "MyGame", "-o", name]);
    }
    let folder = std::path::absolute(dir.path()).unwrap();
    let listing = || fs::read_dir(&folder).unwrap().count();
    let before = listing();
    // The test makes the files look larger, because the reserve alone is 256 MB.
    let tight = |args: &[&str], free| {
        let mut command = Command::cargo_bin("zipit").unwrap();
        command.current_dir(dir.path()).args(args).env("ZIPIT_TEST_FREE", free);
        let out = command.env("ZIPIT_TEST_NEEDED", "9000000000").output().unwrap();
        (out.status.code().unwrap(), String::from_utf8(out.stderr).unwrap())
    };
    let (code, err) = tight(&["extract", "a.zipit"], enough.to_string());
    assert_eq!(code, 1);
    assert_eq!(
        err,
        "not enough free space: 8.4 GB needed, 381.5 MB available\n\
         --delete-as-it-goes needs only 257.3 MB. It deletes the archive while it extracts.\n"
    );
    let plain = |free: &str| format!("not enough free space: 8.4 GB needed, {free} available\n");
    let (_, err) = tight(&["extract", "a.zipit"], few.to_string());
    assert_eq!(err, plain("195.3 KB"));
    let (_, err) = tight(&["extract", "a.tar.gz"], enough.to_string());
    assert_eq!(err, plain("381.5 MB"));
    let (_, err) = tight(&["extract", "a.zipit", "--only", "MyGame"], enough.to_string());
    assert!(!err.contains("--delete"), "{err}");
    let (code, _, err) =
        zipit_tight(dir.path(), &["extract", "a.zipit", "--delete-as-it-goes"], few);
    assert_eq!(code, 1);
    assert_eq!(err, "not enough free space: 257.3 MB needed, 195.3 KB available\n");
    let (code, _, err) = zipit(dir.path(), &["extract", "a.tar.gz", "--delete-as-it-goes"]);
    assert_eq!(code, 1);
    assert!(err.starts_with("a.tar.gz can't be deleted on the way: this type is one"), "{err}");
    assert_eq!(listing(), before);
}

#[test]
fn a_partly_extracted_archive_explains_itself() {
    let dir = tempfile::tempdir().unwrap();
    let game = game(dir.path());
    fs::write(game.join("large.bin"), noise("large", 9_000_000)).unwrap();
    zipit(dir.path(), &["pack", "MyGame", "-o", "My Game.zipit", "-m", "fast"]);
    let stop = |args: &[&str]| {
        let mut command = Command::cargo_bin("zipit").unwrap();
        command.current_dir(dir.path()).args(args).env("ZIPIT_TEST_ROUND", "1");
        let out = command.env("ZIPIT_TEST_STOP", "1").output().unwrap();
        (out.status.code().unwrap(), String::from_utf8(out.stderr).unwrap())
    };
    let go_on = "Go on with: zipit extract \"My Game.zipit\" --delete-as-it-goes\n";
    let args = ["extract", "My Game.zipit", "--delete-as-it-goes"];
    let (code, err) = stop(&args);
    assert_eq!(code, 1);
    assert_eq!(err, format!("Cancelled. What is extracted is safe.\n{go_on}"));
    let partly = format!("My Game.zipit is partly extracted.\n{go_on}");
    for command in ["extract", "test"] {
        let (code, _, err) = zipit(dir.path(), &[command, "My Game.zipit"]);
        assert_eq!((code, &err), (1, &partly), "{command}");
    }
    let (code, _, err) = zipit(dir.path(), &["delete", "My Game.zipit", "readme.txt"]);
    assert_eq!((code, err), (1, partly));
    assert_eq!(zipit(dir.path(), &["list", "My Game.zipit"]).0, 0);
    // Without its files, nothing is safe.
    let part = dir.path().join("My Game.zipit-part");
    let away = dir.path().join("away");
    fs::rename(&part, &away).unwrap();
    let (code, _, err) = zipit(dir.path(), &args);
    assert_eq!(code, 1);
    let part = std::path::absolute(part).unwrap();
    let gone = "It holds what is extracted already. Once it is back, go on with:";
    let command = "zipit extract \"My Game.zipit\" --delete-as-it-goes";
    assert_eq!(err, format!("{} is no longer there. {gone} {command}\n", part.display()));
    fs::rename(&away, &part).unwrap();
    let file = fs::read_dir(&part).unwrap().map(|e| e.unwrap().path());
    let file = file.filter(|path| path.metadata().unwrap().len() > 0 && path.is_file()).next();
    let file = file.unwrap();
    fs::rename(&file, &away).unwrap();
    let (code, _, err) = zipit(dir.path(), &args);
    assert_eq!(code, 1);
    assert!(err.contains("was changed or deleted since it was extracted. Put it back, "), "{err}");
    assert!(!err.contains("safe"), "{err}");
    fs::rename(&away, &file).unwrap();
    let (code, out, err) = zipit(dir.path(), &args);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("Going on at "), "{out}");
    assert_eq!(compare_trees(&game, &dir.path().join("My Game")), Ok(()));
}
