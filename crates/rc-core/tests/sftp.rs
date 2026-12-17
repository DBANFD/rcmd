//! SFTP against a real server. Runs when `RCMD_TEST_SFTP_PORT` and
//! `RCMD_TEST_SFTP_WORK` point at tests/support/sftp_server.py, and
//! reports a skip otherwise.

use std::fs;
use std::path::{Path, PathBuf};

use rc_core::location::{Location, RemoteKey, Scheme};
use rc_core::ops::{Control, OnExist};
use rc_core::sftp::{self, Answers, Outcome};
use rc_core::vfs::{self, At, LocalFs};
use rc_core::{read_dir, Nav, Pane};

#[test]
fn sign_in_browse_and_transfer() {
    let (Ok(port), Ok(work)) = (std::env::var("RCMD_TEST_SFTP_PORT"), std::env::var("RCMD_TEST_SFTP_WORK")) else {
        println!("SKIPPED sftp: no test server configured");
        return;
    };
    let work = PathBuf::from(work);
    let key = RemoteKey { scheme: Scheme::Sftp, user: "tester".into(), host: "127.0.0.1".into(), port: port.parse().unwrap() };

    // Our own empty key folder, so the real ~/.ssh is never touched.
    let ssh_dir = work.join("ssh");
    let _ = fs::remove_dir_all(&ssh_dir);
    fs::create_dir_all(&ssh_dir).unwrap();
    std::env::set_var("RCMD_SSH_DIR", &ssh_dir);
    let password = |text: &str| Answers { password: Some(text.into()), ..Answers::default() };

    // First contact: the server is not known, and nothing is written.
    let first = sftp::connect(&key, &Answers::default());
    println!("first contact: {first:?}");
    let Outcome::UnknownHost { fingerprint } = first else { panic!("expected an unknown host") };
    assert!(fingerprint.starts_with("SHA256:") && fingerprint.len() > 40);
    assert!(!ssh_dir.join("known_hosts").exists());
    assert!(sftp::connected(&key).is_none());

    // After a yes the key is remembered. No client key yet, so a password.
    let trusted = sftp::connect(&key, &Answers { trust_host: true, ..Answers::default() });
    assert_eq!(trusted, Outcome::NeedPassword);
    let known = fs::read_to_string(ssh_dir.join("known_hosts")).unwrap();
    println!("known_hosts: {}", known.trim().chars().take(60).collect::<String>());
    assert!(known.contains(&format!("[127.0.0.1]:{port}")));

    let wrong = sftp::connect(&key, &password("not-it"));
    assert!(matches!(wrong, Outcome::Failed(_)), "{wrong:?}");
    assert!(sftp::connected(&key).is_none());
    assert_eq!(sftp::connect(&key, &password("secret-pass")), Outcome::Connected);
    let remote = sftp::connected(&key).expect("connected");
    println!("server home: {:?}", remote.home());

    // Upload a tree.
    let local = work.join("local");
    let _ = fs::remove_dir_all(&local);
    fs::create_dir_all(local.join("up/sub")).unwrap();
    fs::write(local.join("up/a.txt"), b"alpha").unwrap();
    fs::write(local.join("up/sub/big.bin"), vec![7u8; 700_000]).unwrap();
    fs::write(local.join("up/.hidden"), b"h").unwrap();
    let control = Control::default();
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    let _ = vfs::remove(At { fs: remote.as_ref(), path: "/dest" }, &control);
    remote.mkdir("/dest").unwrap();
    let sources = [text(local.join("up"))];
    vfs::copy_into(&LocalFs, &sources, At { fs: remote.as_ref(), path: "/dest" }, OnExist::Fail, &control).unwrap();
    assert_eq!(control.files_done(), 3);
    // The server stores under its root folder, so look there directly.
    let stored = work.join("root/dest/up");
    assert_eq!(fs::read(stored.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::metadata(stored.join("sub/big.bin")).unwrap().len(), 700_000);

    // Again: it exists, so nothing happens until a choice is made.
    let again = vfs::copy_into(&LocalFs, &sources, At { fs: remote.as_ref(), path: "/dest" }, OnExist::Fail, &control);
    assert_eq!(again.unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    vfs::copy_into(&LocalFs, &sources, At { fs: remote.as_ref(), path: "/dest" }, OnExist::KeepBoth, &control).unwrap();
    assert!(work.join("root/dest/up (2)/sub/big.bin").exists());

    // A pane on the server: hidden files, entering, going up.
    let url = PathBuf::from(format!("{}/dest/up", key.url()));
    let names = |show: bool| -> Vec<String> {
        read_dir(&url, show).unwrap().into_iter().map(|e| e.name).collect()
    };
    assert_eq!(names(false), ["sub", "a.txt"]);
    assert_eq!(names(true), ["sub", ".hidden", "a.txt"]);
    let mut pane = Pane::new(url.clone());
    assert_eq!(pane.entries[1].size, 5);
    assert!(pane.entries[1].modified.is_some());
    assert!(pane.enter());
    assert_eq!(pane.cwd, PathBuf::from(format!("{}/dest/up/sub", key.url())));
    assert_eq!(pane.entries[0].name, "big.bin");
    pane.go_up();
    assert_eq!(pane.cwd, url);
    assert_eq!(pane.selected_entry().unwrap().name, "sub");
    pane.go_up();
    pane.go_up();
    assert_eq!(pane.cwd, PathBuf::from(format!("{}/", key.url())));
    assert!(pane.plan(Nav::Up).is_none(), "nothing above the top of a server");
    assert!(matches!(Location::parse(&pane.cwd, "x"), Some(Location::Remote { .. })));

    // Download, and compare with what went up.
    let down = local.join("down");
    fs::create_dir_all(&down).unwrap();
    let down_text = text(down.clone());
    vfs::copy_into(remote.as_ref(), &["/dest/up".to_string()], At { fs: &LocalFs, path: &down_text }, OnExist::Fail, &control).unwrap();
    assert_eq!(fs::read(down.join("up/sub/big.bin")).unwrap(), vec![7u8; 700_000]);
    assert_eq!(fs::read(down.join("up/.hidden")).unwrap(), b"h");

    // The same through pane paths, as the front end calls it.
    let top = PathBuf::from(format!("{}/", key.url()));
    vfs::make_dir(&top, "made").unwrap();
    assert!(vfs::make_dir(&top, "a/b").is_err());
    let made = PathBuf::from(format!("{}/made", key.url()));
    vfs::transfer(&[local.join("up/a.txt")], &made, false, OnExist::Fail, &control).unwrap();
    let uploaded = PathBuf::from(format!("{}/made/a.txt", key.url()));
    assert_eq!(vfs::read_start(&uploaded, 3).unwrap(), (b"alp".to_vec(), 5));
    vfs::rename_in_place(&uploaded, "renamed.txt").unwrap();
    assert!(work.join("root/made/renamed.txt").exists());
    vfs::transfer(std::slice::from_ref(&made), &local, true, OnExist::Fail, &control).unwrap();
    assert_eq!(fs::read(local.join("made/renamed.txt")).unwrap(), b"alpha");
    assert!(!work.join("root/made").exists(), "a move takes it off the server");
    vfs::remove_paths(&[local.join("made")], &control).unwrap();

    // Move on the server is a rename; then delete for good.
    remote.mkdir("/moved").unwrap();
    vfs::move_into(remote.as_ref(), &["/dest/up".to_string()], At { fs: remote.as_ref(), path: "/moved" }, OnExist::Fail, &control).unwrap();
    assert!(!stored.exists());
    assert!(work.join("root/moved/up/a.txt").exists());
    vfs::remove(At { fs: remote.as_ref(), path: "/moved" }, &control).unwrap();
    vfs::remove(At { fs: remote.as_ref(), path: "/dest" }, &control).unwrap();
    assert!(!work.join("root/moved").exists() && !work.join("root/dest").exists());
    assert!(remote.stat("/moved").unwrap().is_none());

    // Sign in with a key file: no password asked.
    drop(remote);
    sftp::disconnect(&key);
    assert!(read_dir(&url, false).is_err(), "not connected any more");
    fs::copy(work.join("client/id_rsa"), ssh_dir.join("id_rsa")).unwrap();
    let with_key = sftp::connect(&key, &Answers::default());
    println!("key file sign in, OpenSSH format: {with_key:?}");
    if with_key != Outcome::Connected {
        // Some SSH back ends only read the older PEM form of a key file.
        println!("NOTE: a key file in OpenSSH format was not accepted on this system");
        fs::copy(work.join("client/id_rsa_pem"), ssh_dir.join("id_rsa")).unwrap();
        let with_pem = sftp::connect(&key, &Answers::default());
        println!("key file sign in, PEM format: {with_pem:?}");
        assert_eq!(with_pem, Outcome::Connected);
    }
    sftp::disconnect(&key);

    // A different key on record for this server: refuse, whatever is
    // answered, and keep the record as it is.
    let other = fs::read_to_string(work.join("other_host_key.pub")).unwrap();
    let forged = format!("[127.0.0.1]:{port} {}\n", other.trim());
    fs::write(ssh_dir.join("known_hosts"), &forged).unwrap();
    let changed = sftp::connect(&key, &Answers { trust_host: true, password: Some("secret-pass".into()), ..Answers::default() });
    println!("changed key: {changed:?}");
    assert!(matches!(changed, Outcome::HostChanged { .. }), "{changed:?}");
    assert!(sftp::connected(&key).is_none());
    assert_eq!(fs::read_to_string(ssh_dir.join("known_hosts")).unwrap(), forged);
    let _ = Path::new("");
}
