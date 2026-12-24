use std::path::Path;
use std::process::Command as Process;

use assert_cmd::Command;
use zipit_testkit::{clear_readonly, sample_tree};

/// Builds the `zipit` that belongs to this test's profile, and returns its path.
fn zipit() -> std::path::PathBuf {
    let built = Process::new(env!("CARGO")).args(["build", "-q", "-p", "zipit-cli"]).status();
    assert!(built.unwrap().success());
    Path::new(env!("CARGO_BIN_EXE_zipit-bench")).with_file_name("zipit.exe")
}

fn bench(args: &[&str]) -> (bool, String, String) {
    let zipit = zipit();
    let mut command = Command::cargo_bin("zipit-bench").unwrap();
    let out = command.args(args).arg("--zipit").arg(zipit).output().unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (out.status.success(), text(out.stdout), text(out.stderr))
}

#[test]
fn measures_a_small_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (src, work) = (dir.path().join("sample"), dir.path().join("work"));
    sample_tree(&src);
    std::fs::create_dir(&work).unwrap();
    let (src, work_name) = (src.to_str().unwrap(), work.to_str().unwrap());
    let (ok, out, err) = bench(&[src, "--work", work_name, "--runs", "1"]);
    clear_readonly(Path::new(src));
    assert!(ok, "{err}");
    assert!(out.contains("### sample: 76.3 MB, 511 files"), "{out}");
    let tools =
        ["zipit fast", "zipit balanced", "zipit max", "NanaZip 1", "NanaZip 5", "NanaZip 9"];
    for tool in tools {
        let row = out.lines().find(|l| l.starts_with(&format!("| {tool} |"))).expect(tool);
        let cells: Vec<_> = row.split('|').map(str::trim).collect();
        // Name, size, share of the original, pack, extract, test.
        assert_eq!(cells.len(), 8, "{row}");
        for cell in &cells[2..7] {
            let number: f64 = cell.split([' ', '%']).next().unwrap().parse().unwrap();
            assert!(number > 0.0, "{row}");
        }
    }
    assert_eq!(std::fs::read_dir(work).unwrap().count(), 0, "work files were left behind");
}

#[test]
fn measures_opening_other_types() {
    let dir = tempfile::tempdir().unwrap();
    let (src, work) = (dir.path().join("sample"), dir.path().join("work"));
    for i in 0..30 {
        let file = src.join(format!("{}/{i}.txt", i % 4));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, format!("{i} ").repeat(40_000)).unwrap();
    }
    std::fs::create_dir(&work).unwrap();
    let types = ["zip", "7z", "tar.zst"];
    let (src, work_name) = (src.to_str().unwrap(), work.to_str().unwrap());
    let (ok, out, err) =
        bench(&[src, "--work", work_name, "--runs", "2", "--open", &types.join(",")]);
    assert!(ok, "{err}");
    for kind in types {
        let row = out.lines().find(|l| l.starts_with(&format!("| .{kind} |"))).expect(kind);
        // Type, size, and the times of both programs for extracting and testing.
        assert_eq!(row.split('|').count(), 8, "{row}");
    }
    assert_eq!(std::fs::read_dir(work).unwrap().count(), 0, "work files were left behind");
}

#[test]
fn measures_creating_other_types() {
    let dir = tempfile::tempdir().unwrap();
    let (src, work) = (dir.path().join("sample"), dir.path().join("work"));
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("a.txt"), "some text ".repeat(40_000)).unwrap();
    std::fs::create_dir(&work).unwrap();
    let (src, work_name) = (src.to_str().unwrap(), work.to_str().unwrap());
    let args = [src, "--work", work_name, "--runs", "1", "--create", "zip,tar.zst"];
    let (ok, out, err) =
        bench(&[&args[..], &["--only", "balanced", "--only", "NanaZip 5"]].concat());
    assert!(ok, "{err}");
    let rows: Vec<_> = out.lines().filter(|line| line.starts_with("| .")).collect();
    let starts = ["| .zip | zipit b", "| .zip | N", "| .tar.zst | zipit b", "| .tar.zst | N"];
    assert_eq!(rows.len(), 4, "{out}");
    assert!(rows.iter().zip(starts).all(|(row, start)| row.starts_with(start)), "{out}");
    assert_eq!(std::fs::read_dir(work).unwrap().count(), 0, "work files were left behind");
}

#[test]
fn a_missing_folder_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("nope");
    let work = dir.path().to_str().unwrap();
    let (ok, _, err) = bench(&[missing.to_str().unwrap(), "--work", work]);
    assert!(!ok && err.contains("nope"), "{err}");
}
