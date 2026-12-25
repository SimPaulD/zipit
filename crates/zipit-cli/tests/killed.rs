//! The program is killed again and again while it extracts and deletes an archive.

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use zipit_testkit::{clear_readonly, compare_trees, hex_noise, noise, write_small_tree};

fn zipit(dir: &Path) -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin("zipit"));
    command.current_dir(dir).env("ZIPIT_TEST_ROUND", "4000000");
    command.stdout(Stdio::null()).stderr(Stdio::piped());
    command
}

#[test]
fn killed_again_and_again() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let tree = dir.join("tree");
    write_small_tree(&tree);
    fs::write(tree.join("large.bin"), noise("large", 40_000_000)).unwrap();
    fs::write(tree.join("large.txt"), hex_noise("text", 20_000_000)).unwrap();
    fs::create_dir(tree.join("many")).unwrap();
    for n in 0..300 {
        let data = noise(&format!("{n}"), 100 + 60 * n);
        fs::write(tree.join(format!("many/{n}")), data).unwrap();
    }
    for name in ["a.zipit", "a.zip"] {
        let packed = zipit(dir).args(["pack", "tree", "-m", "fast", "-o", name]).status().unwrap();
        assert!(packed.success());
    }
    let seed = RandomState::new().build_hasher().finish();
    println!("seed {seed}");
    let mut random = seed | 1;
    let mut kills = 0;
    for name in ["a.zipit", "a.zip", "a.zipit", "a.zipit", "a.zip", "a.zipit", "a.zipit"] {
        let here = dir.join("here");
        fs::create_dir(&here).unwrap();
        fs::copy(dir.join(name), here.join(name)).unwrap();
        for run in 0.. {
            assert!(run < 200, "{name} never finishes");
            let args = ["extract", name, "-o", "new", "--delete-as-it-goes"];
            let mut child = zipit(&here).args(args).spawn().unwrap();
            // xorshift
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            // Longer and longer, because a round needs a while if the drive is busy.
            sleep(Duration::from_millis(20 + random % (380 + 40 * run)));
            if child.try_wait().unwrap().is_none() {
                child.kill().unwrap();
                child.wait().unwrap();
                kills += 1;
                if here.join(name).exists() {
                    continue;
                }
                // Everything was done, only the program hadn't ended yet.
                break;
            }
            let output = child.wait_with_output().unwrap();
            let text = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{name}, run {run}: {text}");
            break;
        }
        assert!(!here.join(name).exists());
        assert_eq!(compare_trees(&tree, &here.join("new")), Ok(()), "{name}");
        clear_readonly(&here);
        fs::remove_dir_all(&here).unwrap();
    }
    println!("killed {kills} times");

    // Killed as soon as the archive is gone, which has to be the last thing that happens.
    for name in ["a.zipit", "a.zip"] {
        let here = dir.join("here");
        fs::create_dir(&here).unwrap();
        fs::copy(dir.join(name), here.join(name)).unwrap();
        let args = ["extract", name, "-o", "new", "--delete-as-it-goes"];
        let mut child = zipit(&here).args(args).spawn().unwrap();
        let start = Instant::now();
        while here.join(name).exists() {
            assert!(start.elapsed() < Duration::from_secs(100), "{name} never finishes");
        }
        println!("{name} was killed before it ended: {}", child.try_wait().unwrap().is_none());
        _ = child.kill();
        child.wait().unwrap();
        assert_eq!(compare_trees(&tree, &here.join("new")), Ok(()), "{name}");
        let again = zipit(&here).args(args).output().unwrap();
        let text = String::from_utf8_lossy(&again.stderr);
        assert_eq!(
            text,
            format!("{name}: The system cannot find the file specified. (os error 2)\n")
        );
        clear_readonly(&here);
        fs::remove_dir_all(&here).unwrap();
    }
    assert!(kills > 10, "{kills}");
}
