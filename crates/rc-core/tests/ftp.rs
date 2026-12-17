//! FTP and FTPS against a real server. Runs when `RCMD_TEST_FTP_PORT` and
//! `RCMD_TEST_FTP_WORK` point at tests/support/ftp_server.py, and reports
//! a skip otherwise.

use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use rc_core::location::{RemoteKey, Scheme};
use rc_core::ops::{Control, OnExist};
use rc_core::remote::{self, Answers, Outcome};
use rc_core::vfs::{self, At, LocalFs};
use rc_core::{read_dir, Pane};

#[test]
fn plain_and_tls_sign_in_browse_and_transfer() {
    let (Ok(port), Ok(work)) = (std::env::var("RCMD_TEST_FTP_PORT"), std::env::var("RCMD_TEST_FTP_WORK")) else {
        println!("SKIPPED ftp: no test server configured");
        return;
    };
    let port: u16 = port.parse().unwrap();
    let work = PathBuf::from(work);
    let root = work.join("ftproot");
    let answers = |accept_plain: bool, password: Option<&str>| Answers {
        accept_plain,
        password: password.map(str::to_string),
        ..Answers::default()
    };
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    let control = Control::default();

    // Something to send.
    let local = work.join("local");
    let _ = fs::remove_dir_all(&local);
    fs::create_dir_all(local.join("up/sub dir")).unwrap();
    fs::write(local.join("up/a.txt"), b"alpha").unwrap();
    fs::write(local.join("up/sub dir/big.bin"), vec![9u8; 600_000]).unwrap();
    let sources = [text(local.join("up"))];

    // ---- Plain FTP: a warning first, every time. ----
    let plain = RemoteKey { scheme: Scheme::Ftp, user: "tester".into(), host: "127.0.0.1".into(), port };
    assert_eq!(remote::connect(&plain, &answers(false, Some("secret-pass"))), Outcome::PlainText);
    assert!(remote::connected(&plain).is_none());
    assert_eq!(remote::connect(&plain, &answers(true, None)), Outcome::NeedPassword);
    let wrong = remote::connect(&plain, &answers(true, Some("not-it")));
    println!("wrong password: {wrong:?}");
    assert!(matches!(wrong, Outcome::Failed(_)));
    assert_eq!(remote::connect(&plain, &answers(true, Some("secret-pass"))), Outcome::Connected);
    let ftp = remote::connected(&plain).expect("connected");
    println!("server start folder: {:?}", ftp.home());

    let _ = vfs::remove(At { fs: ftp.as_ref(), path: "/dest" }, &control);
    ftp.mkdir("/dest").unwrap();
    vfs::copy_into(&LocalFs, &sources, At { fs: ftp.as_ref(), path: "/dest" }, OnExist::Fail, &control).unwrap();
    assert_eq!(fs::read(root.join("dest/up/a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::metadata(root.join("dest/up/sub dir/big.bin")).unwrap().len(), 600_000);

    // In the way: nothing is written until a choice is made.
    let again = vfs::copy_into(&LocalFs, &sources, At { fs: ftp.as_ref(), path: "/dest" }, OnExist::Fail, &control);
    assert_eq!(again.unwrap_err().kind(), ErrorKind::AlreadyExists);
    vfs::copy_into(&LocalFs, &sources, At { fs: ftp.as_ref(), path: "/dest" }, OnExist::KeepBoth, &control).unwrap();
    assert!(root.join("dest/up (2)/a.txt").exists());

    // A pane on the server.
    let url = PathBuf::from(format!("{}/dest/up", plain.url()));
    let listed = read_dir(&url, true).unwrap();
    let names: Vec<&str> = listed.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["sub dir", "a.txt"]);
    assert_eq!(listed[1].size, 5);
    assert!(listed[0].is_dir && listed[1].modified.is_some());
    let mut pane = Pane::new(url.clone());
    assert!(pane.enter());
    assert_eq!(pane.cwd, PathBuf::from(format!("{}/dest/up/sub dir", plain.url())));
    assert_eq!(pane.entries[0].name, "big.bin");
    pane.go_up();
    assert_eq!(pane.selected_entry().unwrap().name, "sub dir");

    // Download and compare.
    let down = local.join("down");
    fs::create_dir_all(&down).unwrap();
    let down_text = text(down.clone());
    vfs::copy_into(ftp.as_ref(), &["/dest/up".to_string()], At { fs: &LocalFs, path: &down_text }, OnExist::Fail, &control).unwrap();
    assert_eq!(fs::read(down.join("up/sub dir/big.bin")).unwrap(), vec![9u8; 600_000]);
    assert_eq!(vfs::read_start(&PathBuf::from(format!("{}/dest/up/a.txt", plain.url())), 3).unwrap(), (b"alp".to_vec(), 5));

    // One connection moves one file at a time: no copy inside the server,
    // but a move is a rename and works.
    let inside = vfs::copy_into(ftp.as_ref(), &["/dest/up/a.txt".to_string()], At { fs: ftp.as_ref(), path: "/dest" }, OnExist::Fail, &control);
    assert_eq!(inside.unwrap_err().kind(), ErrorKind::Unsupported);
    ftp.mkdir("/moved").unwrap();
    vfs::move_into(ftp.as_ref(), &["/dest/up".to_string()], At { fs: ftp.as_ref(), path: "/moved" }, OnExist::Fail, &control).unwrap();
    assert!(root.join("moved/up/a.txt").exists() && !root.join("dest/up").exists());
    vfs::remove(At { fs: ftp.as_ref(), path: "/moved" }, &control).unwrap();
    vfs::remove(At { fs: ftp.as_ref(), path: "/dest" }, &control).unwrap();
    assert!(!root.join("moved").exists() && !root.join("dest").exists());
    drop(ftp);
    remote::disconnect(&plain);

    // ---- FTPS: the certificate has to check out before the password goes. ----
    let secure = RemoteKey { scheme: Scheme::Ftps, user: "tester".into(), host: "localhost".into(), port: port + 1 };
    std::env::remove_var("RCMD_FTPS_CA_FILE");
    let untrusted = remote::connect(&secure, &answers(false, Some("secret-pass")));
    println!("unknown certificate authority: {untrusted:?}");
    assert!(matches!(untrusted, Outcome::Failed(_)), "a certificate from an unknown authority must be refused");
    assert!(remote::connected(&secure).is_none());

    std::env::set_var("RCMD_FTPS_CA_FILE", work.join("ca.pem"));
    // The right authority, but the wrong name on the certificate.
    let wrong_name = RemoteKey { host: "127.0.0.1".into(), ..secure.clone() };
    let mismatch = remote::connect(&wrong_name, &answers(false, Some("secret-pass")));
    println!("certificate for another name: {mismatch:?}");
    assert!(matches!(mismatch, Outcome::Failed(_)));

    let trusted = remote::connect(&secure, &answers(false, Some("secret-pass")));
    println!("trusted certificate: {trusted:?}");
    assert_eq!(trusted, Outcome::Connected);
    let ftps = remote::connected(&secure).unwrap();
    ftps.mkdir("/tls").unwrap();
    vfs::copy_into(&LocalFs, &sources, At { fs: ftps.as_ref(), path: "/tls" }, OnExist::Fail, &control).unwrap();
    let back = local.join("back");
    fs::create_dir_all(&back).unwrap();
    let back_text = text(back.clone());
    vfs::copy_into(ftps.as_ref(), &["/tls/up".to_string()], At { fs: &LocalFs, path: &back_text }, OnExist::Fail, &control).unwrap();
    assert_eq!(fs::read(back.join("up/sub dir/big.bin")).unwrap(), vec![9u8; 600_000]);
    vfs::remove(At { fs: ftps.as_ref(), path: "/tls" }, &control).unwrap();
    drop(ftps);
    remote::disconnect(&secure);

    // The TLS port refuses a login that was not encrypted first.
    let downgraded = RemoteKey { scheme: Scheme::Ftp, host: "127.0.0.1".into(), ..secure };
    let refused = remote::connect(&downgraded, &answers(true, Some("secret-pass")));
    println!("plain login on the TLS port: {refused:?}");
    assert!(matches!(refused, Outcome::Failed(_)));
}
