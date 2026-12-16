//! Tests for the parts that only exist on Windows. They run for real on
//! the Windows machine in CI: files do go to the recycle bin.
#![cfg(windows)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use rc_core::ops::{self, Control, OnExist};
use rc_core::{drives, read_dir};

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("rcmd-win-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn drive_of(path: &Path) -> PathBuf {
    path.ancestors().last().unwrap().to_path_buf()
}

#[test]
fn drive_list_has_the_drive_we_are_on() {
    let all = drives();
    println!("drives: {all:?}");
    let ours = drive_of(&std::env::temp_dir());
    assert!(
        all.iter()
            .any(|d| d.to_string_lossy().eq_ignore_ascii_case(&ours.to_string_lossy())),
        "{ours:?} not in {all:?}"
    );
}

#[test]
fn delete_sends_one_file_to_the_recycle_bin() {
    let root = scratch("delete-one");
    let file = root.join("gone.txt");
    fs::write(&file, b"bye").unwrap();

    ops::delete_to_trash(std::slice::from_ref(&file)).unwrap();
    assert!(!file.exists());
    assert!(root.exists(), "only the file should go");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn delete_takes_several_items_in_one_call() {
    let root = scratch("delete-many");
    let file = root.join("a file with spaces.txt");
    let folder = root.join("folder");
    let keep = root.join("keep.txt");
    fs::write(&file, b"1").unwrap();
    fs::create_dir_all(folder.join("deep")).unwrap();
    fs::write(folder.join("deep/inner.txt"), b"2").unwrap();
    fs::write(&keep, b"3").unwrap();

    ops::delete_to_trash(&[file.clone(), folder.clone()]).unwrap();
    assert!(!file.exists());
    assert!(!folder.exists());
    assert!(keep.exists(), "an item that was not listed must stay");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn delete_refuses_a_relative_path_and_reports_a_missing_one() {
    let relative = ops::delete_to_trash(&[PathBuf::from("not-a-full-path.txt")]).unwrap_err();
    assert_eq!(relative.kind(), io::ErrorKind::InvalidInput);

    let root = scratch("delete-missing");
    let missing = ops::delete_to_trash(&[root.join("never-existed.txt")]);
    println!("delete of a missing file: {missing:?}");
    assert!(missing.is_err());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn open_reports_an_error_for_a_missing_file() {
    // Opening a real file would start a program on the test machine, so
    // only the failure path is checked here.
    let root = scratch("open");
    let result = ops::open_default(&root.join("nothing-here.txt"));
    println!("open of a missing file: {result:?}");
    assert!(result.is_err());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn hidden_attribute_hides_a_file_until_asked() {
    let root = scratch("hidden");
    fs::write(root.join("seen.txt"), b"1").unwrap();
    fs::write(root.join("secret.txt"), b"2").unwrap();
    let status = Command::new("attrib")
        .arg("+h")
        .arg(root.join("secret.txt"))
        .status()
        .unwrap();
    assert!(status.success());

    let names = |show: bool| -> Vec<String> {
        read_dir(&root, show).unwrap().into_iter().map(|e| e.name).collect()
    };
    assert_eq!(names(false), ["seen.txt"]);
    assert_eq!(names(true), ["secret.txt", "seen.txt"]);
    assert!(read_dir(&root, true).unwrap()[0].hidden);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn copy_skips_a_junction_and_does_not_loop() {
    let root = scratch("junction");
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("real.txt"), b"1").unwrap();
    // A junction inside the folder that points back at the folder itself.
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(src.join("loop"))
        .arg(&src)
        .status()
        .unwrap();
    assert!(status.success());

    let control = Control::default();
    ops::copy_to(&src, &root.join("copy"), OnExist::Fail, &control).unwrap();
    assert!(root.join("copy/real.txt").exists());
    assert!(!root.join("copy/loop").exists());
    assert_eq!(control.files_done(), 1);
    assert_eq!(control.skipped(), 1);

    // Remove the junction itself first, so the clean up cannot follow it.
    fs::remove_dir(src.join("loop")).unwrap();
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn move_between_two_drives_copies_then_removes_the_source() {
    let here = drive_of(&std::env::temp_dir());
    // Any other drive we can create a folder on will do.
    let other = drives().into_iter().find_map(|drive| {
        if drive.to_string_lossy().eq_ignore_ascii_case(&here.to_string_lossy()) {
            return None;
        }
        let dir = drive.join(format!("rcmd-win-move-{}", std::process::id()));
        fs::create_dir_all(&dir).ok().map(|_| dir)
    });
    let Some(dest) = other else {
        println!("SKIPPED move between drives: no second writable drive on this machine");
        return;
    };
    println!("move between drives: {} to {}", here.display(), dest.display());

    let root = scratch("move");
    let src = root.join("tree");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("a.txt"), b"a").unwrap();
    fs::write(src.join("sub/b.txt"), b"bb").unwrap();

    let control = Control::default();
    ops::move_to(&src, &dest.join("tree"), OnExist::Fail, &control).unwrap();
    assert!(!src.exists(), "the source goes after a full copy");
    assert_eq!(fs::read(dest.join("tree/sub/b.txt")).unwrap(), b"bb");
    assert_eq!(control.files_done(), 2);

    // A single file takes the same path.
    let file = root.join("single.txt");
    fs::write(&file, b"s").unwrap();
    ops::move_to(&file, &dest.join("single.txt"), OnExist::Fail, &control).unwrap();
    assert!(!file.exists());
    assert_eq!(fs::read(dest.join("single.txt")).unwrap(), b"s");

    fs::remove_dir_all(&dest).unwrap();
    fs::remove_dir_all(&root).unwrap();
}
