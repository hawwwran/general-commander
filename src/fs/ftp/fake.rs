//! An FTP server for the tests: a directory of its own on the local disk, served on a
//! port of this machine. It knows the commands the backend sends and no encryption.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use chrono::{DateTime, Local, Utc};

use super::{Account, Ftp, Security};
use crate::testdir::TestDir;

pub const USER: &str = "user";
pub const PASSWORD: &str = "secret";

pub struct FakeServer {
    root: TestDir,
    port: u16,
    shared: Arc<Shared>,
}

struct Shared {
    root: PathBuf,
    /// Directories are listed with `MLSD` too, not with `LIST` alone.
    mlsd: bool,
    stopped: AtomicBool,
    logins: AtomicUsize,
    controls: Mutex<Vec<TcpStream>>,
}

impl FakeServer {
    pub fn start() -> Self {
        Self::serving(false)
    }

    pub fn start_with_mlsd() -> Self {
        Self::serving(true)
    }

    fn serving(mlsd: bool) -> Self {
        let root = TestDir::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared {
            root: root.path().to_owned(),
            mlsd,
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
                    let _ = Connection::new(shared).serve(control);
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

struct Connection {
    shared: Arc<Shared>,
    user: String,
    /// As the client sees it, from `/`.
    dir: PathBuf,
    passive: Option<TcpListener>,
    renaming: Option<PathBuf>,
}

impl Connection {
    fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            user: String::new(),
            dir: PathBuf::from("/"),
            passive: None,
            renaming: None,
        }
    }

    fn serve(mut self, mut control: TcpStream) -> io::Result<()> {
        self.shared
            .controls
            .lock()
            .unwrap()
            .push(control.try_clone()?);
        let mut commands = BufReader::new(control.try_clone()?);
        say(&mut control, "220 A server for the tests")?;
        loop {
            let mut line = String::new();
            if commands.read_line(&mut line)? == 0 {
                return Ok(());
            }
            let line = line.trim_end_matches(['\r', '\n']);
            let (command, argument) = line.split_once(' ').unwrap_or((line, ""));
            let command = command.to_ascii_uppercase();
            if command == "QUIT" {
                return say(&mut control, "221 Bye");
            }
            let answer = self.answer(&command, argument, &mut control)?;
            say(&mut control, &answer)?;
        }
    }

    /// Does what the command asks and gives the line that ends its reply.
    fn answer(
        &mut self,
        command: &str,
        argument: &str,
        control: &mut TcpStream,
    ) -> io::Result<String> {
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
            "LIST" => {
                let listing = format!("total 0\r\n{}", self.listing(list_line)?);
                self.send(control, listing.as_bytes())?
            }
            "MLSD" if self.shared.mlsd => {
                let own = "type=cdir;modify=20240101000000; .\r\n";
                let listing = format!("{own}{}", self.listing(mlsd_line)?);
                self.send(control, listing.as_bytes())?
            }
            "RETR" => match fs::read(self.on_disk(&self.seen(argument))) {
                Ok(content) => self.send(control, &content)?,
                Err(err) => format!("550 {err}"),
            },
            "STOR" => match File::create(self.on_disk(&self.seen(argument))) {
                Ok(mut file) => {
                    say(control, "150 Send it")?;
                    io::copy(&mut self.data()?, &mut file)?;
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
    fn data(&mut self) -> io::Result<TcpStream> {
        let listener = self
            .passive
            .take()
            .ok_or_else(|| io::Error::other("no PASV before the transfer"))?;
        Ok(listener.accept()?.0)
    }

    fn send(&mut self, control: &mut TcpStream, content: &[u8]) -> io::Result<String> {
        say(control, "150 Here it comes")?;
        self.data()?.write_all(content)?;
        Ok("226 Sent".to_owned())
    }

    fn listing(
        &self,
        line: fn(&str, &fs::Metadata, Option<&Path>) -> String,
    ) -> io::Result<String> {
        let mut names: Vec<_> = fs::read_dir(self.on_disk(&self.dir))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<_>>()?;
        names.sort();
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

fn say(control: &mut TcpStream, reply: &str) -> io::Result<()> {
    control.write_all(format!("{reply}\r\n").as_bytes())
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
        "{kind}rw-r--r-- 1 owner group {} {} {name}",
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
