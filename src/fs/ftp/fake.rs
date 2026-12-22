//! An FTP server for the tests: a directory of its own on the local disk, served on a
//! port of this machine. It knows the commands the backend sends. Started with TLS, it
//! shows a certificate of its own making, which no authority vouches for.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use chrono::{DateTime, Local, Utc};
use suppaftp::rustls::pki_types::pem::PemObject;
use suppaftp::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use suppaftp::rustls::{ServerConfig, ServerConnection, StreamOwned};

use super::{Account, Ftp, Security};
use crate::testdir::TestDir;

pub const USER: &str = "user";
pub const PASSWORD: &str = "secret";

/// Made for these tests alone: `openssl req -x509 -newkey ec`, good for a hundred years.
const CERTIFICATE: &[u8] = include_bytes!("fake-cert.pem");
const KEY: &[u8] = include_bytes!("fake-key.pem");

pub struct FakeServer {
    root: TestDir,
    port: u16,
    shared: Arc<Shared>,
}

struct Shared {
    root: PathBuf,
    /// Directories are listed with `MLSD` too, not with `LIST` alone.
    mlsd: bool,
    /// Set for a server that knows `AUTH TLS`.
    tls: Option<Arc<ServerConfig>>,
    stopped: AtomicBool,
    logins: AtomicUsize,
    controls: Mutex<Vec<TcpStream>>,
}

impl FakeServer {
    pub fn start() -> Self {
        Self::serving(false, None)
    }

    pub fn start_with_mlsd() -> Self {
        Self::serving(true, None)
    }

    pub fn start_with_tls() -> Self {
        let provider = Arc::new(suppaftp::rustls::crypto::aws_lc_rs::default_provider());
        let certificate = CertificateDer::from_pem_slice(CERTIFICATE).unwrap();
        let key = PrivateKeyDer::from_pem_slice(KEY).unwrap();
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .unwrap();
        Self::serving(false, Some(Arc::new(config)))
    }

    fn serving(mlsd: bool, tls: Option<Arc<ServerConfig>>) -> Self {
        let root = TestDir::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared {
            root: root.path().to_owned(),
            mlsd,
            tls,
            stopped: AtomicBool::new(false),
            logins: AtomicUsize::new(0),
            controls: Mutex::default(),
        });
        let accepting = Arc::clone(&shared);
        thread::spawn(move || {
            for control in listener.incoming().flatten() {
                if accepting.stopped.load(Ordering::Relaxed) {
                    break;
                }
                let shared = Arc::clone(&accepting);
                thread::spawn(move || {
                    let closing = control.try_clone();
                    let _ = Connection::new(shared).serve(control);
                    // The copy kept for `hang_up` would hold the connection open, and a
                    // client that a failed handshake left waiting would wait on.
                    if let Ok(socket) = closing {
                        let _ = socket.shutdown(Shutdown::Both);
                    }
                });
            }
        });
        Self { root, port, shared }
    }

    /// The directory the server shows as `/`.
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    pub fn account(&self) -> Account {
        Account {
            host: "127.0.0.1".to_owned(),
            port: self.port,
            user: USER.to_owned(),
            password: PASSWORD.to_owned(),
        }
    }

    pub fn connect(&self) -> Ftp {
        Ftp::connect(self.account(), Security::Plain).unwrap().0
    }

    /// Closes every connection, as a server does with the ones that were quiet too long.
    pub fn hang_up(&self) {
        for control in self.shared.controls.lock().unwrap().drain(..) {
            let _ = control.shutdown(Shutdown::Both);
        }
    }

    pub fn logins(&self) -> usize {
        self.shared.logins.load(Ordering::Relaxed)
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
        self.hang_up();
        // Wakes the thread that waits for the next connection.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// A connection as it is, or under TLS.
enum Wire {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ServerConnection, TcpStream>>),
}

impl Wire {
    fn secured(socket: TcpStream, config: &Arc<ServerConfig>) -> io::Result<Self> {
        let session = ServerConnection::new(Arc::clone(config)).map_err(io::Error::other)?;
        Ok(Self::Tls(Box::new(StreamOwned::new(session, socket))))
    }

    /// Tells the other end that nothing more comes, which under TLS takes a message.
    fn end(mut self) -> io::Result<()> {
        if let Self::Tls(stream) = &mut self {
            stream.conn.send_close_notify();
        }
        self.flush()
    }

    fn line(&mut self) -> io::Result<Option<String>> {
        let mut line = Vec::new();
        let mut byte = [0u8];
        while self.read(&mut byte)? == 1 {
            if byte[0] == b'\n' {
                let line = String::from_utf8_lossy(&line);
                return Ok(Some(line.trim_end_matches('\r').to_owned()));
            }
            line.push(byte[0]);
        }
        Ok(None)
    }

    fn say(&mut self, reply: &str) -> io::Result<()> {
        self.write_all(format!("{reply}\r\n").as_bytes())?;
        self.flush()
    }
}

impl Read for Wire {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(socket) => socket.read(buffer),
            Self::Tls(stream) => stream.read(buffer),
        }
    }
}

impl Write for Wire {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(socket) => socket.write(buffer),
            Self::Tls(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(socket) => socket.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

struct Connection {
    shared: Arc<Shared>,
    user: String,
    /// As the client sees it, from `/`.
    dir: PathBuf,
    passive: Option<TcpListener>,
    renaming: Option<PathBuf>,
    /// The client asked for the data connections to be under TLS as well.
    protected: bool,
}

impl Connection {
    fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            user: String::new(),
            dir: PathBuf::from("/"),
            passive: None,
            renaming: None,
            protected: false,
        }
    }

    fn serve(mut self, socket: TcpStream) -> io::Result<()> {
        self.shared
            .controls
            .lock()
            .unwrap()
            .push(socket.try_clone()?);
        let mut control = Wire::Plain(socket.try_clone()?);
        control.say("220 A server for the tests")?;
        while let Some(line) = control.line()? {
            let (command, argument) = line.split_once(' ').unwrap_or((&line, ""));
            let command = command.to_ascii_uppercase();
            match (command.as_str(), &self.shared.tls) {
                ("QUIT", _) => return control.say("221 Bye"),
                ("AUTH", Some(config)) => {
                    control.say("234 Go on")?;
                    control = Wire::secured(socket.try_clone()?, config)?;
                }
                _ => {
                    let answer = self.answer(&command, argument, &mut control)?;
                    control.say(&answer)?;
                }
            }
        }
        Ok(())
    }

    /// Does what the command asks and gives the line that ends its reply.
    fn answer(&mut self, command: &str, argument: &str, control: &mut Wire) -> io::Result<String> {
        let done = |done: io::Result<()>, fine: &str| match done {
            Ok(()) => fine.to_owned(),
            Err(err) => format!("550 {err}"),
        };
        Ok(match command {
            "USER" => {
                self.user = argument.to_owned();
                "331 And the password".to_owned()
            }
            "PASS" if self.user == USER && argument == PASSWORD => {
                self.shared.logins.fetch_add(1, Ordering::Relaxed);
                "230 Logged in".to_owned()
            }
            "PASS" => "530 Login incorrect".to_owned(),
            "AUTH" => "502 Encryption is not on offer".to_owned(),
            "PBSZ" => "200 Fine".to_owned(),
            "PROT" => {
                self.protected = argument == "P";
                "200 Fine".to_owned()
            }
            "SYST" => "215 UNIX Type: L8".to_owned(),
            "FEAT" if self.shared.mlsd => {
                "211-Features:\r\n MLST type*;size*;modify*;\r\n UTF8\r\n211 End".to_owned()
            }
            "FEAT" => "211-Features:\r\n UTF8\r\n211 End".to_owned(),
            "OPTS" | "TYPE" | "NOOP" => "200 Fine".to_owned(),
            "PWD" => format!("257 \"{}\" is the directory", self.dir.display()),
            "CWD" => {
                let dir = self.seen(argument);
                if self.on_disk(&dir).is_dir() {
                    self.dir = dir;
                    "250 There".to_owned()
                } else {
                    "550 No such directory".to_owned()
                }
            }
            "PASV" => {
                let listener = TcpListener::bind(("127.0.0.1", 0))?;
                let port = listener.local_addr()?.port();
                self.passive = Some(listener);
                format!(
                    "227 Entering Passive Mode (127,0,0,1,{},{})",
                    port / 256,
                    port % 256
                )
            }
            // Each with a line that is no entry of the directory, as real servers send.
            // Without the names that begin with a dot, as `ls` and many servers do.
            "LIST" => {
                let listing = format!("total 0\r\n{}", self.listing(list_line, false)?);
                self.send(control, listing.as_bytes())?
            }
            "MLSD" if self.shared.mlsd => {
                let own = "type=cdir;modify=20240101000000; .\r\n";
                let listing = format!("{own}{}", self.listing(mlsd_line, true)?);
                self.send(control, listing.as_bytes())?
            }
            "SIZE" => match fs::metadata(self.on_disk(&self.seen(argument))) {
                Ok(metadata) if metadata.is_file() => format!("213 {}", metadata.len()),
                _ => "550 No such file".to_owned(),
            },
            "RETR" => match fs::read(self.on_disk(&self.seen(argument))) {
                Ok(content) => self.send(control, &content)?,
                Err(err) => format!("550 {err}"),
            },
            "STOR" => match File::create(self.on_disk(&self.seen(argument))) {
                Ok(mut file) => {
                    control.say("150 Send it")?;
                    let mut data = self.data()?;
                    let mut piece = [0u8; 16 * 1024];
                    // A client that closes without the message of TLS has ended all the same.
                    while let Ok(count @ 1..) = data.read(&mut piece) {
                        file.write_all(&piece[..count])?;
                    }
                    "226 Stored".to_owned()
                }
                Err(err) => format!("550 {err}"),
            },
            "MKD" => done(
                fs::create_dir(self.on_disk(&self.seen(argument))),
                "257 Made",
            ),
            "RMD" => done(
                fs::remove_dir(self.on_disk(&self.seen(argument))),
                "250 Removed",
            ),
            "SITE" => {
                let mut words = argument.splitn(3, ' ');
                let mode = match (words.next(), words.next()) {
                    (Some("CHMOD"), Some(mode)) => u32::from_str_radix(mode, 8).ok(),
                    _ => None,
                };
                match (mode, words.next()) {
                    (Some(mode), Some(path)) => done(
                        fs::set_permissions(
                            self.on_disk(&self.seen(path)),
                            fs::Permissions::from_mode(mode),
                        ),
                        "200 Changed",
                    ),
                    _ => "500 Not understood".to_owned(),
                }
            }
            "DELE" => done(
                fs::remove_file(self.on_disk(&self.seen(argument))),
                "250 Deleted",
            ),
            "RNFR" => {
                let from = self.on_disk(&self.seen(argument));
                if from.symlink_metadata().is_ok() {
                    self.renaming = Some(from);
                    "350 And the new name".to_owned()
                } else {
                    "550 No such file".to_owned()
                }
            }
            "RNTO" => match self.renaming.take() {
                Some(from) => done(
                    fs::rename(from, self.on_disk(&self.seen(argument))),
                    "250 Renamed",
                ),
                None => "503 RNFR comes first".to_owned(),
            },
            _ => "502 Not known here".to_owned(),
        })
    }

    /// A path of the client's, from `/`.
    fn seen(&self, argument: &str) -> PathBuf {
        self.dir.join(argument)
    }

    fn on_disk(&self, seen: &Path) -> PathBuf {
        self.shared
            .root
            .join(seen.strip_prefix("/").unwrap_or(seen))
    }

    /// The connection the client made for the data of the command.
    fn data(&mut self) -> io::Result<Wire> {
        let listener = self
            .passive
            .take()
            .ok_or_else(|| io::Error::other("no PASV before the transfer"))?;
        let socket = listener.accept()?.0;
        match &self.shared.tls {
            Some(config) if self.protected => Wire::secured(socket, config),
            _ => Ok(Wire::Plain(socket)),
        }
    }

    fn send(&mut self, control: &mut Wire, content: &[u8]) -> io::Result<String> {
        control.say("150 Here it comes")?;
        let mut data = self.data()?;
        data.write_all(content)?;
        data.end()?;
        Ok("226 Sent".to_owned())
    }

    fn listing(
        &self,
        line: fn(&str, &fs::Metadata, Option<&Path>) -> String,
        with_hidden: bool,
    ) -> io::Result<String> {
        let mut names: Vec<_> = fs::read_dir(self.on_disk(&self.dir))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<_>>()?;
        names.sort();
        names.retain(|name| with_hidden || !name.as_encoded_bytes().starts_with(b"."));
        let mut listing = String::new();
        for name in names {
            let path = self.on_disk(&self.dir).join(&name);
            let metadata = path.symlink_metadata()?;
            let target = fs::read_link(&path).ok();
            listing.push_str(&line(&name.to_string_lossy(), &metadata, target.as_deref()));
            listing.push_str("\r\n");
        }
        Ok(listing)
    }
}

/// `-rw-r--r-- 1 owner group 1234 Nov 05  2018 name`
fn list_line(name: &str, metadata: &fs::Metadata, target: Option<&Path>) -> String {
    let kind = match (target, metadata.is_dir()) {
        (Some(_), _) => 'l',
        (None, true) => 'd',
        (None, false) => '-',
    };
    let modified: DateTime<Local> = metadata.modified().unwrap().into();
    let mut line = format!(
        "{kind}{} 1 owner group {} {} {name}",
        crate::fs::mode_text(metadata.mode()),
        metadata.len(),
        modified.format("%b %d  %Y"),
    );
    if let Some(target) = target {
        line.push_str(&format!(" -> {}", target.display()));
    }
    line
}

/// `type=file;size=1234;modify=20181105134600; name`
fn mlsd_line(name: &str, metadata: &fs::Metadata, target: Option<&Path>) -> String {
    let kind = match (target, metadata.is_dir()) {
        (Some(_), _) => "OS.unix=symlink",
        (None, true) => "dir",
        (None, false) => "file",
    };
    let modified: DateTime<Utc> = metadata.modified().unwrap().into();
    format!(
        "type={kind};size={};modify={}; {name}",
        metadata.len(),
        modified.format("%Y%m%d%H%M%S"),
    )
}
