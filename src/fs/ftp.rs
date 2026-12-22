//! Files on an FTP server.
//!
//! FTP answers one command at a time, so a backend holds one connection and its calls
//! take turns. A server hangs up on a connection that is quiet for some minutes: before
//! a call the backend asks whether the server is still there, and logs in again when it
//! is not.
//!
//! The connection is encrypted (explicit TLS, checked against the certificate authorities
//! of the system) unless [`Security::Plain`] is asked for, which the app does only after
//! the user said so.

#[cfg(test)]
pub mod fake;

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use suppaftp::list::ListParser;
use suppaftp::rustls::{ClientConfig, RootCertStore};
use suppaftp::types::{FileType, Response};
use suppaftp::{FtpError, Mode, RustlsConnector, RustlsFtpStream};

use super::{Backend, Entry, Progress, pump};

pub const DEFAULT_PORT: u16 = 21;
pub const ANONYMOUS: &str = "anonymous";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the server may say nothing, on either connection.
const SILENCE_TIMEOUT: Duration = Duration::from_secs(60);
/// A connection used within this time is taken to be alive.
const IDLE: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(10)
};
/// How many links of a directory are asked about, one question each, to tell the ones
/// that point to a folder. The rest are listed as files.
const LINK_PROBES: usize = 32;

#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
}

impl fmt::Debug for Account {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}@{}:{}", self.user, self.host, self.port)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Tls,
    /// The password and the files go over the network as they are.
    Plain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The server is there and the connection could not be encrypted; why.
    Unsecured(String),
    Other(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsecured(why) => write!(out, "The connection could not be encrypted: {why}"),
            Self::Other(why) => out.write_str(why),
        }
    }
}

pub struct Ftp {
    account: Account,
    /// None for a connection that is not encrypted.
    tls: Option<Arc<ClientConfig>>,
    session: Mutex<Option<Session>>,
}

struct Session {
    stream: RustlsFtpStream,
    used: Instant,
    /// The server lists directories in the format made for programs.
    mlsd: bool,
}

impl fmt::Debug for Ftp {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Ftp({:?})", self.account)
    }
}

impl Ftp {
    /// Logs in, which blocks. With the backend comes the directory the server put the
    /// login in.
    pub fn connect(account: Account, security: Security) -> Result<(Self, PathBuf), Failure> {
        // A line break would end the command the name is sent in and start another.
        let sent = [&account.user, &account.password];
        if sent.iter().any(|text| text.contains(['\r', '\n'])) {
            let why = "The user and the password cannot hold a line break";
            return Err(Failure::Other(why.to_owned()));
        }
        let tls = match security {
            Security::Tls => Some(tls_config().map_err(Failure::Unsecured)?),
            Security::Plain => None,
        };
        let mut session = open(&account, tls.as_ref())?;
        let start = session
            .stream
            .pwd()
            .ok()
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| PathBuf::from("/"));
        let ftp = Self {
            account,
            tls,
            session: Mutex::new(Some(session)),
        };
        Ok((ftp, start))
    }

    /// Runs `work` on the connection, which is opened again first when it is gone.
    fn with<T>(&self, work: impl FnOnce(&mut Session) -> Result<T, Fault>) -> io::Result<T> {
        let mut held = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(session) = held.as_mut()
            && session.used.elapsed() >= IDLE
            && session.stream.noop().is_err()
        {
            *held = None;
        }
        let session = match &mut *held {
            Some(session) => session,
            gone => {
                let session = open(&self.account, self.tls.as_ref())
                    .map_err(|failure| io::Error::other(failure.to_string()))?;
                gone.insert(session)
            }
        };
        let done = work(session);
        session.used = Instant::now();
        done.map_err(|fault| {
            if fault.breaks_the_connection() {
                *held = None;
            }
            fault.into()
        })
    }
}

/// What stops a call: the server, or this side of a transfer.
enum Fault {
    Server(FtpError),
    Local(io::Error),
}

impl Fault {
    /// A server that says no has answered, and is ready for the next command. After
    /// anything else it is not known what the connection is in the middle of.
    fn breaks_the_connection(&self) -> bool {
        !matches!(self, Self::Server(FtpError::UnexpectedResponse(_)))
    }
}

impl From<FtpError> for Fault {
    fn from(err: FtpError) -> Self {
        Self::Server(err)
    }
}

impl From<Fault> for io::Error {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Local(err) => err,
            Fault::Server(err) => said(err),
        }
    }
}

fn said(err: FtpError) -> io::Error {
    match err {
        FtpError::ConnectionError(err)
            if matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            io::Error::new(io::ErrorKind::TimedOut, "The server did not answer in time")
        }
        FtpError::ConnectionError(err) => err,
        FtpError::UnexpectedResponse(response) => io::Error::other(reply(&response)),
        other => io::Error::other(other.to_string()),
    }
}

/// The last line of what the server said, as `550 Permission denied`.
fn reply(response: &Response) -> String {
    let text = String::from_utf8_lossy(&response.body);
    text.lines().last().unwrap_or_default().trim().to_owned()
}

fn other(err: FtpError) -> Failure {
    Failure::Other(said(err).to_string())
}

fn tls_config() -> Result<Arc<ClientConfig>, String> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return Err("no certificate authorities were found on this system".to_owned());
    }
    let provider = Arc::new(suppaftp::rustls::crypto::aws_lc_rs::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| err.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn open(account: &Account, tls: Option<&Arc<ClientConfig>>) -> Result<Session, Failure> {
    let socket = reach(&account.host, account.port)
        .map_err(|err| Failure::Other(format!("{} cannot be reached: {err}", account.host)))?;
    let over_ipv6 = socket.peer_addr().is_ok_and(|address| address.is_ipv6());
    let mut stream = RustlsFtpStream::connect_with_stream(socket)
        .map_err(other)?
        .passive_stream_builder(data_socket);
    if let Some(config) = tls {
        // Before the login, so that the password is not sent in the clear.
        stream = stream
            .into_secure(RustlsConnector::from(Arc::clone(config)), &account.host)
            .map_err(|err| Failure::Unsecured(why_unsecured(err)))?;
    }
    stream
        .login(account.user.as_str(), account.password.as_str())
        .map_err(other)?;
    // A server behind a router gives its inner address for the data connection.
    stream.set_passive_nat_workaround(true);
    if over_ipv6 {
        stream.set_mode(Mode::ExtendedPassive);
    }
    stream.transfer_type(FileType::Binary).map_err(other)?;
    let features = match stream.feat() {
        Ok(features) => features,
        Err(FtpError::UnexpectedResponse(_)) => Default::default(),
        Err(err) => return Err(other(err)),
    };
    let has = |wanted: &str| {
        features
            .keys()
            .any(|name| name.eq_ignore_ascii_case(wanted))
    };
    if has("UTF8") {
        match stream.opts("UTF8", Some("ON")) {
            Ok(()) | Err(FtpError::UnexpectedResponse(_)) => {}
            Err(err) => return Err(other(err)),
        }
    }
    Ok(Session {
        mlsd: has("MLSD") || has("MLST"),
        stream,
        used: Instant::now(),
    })
}

fn why_unsecured(err: FtpError) -> String {
    match err {
        FtpError::UnexpectedResponse(response) => {
            format!("the server refused ({})", reply(&response))
        }
        other => said(other).to_string(),
    }
}

/// The first address of the host that takes the connection.
fn reach(host: &str, port: u16) -> io::Result<TcpStream> {
    let mut failure = io::Error::new(io::ErrorKind::NotFound, "the name has no address");
    for address in (host, port).to_socket_addrs()? {
        match connect(address) {
            Ok(socket) => return Ok(socket),
            Err(err) => failure = err,
        }
    }
    Err(failure)
}

fn connect(address: SocketAddr) -> io::Result<TcpStream> {
    let socket = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)?;
    socket.set_read_timeout(Some(SILENCE_TIMEOUT))?;
    socket.set_write_timeout(Some(SILENCE_TIMEOUT))?;
    Ok(socket)
}

fn data_socket(address: SocketAddr) -> Result<TcpStream, FtpError> {
    connect(address).map_err(FtpError::ConnectionError)
}

/// A path as it is sent to the server. A line break in it would end the command and
/// start one of the name's own making.
fn remote(path: &Path) -> io::Result<&str> {
    let invalid = |why| io::Error::new(io::ErrorKind::InvalidInput, why);
    let text = path
        .to_str()
        .ok_or_else(|| invalid("A name that is not UTF-8 cannot be sent to an FTP server"))?;
    if text.contains(['\r', '\n', '\0']) {
        return Err(invalid(
            "A name with a line break cannot be sent to an FTP server",
        ));
    }
    Ok(text)
}

/// None for a line that is no entry of the directory, as the `total` line of `LIST`.
fn entry(line: &str, mlsd: bool) -> Option<Entry> {
    let file = if mlsd {
        ListParser::parse_mlsd(line).or_else(|_| ListParser::parse_mlsd(&unix_link(line)))
    } else {
        ListParser::parse_posix(line).or_else(|_| ListParser::parse_dos(line))
    }
    .ok()?;
    let name = file.name();
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return None;
    }
    Some(Entry {
        name: name.into(),
        is_dir: file.is_directory(),
        is_link: file.is_symlink(),
        size: file.size() as u64,
        // What the parser gives for a line without a time.
        modified: Some(file.modified()).filter(|at| *at != SystemTime::UNIX_EPOCH),
    })
}

/// Some servers write a link as `type=OS.unix=symlink` or `type=OS.unix=slink:/target`,
/// which the parser does not know: here it becomes the `type=link` it does.
fn unix_link(line: &str) -> String {
    let Some((facts, name)) = line.split_once("; ") else {
        return line.to_owned();
    };
    let facts: Vec<&str> = facts
        .split(';')
        .map(|fact| {
            if fact.to_ascii_lowercase().starts_with("type=os.unix=s") {
                "type=link"
            } else {
                fact
            }
        })
        .collect();
    format!("{}; {name}", facts.join(";"))
}

impl Backend for Ftp {
    fn label(&self) -> String {
        let Account {
            host, port, user, ..
        } = &self.account;
        let mut label = String::from("ftp://");
        if user != ANONYMOUS {
            label.push_str(user);
            label.push('@');
        }
        label.push_str(host);
        if *port != DEFAULT_PORT {
            label.push_str(&format!(":{port}"));
        }
        label
    }

    fn caution(&self) -> Option<&'static str> {
        self.tls.is_none().then_some("not encrypted")
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        let dir = remote(dir)?;
        self.with(|session| {
            // Going there first tells a folder that is not there from an empty one, and
            // keeps a name that starts with a dash from being read as an option.
            session.stream.cwd(dir)?;
            let lines = if session.mlsd {
                match session.stream.mlsd(None) {
                    Err(FtpError::UnexpectedResponse(_)) => {
                        session.mlsd = false;
                        session.stream.list(None)?
                    }
                    lines => lines?,
                }
            } else {
                session.stream.list(None)?
            };
            let mut entries: Vec<Entry> = lines
                .iter()
                .filter_map(|line| entry(line, session.mlsd))
                .collect();
            let links = entries.iter_mut().filter(|entry| entry.is_link);
            for link in links.take(LINK_PROBES) {
                let Some(name) = link.name.to_str() else {
                    continue;
                };
                match session
                    .stream
                    .cwd(format!("{}/{name}", dir.trim_end_matches('/')))
                {
                    Ok(()) => link.is_dir = true,
                    Err(FtpError::UnexpectedResponse(_)) => {}
                    Err(err) => return Err(err.into()),
                }
            }
            Ok(entries)
        })
    }

    fn local_path(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    fn read(&self, path: &Path, sink: &mut dyn Write, progress: Progress) -> io::Result<()> {
        let path = remote(path)?;
        self.with(|session| {
            let mut download = session.stream.retr_as_stream(path)?;
            pump(&mut download, sink, progress).map_err(Fault::Local)?;
            Ok(download.finish()?)
        })
    }

    fn write(&self, path: &Path, source: &mut dyn Read, progress: Progress) -> io::Result<()> {
        let path = remote(path)?;
        self.with(|session| {
            let mut upload = session.stream.put_with_stream(path)?;
            pump(source, &mut upload, progress).map_err(Fault::Local)?;
            Ok(upload.finish()?)
        })
    }

    fn make_dir(&self, path: &Path) -> io::Result<()> {
        let path = remote(path)?;
        self.with(|session| Ok(session.stream.mkdir(path)?))
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        let path = remote(path)?;
        self.with(|session| Ok(session.stream.rm(path)?))
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        let path = remote(path)?;
        self.with(|session| Ok(session.stream.rmdir(path)?))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (remote(from)?, remote(to)?);
        self.with(|session| Ok(session.stream.rename(from, to)?))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::fake::FakeServer;
    use super::*;

    fn names(entries: &[Entry]) -> Vec<(String, bool)> {
        let mut names: Vec<_> = entries
            .iter()
            .map(|entry| (entry.name.to_string_lossy().into_owned(), entry.is_dir))
            .collect();
        names.sort();
        names
    }

    fn fill(server: &FakeServer) {
        fs::create_dir(server.root().join("photos")).unwrap();
        fs::write(server.root().join("notes.txt"), vec![b'x'; 1234]).unwrap();
        fs::write(server.root().join("photos/one.jpg"), b"jpeg").unwrap();
        std::os::unix::fs::symlink("photos", server.root().join("album")).unwrap();
        std::os::unix::fs::symlink("notes.txt", server.root().join("latest")).unwrap();
    }

    fn check_listing(server: &FakeServer) {
        fill(server);
        let ftp = server.connect();
        let entries = ftp.list(Path::new("/")).unwrap();
        assert_eq!(
            names(&entries),
            [
                ("album".to_owned(), true),
                ("latest".to_owned(), false),
                ("notes.txt".to_owned(), false),
                ("photos".to_owned(), true),
            ]
        );
        let notes = entries
            .iter()
            .find(|entry| entry.name == "notes.txt")
            .unwrap();
        assert_eq!((notes.size, notes.is_link), (1234, false));
        assert!(notes.modified.is_some());
        assert!(
            entries
                .iter()
                .find(|entry| entry.name == "album")
                .unwrap()
                .is_link
        );
        assert_eq!(
            names(&ftp.list(Path::new("/photos")).unwrap()),
            [("one.jpg".to_owned(), false)]
        );
        assert!(ftp.list(Path::new("/missing")).is_err());
    }

    #[test]
    fn a_directory_is_listed_from_the_lines_of_list() {
        check_listing(&FakeServer::start());
    }

    #[test]
    fn a_directory_is_listed_from_the_lines_of_mlsd() {
        check_listing(&FakeServer::start_with_mlsd());
    }

    #[test]
    fn files_go_up_and_come_down() {
        let server = FakeServer::start();
        let ftp = server.connect();
        let content: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
        let mut moved = 0;
        ftp.write(
            Path::new("/up.bin"),
            &mut content.as_slice(),
            &mut |bytes| {
                moved += bytes;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(moved, 200_000);
        assert_eq!(fs::read(server.root().join("up.bin")).unwrap(), content);

        let mut down = Vec::new();
        ftp.read(Path::new("/up.bin"), &mut down, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(down, content);

        let missing = ftp.read(Path::new("/missing"), &mut down, &mut |_| Ok(()));
        assert!(missing.unwrap_err().to_string().starts_with("550 "));
        assert_eq!(
            server.logins(),
            1,
            "a refusal leaves the connection as it is"
        );
    }

    #[test]
    fn folders_and_names_change() {
        let server = FakeServer::start();
        let ftp = server.connect();
        ftp.make_dir(Path::new("/new")).unwrap();
        ftp.write(Path::new("/new/a"), &mut &b"a"[..], &mut |_| Ok(()))
            .unwrap();
        ftp.rename(Path::new("/new/a"), Path::new("/new/b"))
            .unwrap();
        assert!(server.root().join("new/b").is_file());
        assert!(
            ftp.remove_dir(Path::new("/new")).is_err(),
            "it is not empty"
        );
        ftp.remove_file(Path::new("/new/b")).unwrap();
        ftp.remove_dir(Path::new("/new")).unwrap();
        assert!(!server.root().join("new").exists());
    }

    #[test]
    fn a_connection_the_server_closed_is_opened_again() {
        let server = FakeServer::start();
        let ftp = server.connect();
        ftp.make_dir(Path::new("/one")).unwrap();
        server.hang_up();
        ftp.make_dir(Path::new("/two")).unwrap();
        assert!(server.root().join("two").is_dir());
        assert_eq!(server.logins(), 2);
    }

    #[test]
    fn a_transfer_that_is_stopped_does_not_stop_the_next_call() {
        let server = FakeServer::start();
        fs::write(server.root().join("big"), vec![0u8; 300_000]).unwrap();
        let ftp = server.connect();
        let stopped = ftp.read(Path::new("/big"), &mut Vec::new(), &mut |_| {
            Err(io::Error::other("Cancelled"))
        });
        assert_eq!(stopped.unwrap_err().to_string(), "Cancelled");
        assert_eq!(ftp.list(Path::new("/")).unwrap().len(), 1);
    }

    #[test]
    fn a_wrong_password_and_a_server_without_tls_are_told_apart() {
        let server = FakeServer::start();
        let mut account = server.account();
        let unsecured = Ftp::connect(account.clone(), Security::Tls).unwrap_err();
        assert!(matches!(unsecured, Failure::Unsecured(_)), "{unsecured}");

        account.password = "wrong".to_owned();
        let refused = Ftp::connect(account, Security::Plain).unwrap_err();
        assert_eq!(refused, Failure::Other("530 Login incorrect".to_owned()));
    }

    #[test]
    fn the_label_names_the_login_and_the_caution_the_missing_encryption() {
        let server = FakeServer::start();
        let ftp = server.connect();
        assert_eq!(
            ftp.label(),
            format!("ftp://user@127.0.0.1:{}", server.account().port)
        );
        assert_eq!(ftp.caution(), Some("not encrypted"));
        assert!(!format!("{ftp:?}").contains(fake::PASSWORD));
    }

    #[test]
    fn a_name_with_a_line_break_is_not_sent() {
        let server = FakeServer::start();
        let ftp = server.connect();
        let sneaky = Path::new("/a\r\nDELE notes.txt");
        assert_eq!(
            ftp.make_dir(sneaky).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    /// The test server knows no TLS, so the encrypted way is checked by hand against a
    /// real one: `FTP_CHECK_HOST=... FTP_CHECK_USER=... FTP_CHECK_PASSWORD=... cargo test
    /// encrypted -- --ignored --nocapture`.
    #[test]
    #[ignore = "talks to the server named in FTP_CHECK_HOST"]
    fn a_real_server_is_listed_over_an_encrypted_connection() {
        let variable = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
        let account = Account {
            host: variable("FTP_CHECK_HOST"),
            port: DEFAULT_PORT,
            user: variable("FTP_CHECK_USER"),
            password: variable("FTP_CHECK_PASSWORD"),
        };
        let (ftp, start) = Ftp::connect(account, Security::Tls).unwrap();
        assert_eq!(ftp.caution(), None);
        let entries = ftp.list(&start).unwrap();
        println!(
            "{} lists {} entries in {}",
            ftp.label(),
            entries.len(),
            start.display()
        );
        let file = entries
            .iter()
            .find(|entry| !entry.is_dir)
            .expect("a file to read");
        let mut content = Vec::new();
        ftp.read(&start.join(&file.name), &mut content, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(content.len() as u64, file.size);
    }

    #[test]
    fn a_link_in_the_words_of_unix_is_read_as_a_link() {
        let line = "type=OS.unix=slink:/pub/photos;modify=20240101120000;size=6; album";
        let entry = entry(line, true).expect("the line is an entry");
        assert!(entry.is_link);
        assert_eq!(entry.name, "album");
        assert!(super::entry("type=cdir;modify=20240101120000; .", true).is_none());
        assert!(super::entry("total 12", false).is_none());
    }
}
