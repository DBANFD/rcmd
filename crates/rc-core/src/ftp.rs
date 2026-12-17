//! FTP, with TLS (`ftps://`) or without (`ftp://`).
//!
//! `ftps://` asks the server to switch to TLS before the password is sent
//! (explicit FTPS, AUTH TLS) and checks the server's certificate against
//! the system's trusted roots, plus the file named in `RCMD_FTPS_CA_FILE`
//! if set. Plain `ftp://` encrypts nothing, so the caller has to confirm
//! that for every connection.

use std::io::{self, Read, Write};
use std::net::ToSocketAddrs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use suppaftp::list::File;
use suppaftp::types::FileType;
use suppaftp::{FtpError, NativeTlsConnector, NativeTlsFtpStream, TlsStream, TransferStream};

use crate::location::{RemoteKey, Scheme};
use crate::remote::{Answers, Outcome};
use crate::vfs::{Fs, Listed, Sink, Source};

const TIMEOUT: Duration = Duration::from_secs(15);

/// Connect and log in. On success the connection is kept by `remote`.
pub fn connect(key: &RemoteKey, answers: &Answers) -> Outcome {
    if key.scheme == Scheme::Ftp && !answers.accept_plain {
        return Outcome::PlainText;
    }
    let password = match (&answers.password, key.user.as_str()) {
        (Some(password), _) => password.clone(),
        // The usual way to say "no account".
        (None, "anonymous") => "anonymous@".to_string(),
        (None, _) => return Outcome::NeedPassword,
    };
    match try_connect(key, &password) {
        Ok(fs) => {
            crate::remote::keep(key, Arc::new(fs));
            Outcome::Connected
        }
        Err(err) => Outcome::Failed(err.to_string()),
    }
}

fn try_connect(key: &RemoteKey, password: &str) -> io::Result<FtpFs> {
    // A name can have several addresses; take the first that answers.
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the host name has no address");
    let mut stream = None;
    for address in (key.host.as_str(), key.port).to_socket_addrs()? {
        match NativeTlsFtpStream::connect_timeout(address, TIMEOUT) {
            Ok(open) => {
                stream = Some(open);
                break;
            }
            Err(err) => last = ftp_error(err),
        }
    }
    let mut stream = stream.ok_or(last)?;
    if key.scheme == Scheme::Ftps {
        let mut builder = native_tls::TlsConnector::builder();
        if let Some(file) = std::env::var_os("RCMD_FTPS_CA_FILE") {
            let pem = std::fs::read(file)?;
            builder.add_root_certificate(native_tls::Certificate::from_pem(&pem).map_err(io::Error::other)?);
        }
        let connector = builder.build().map_err(io::Error::other)?;
        // The password is only sent after this succeeded.
        stream = stream
            .into_secure(NativeTlsConnector::from(connector), &key.host)
            .map_err(|err| io::Error::other(format!("could not set up TLS: {}", ftp_error(err))))?;
    }
    stream
        .login(key.user.as_str(), password)
        .map_err(|err| io::Error::other(format!("the server refused the login: {}", ftp_error(err))))?;
    stream.transfer_type(FileType::Binary).map_err(ftp_error)?;
    Ok(FtpFs { key: key.clone(), stream: Mutex::new(stream), listing: Mutex::new(None) })
}

fn ftp_error(err: FtpError) -> io::Error {
    match err {
        FtpError::ConnectionError(io) => io,
        FtpError::DataConnectionAlreadyOpen => io::Error::new(
            io::ErrorKind::ResourceBusy,
            "the connection to the FTP server is busy with a transfer",
        ),
        other => io::Error::other(other.to_string()),
    }
}

/// One logged in FTP connection.
pub struct FtpFs {
    key: RemoteKey,
    stream: Mutex<NativeTlsFtpStream>,
    /// The last folder listed. FTP has no "does this exist" question, so
    /// `stat` lists the folder; this keeps a copy job from listing the
    /// same folder for every file. Dropped on every change.
    listing: Mutex<Option<(String, Vec<Listed>)>>,
}

impl FtpFs {
    fn with<T>(&self, work: impl FnOnce(&mut NativeTlsFtpStream) -> Result<T, FtpError>) -> io::Result<T> {
        let mut stream = self.stream.lock().map_err(|_| io::Error::other("the FTP connection is unusable"))?;
        work(&mut stream).map_err(ftp_error)
    }

    /// Run something that changes the server, and forget what was listed.
    fn change<T>(&self, work: impl FnOnce(&mut NativeTlsFtpStream) -> Result<T, FtpError>) -> io::Result<T> {
        self.forget();
        self.with(work)
    }

    fn forget(&self) {
        if let Ok(mut listing) = self.listing.lock() {
            *listing = None;
        }
    }
}

fn parent_and_name(path: &str) -> (&str, &str) {
    let path = path.trim_end_matches('/');
    match path.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some((parent, name)) => (parent, name),
        None => ("/", path),
    }
}

impl Fs for FtpFs {
    fn list(&self, dir: &str) -> io::Result<Vec<Listed>> {
        if let Ok(listing) = self.listing.lock() {
            if let Some((cached, items)) = listing.as_ref() {
                if cached == dir {
                    return Ok(items.clone());
                }
            }
        }
        // MLSD gives exact facts; older servers only know LIST.
        let lines = self.with(|ftp| ftp.mlsd(Some(dir)).or_else(|_| ftp.list(Some(dir))))?;
        let items: Vec<Listed> = lines
            .iter()
            .filter_map(|line| File::try_from(line.as_str()).ok())
            .filter(|file| file.name() != "." && file.name() != "..")
            .map(|file| Listed {
                name: file.name().to_string(),
                is_dir: file.is_directory(),
                is_link: file.is_symlink(),
                size: if file.is_directory() { 0 } else { file.size() as u64 },
                modified: Some(file.modified()),
            })
            .collect();
        if let Ok(mut listing) = self.listing.lock() {
            *listing = Some((dir.to_string(), items.clone()));
        }
        Ok(items)
    }

    fn stat(&self, path: &str) -> io::Result<Option<Listed>> {
        if path.trim_end_matches('/').is_empty() {
            return Ok(Some(Listed { name: String::new(), is_dir: true, is_link: false, size: 0, modified: None }));
        }
        let (parent, name) = parent_and_name(path);
        Ok(self.list(parent)?.into_iter().find(|item| item.name == name))
    }

    fn read(&self, path: &str) -> io::Result<Box<dyn Source>> {
        Ok(Box::new(Transfer(self.with(|ftp| ftp.retr_as_stream(path))?)))
    }

    fn write(&self, path: &str) -> io::Result<Box<dyn Sink>> {
        Ok(Box::new(Transfer(self.change(|ftp| ftp.put_with_stream(path))?)))
    }

    fn mkdir(&self, path: &str) -> io::Result<()> {
        self.change(|ftp| ftp.mkdir(path))
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        self.change(|ftp| ftp.rm(path))
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        self.change(|ftp| ftp.rmdir(path))
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.change(|ftp| ftp.rename(from, to))
    }

    fn home(&self) -> io::Result<String> {
        self.with(|ftp| ftp.pwd())
    }

    fn one_stream(&self) -> bool {
        true
    }

    fn same_place(&self, other: &dyn Fs) -> bool {
        other.identity() == self.identity()
    }

    fn identity(&self) -> String {
        self.key.url()
    }
}

/// A file on its way to or from the server.
struct Transfer<T: TlsStream>(TransferStream<T>);

impl<T: TlsStream> Read for Transfer<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

impl<T: TlsStream> Write for Transfer<T> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl<T: TlsStream + Send> Source for Transfer<T> {
    fn finish(self: Box<Self>) -> io::Result<()> {
        // The server's closing reply says whether everything was sent.
        self.0.finish().map_err(ftp_error)
    }
}

impl<T: TlsStream + Send> Sink for Transfer<T> {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.0.flush()?;
        self.0.finish().map_err(ftp_error)
    }
}

#[cfg(test)]
mod tests {
    use super::parent_and_name;

    #[test]
    fn paths_split_into_folder_and_name() {
        assert_eq!(parent_and_name("/a/b.txt"), ("/a", "b.txt"));
        assert_eq!(parent_and_name("/top"), ("/", "top"));
        assert_eq!(parent_and_name("/a/b/"), ("/a", "b"));
        assert_eq!(parent_and_name("name"), ("/", "name"));
    }
}
