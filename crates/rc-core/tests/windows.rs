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

#[test]
fn mark_of_the_web_and_streams_are_read() {
    use rc_core::meta;

    let root = scratch("streams");
    let file = root.join("download.txt");
    fs::write(&file, b"content").unwrap();
    assert_eq!(meta::zone(&file), None);
    assert!(meta::streams(&file).is_empty());

    // Write the stream a browser would add, and one more of our own.
    let stream = |name: &str| {
        let mut path = file.clone().into_os_string();
        path.push(format!(":{name}"));
        PathBuf::from(path)
    };
    fs::write(
        stream("Zone.Identifier"),
        "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/download.txt\r\n",
    )
    .unwrap();
    fs::write(stream("hidden.note"), b"12345").unwrap();

    let zone = meta::zone(&file).expect("the zone stream was just written");
    assert_eq!(zone.id, 3);
    assert_eq!(zone.host.as_deref(), Some("https://example.com/download.txt"));
    assert_eq!(zone.referrer, None);

    let mut streams = meta::streams(&file);
    streams.sort_by(|a, b| a.name.cmp(&b.name));
    println!("streams: {streams:?}");
    let names: Vec<&str> = streams.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["Zone.Identifier", "hidden.note"]);
    assert_eq!(streams[1].size, 5);

    // The normal content and size are not affected by the streams.
    assert_eq!(fs::read(&file).unwrap(), b"content");
    let facts = meta::facts(&file).unwrap();
    assert_eq!(facts.size, 7);
    println!("attributes: {}", facts.attributes);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn owner_and_signature_come_back_from_windows() {
    use rc_core::meta;

    // A file we just made: it has an owner and no signature.
    let root = scratch("trust");
    let file = root.join("plain.txt");
    fs::write(&file, b"x").unwrap();
    let plain = meta::trust(&file).unwrap();
    println!("plain file: {plain:?}");
    assert!(!plain.owner.is_empty());
    // A text file cannot be signed at all, which Windows reports as
    // UnknownError; a script can be signed, and this one is not.
    assert_eq!(plain.signature, "UnknownError");
    assert!(plain.signer.is_empty());
    let script = root.join("unsigned.ps1");
    fs::write(&script, b"Write-Output 1\r\n").unwrap();
    let unsigned = meta::trust(&script).unwrap();
    println!("unsigned script: {unsigned:?}");
    assert_eq!(unsigned.signature, "NotSigned");
    assert_eq!(unsigned.signature_text(), "not signed");

    // A folder has an owner; the signature does not apply.
    let folder = meta::trust(&root).unwrap();
    println!("folder: {folder:?}");
    assert!(!folder.owner.is_empty());
    assert!(folder.signature.is_empty());

    // A Windows system program is signed by Microsoft.
    let system = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap();
    let signed = meta::trust(&system.join("System32").join("notepad.exe")).unwrap();
    println!("notepad.exe: {signed:?}");
    assert_eq!(signed.signature, "Valid");
    assert!(signed.signer.contains("Microsoft"), "{signed:?}");

    // A name with quotes and a dollar sign is data, not a command.
    let odd = root.join("it's $(Get-Date) `odd`.ps1");
    fs::write(&odd, b"Write-Output 1\r\n").unwrap();
    let tricky = meta::trust(&odd).unwrap();
    println!("odd name: {tricky:?}");
    assert!(!tricky.owner.is_empty());
    assert_eq!(tricky.signature, "NotSigned");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn clipboard_text_round_trips() {
    use rc_core::clipboard;

    let text = "C:\\Projects\\General\\Rust Command \u{e5}\u{e4}\u{f6}";
    match clipboard::set_text(text) {
        Ok(()) => assert_eq!(clipboard::get_text().unwrap(), text),
        // A machine without a desktop session may have no clipboard.
        Err(err) => println!("SKIPPED clipboard: {err}"),
    }
}

#[test]
fn a_server_lists_its_shares_and_up_from_a_share_goes_to_the_server() {
    use rc_core::{location, read_dir, Nav, Pane};

    // This machine as a server. Needs the Server service, which a test
    // machine may not run, so a refusal is reported and not a failure.
    let shares = match read_dir(Path::new("\\\\localhost"), true) {
        Ok(shares) => shares,
        Err(err) => {
            println!("SKIPPED shares on localhost: {err}");
            return;
        }
    };
    let names: Vec<&str> = shares.iter().map(|s| s.name.as_str()).collect();
    println!("shares on localhost: {names:?}");
    assert!(shares.iter().all(|s| s.is_dir));
    // Hidden shares end in a dollar sign and are left out unless asked for.
    let visible = read_dir(Path::new("\\\\localhost"), false).unwrap();
    assert!(visible.iter().all(|s| !s.name.ends_with('$')));
    assert!(visible.len() <= shares.len());

    let Some(share) = shares.iter().find(|s| s.name.eq_ignore_ascii_case("C$")) else {
        println!("SKIPPED walking a share: no C$ on this machine");
        return;
    };
    assert_eq!(location::unc_share_parent(&share.path.to_string_lossy()).unwrap().1, share.name);
    let mut pane = Pane::open(PathBuf::from("\\\\localhost"), Default::default(), true);
    pane.select_name(&share.name);
    if !pane.enter() {
        println!("SKIPPED walking a share: {:?}", pane.error);
        return;
    }
    assert_eq!(pane.cwd, share.path);
    assert!(!pane.entries.is_empty(), "C$ shows the content of the C drive");

    // Up from the top of the share lands on the server, cursor on the share.
    let request = pane.plan(Nav::Up).expect("a share has the server above it");
    assert_eq!(request.dir, PathBuf::from("\\\\localhost"));
    pane.go_up();
    assert_eq!(pane.cwd, PathBuf::from("\\\\localhost"));
    assert_eq!(pane.selected_entry().unwrap().name, share.name);
    assert!(pane.plan(Nav::Up).is_none(), "nothing above a server");
}
