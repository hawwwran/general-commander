//! Files on a server reached over SSH (SFTP).
//!
//! As with FTP, a backend holds one connection whose calls take turns, and opens it
//! again when the server has hung up.
//!
//! Whether the other end is the server the user means is told by its host key. A key
//! that the user's `known_hosts` lists for the server passes. Any other passes only
//! when the user accepted that very key for the server in this app; until then nothing
//! is sent, the user's name included. A connection opened again later takes only the
//! key the first one met.
//!
//! The login tries a password where one was given, then the keys of the SSH agent, then
//! the user's key files that have no passphrase. Keys are never read from `.netrc`; a
//! password may come from there, or from the user when no key got in.

use std::fmt;
use std::io::{self, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

use ssh2::{CheckResult, ErrorCode, FileStat, HashType, KnownHostFileKind, Session};

use super::ftp::{Account, Failure, Fingerprint};
use super::{Backend, Entry, Progress, pump};

pub const DEFAULT_PORT: u16 = 22;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the server may say nothing.
const SILENCE_TIMEOUT_MS: u32 = 60_000;
/// A connection used within this time is taken to be alive.
const IDLE: Duration = Duration::from_secs(10);
/// How many links of a directory are asked about, one question each, to tell the ones
/// that point to a folder. The rest are listed as files.
const LINK_PROBES: usize = 32;
/// How many keys of the SSH agent are offered.
const AGENT_KEYS: usize = 4;
/// The answers of an SFTP server that say what is wrong with a file.
const NO_SUCH_FILE: i32 = 2;
const PERMISSION_DENIED: i32 = 3;

/// Where the user's own SSH files are, which the login and the host key check read.
/// Nothing, for a run that must not touch them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Means {
    known_hosts: Option<PathBuf>,
    /// Private keys, tried in this order.
    identities: Vec<PathBuf>,
    agent: bool,
}

impl Means {
    pub fn of_user() -> Self {
        let Some(dir) = std::env::home_dir().map(|home| home.join(".ssh")) else {
            return Self::default();
        };
        Self {
            known_hosts: Some(dir.join("known_hosts")),
            identities: ["id_ed25519", "id_ecdsa", "id_rsa"]
                .map(|name| dir.join(name))
                .to_vec(),
            agent: true,
        }
    }
}

/// How a host key stands with what the user knows.
#[derive(Debug, PartialEq, Eq)]
enum Standing {
    Known,
    Unknown,
    /// `known_hosts` lists the server with another key.
    Differs,
}

fn standing(listed: CheckResult, key: Fingerprint, accepted: &[Fingerprint]) -> Standing {
    match listed {
        CheckResult::Match => Standing::Known,
        _ if accepted.contains(&key) => Standing::Known,
        CheckResult::Mismatch => Standing::Differs,
        CheckResult::NotFound | CheckResult::Failure => Standing::Unknown,
    }
}

/// `SHA256:` and the hash in base64 without padding, as `ssh-keygen -l` prints it, so
/// that the two can be compared.
pub fn key_text(key: Fingerprint) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::from("SHA256:");
    for triple in key.bytes().chunks(3) {
        let bits = triple
            .iter()
            .fold(0u32, |bits, byte| bits << 8 | u32::from(*byte))
            << (8 * (3 - triple.len()));
        for place in 0..=triple.len() {
            let six = bits >> (18 - 6 * place) & 0x3f;
            text.push(char::from(LETTERS[six as usize]));
        }
    }
    text
}

pub struct Sftp {
    account: Account,
    means: Means,
    /// The key the server showed at the first connection.
    key: Fingerprint,
    link: Mutex<Option<Link>>,
}

struct Link {
    // Kept for as long as its channel is used.
    _session: Session,
    sftp: ssh2::Sftp,
    used: Instant,
}

impl fmt::Debug for Sftp {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Sftp({:?})", self.account)
    }
}

/// What stops a call: the server, or this side of a transfer.
enum Fault {
    Server(ssh2::Error),
    Local(io::Error),
}

impl Fault {
    /// A server that says no to a file has answered, and is ready for the next
    /// question. After anything else the state of the connection is not known.
    fn breaks_the_connection(&self) -> bool {
        !matches!(self, Self::Server(err) if matches!(err.code(), ErrorCode::SFTP(_)))
    }
}

impl From<ssh2::Error> for Fault {
    fn from(err: ssh2::Error) -> Self {
        Self::Server(err)
    }
}

impl From<Fault> for io::Error {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Local(err) => err,
            Fault::Server(err) => said(&err),
        }
    }
}

fn said(err: &ssh2::Error) -> io::Error {
    match err.code() {
        ErrorCode::SFTP(NO_SUCH_FILE) => {
            io::Error::new(io::ErrorKind::NotFound, "No such file or folder")
        }
        ErrorCode::SFTP(PERMISSION_DENIED) => {
            io::Error::new(io::ErrorKind::PermissionDenied, "Permission denied")
        }
        _ => io::Error::other(format!("The server said: {}", err.message())),
    }
}

fn other(err: &ssh2::Error) -> Failure {
    Failure::Other(format!("SSH: {}", err.message()))
}

impl Sftp {
    /// Logs in, which blocks. `accepted` are the host keys the user took for this
    /// server; an empty password is none. With the backend comes the directory the
    /// server put the login in.
    pub fn connect(
        account: Account,
        accepted: &[Fingerprint],
        means: Means,
    ) -> Result<(Self, PathBuf), Failure> {
        let (link, key) = open(&account, &means, Accepted::AnyOf(accepted))?;
        let start = link
            .sftp
            .realpath(Path::new("."))
            .ok()
            .filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| PathBuf::from("/"));
        let sftp = Self {
            account,
            means,
            key,
            link: Mutex::new(Some(link)),
        };
        Ok((sftp, start))
    }

    /// Runs `work` on the connection, which is opened again first when it is gone.
    fn with<T>(&self, work: impl FnOnce(&ssh2::Sftp) -> Result<T, Fault>) -> io::Result<T> {
        let mut held = self.link.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(link) = held.as_ref()
            && link.used.elapsed() >= IDLE
            && let Err(err) = link.sftp.lstat(Path::new("."))
            && Fault::Server(err).breaks_the_connection()
        {
            *held = None;
        }
        let link = match &mut *held {
            Some(link) => link,
            gone => {
                let (link, _) = open(&self.account, &self.means, Accepted::Only(self.key))
                    .map_err(|failure| io::Error::other(failure.to_string()))?;
                gone.insert(link)
            }
        };
        let done = work(&link.sftp);
        link.used = Instant::now();
        done.map_err(|fault| {
            if fault.breaks_the_connection() {
                *held = None;
            }
            fault.into()
        })
    }
}

/// Which host keys a connection takes.
enum Accepted<'a> {
    /// What `known_hosts` lists, and these.
    AnyOf(&'a [Fingerprint]),
    /// This one and no other, whatever is listed anywhere.
    Only(Fingerprint),
}

fn open(
    account: &Account,
    means: &Means,
    accepted: Accepted<'_>,
) -> Result<(Link, Fingerprint), Failure> {
    let stream = reach(&account.host, account.port)?;
    let mut session = Session::new().map_err(|err| other(&err))?;
    session.set_timeout(SILENCE_TIMEOUT_MS);
    session.set_tcp_stream(stream);
    session.handshake().map_err(|err| other(&err))?;

    let key = host_key(&session)?;
    let standing = match accepted {
        Accepted::Only(only) if only == key => Standing::Known,
        Accepted::Only(_) => {
            let why = "The server shows another key than when this connection was opened";
            return Err(Failure::Other(why.to_owned()));
        }
        Accepted::AnyOf(accepted) => standing(listed(&session, account, means), key, accepted),
    };
    if standing != Standing::Known {
        return Err(Failure::UnknownHost {
            fingerprint: key,
            differs: standing == Standing::Differs,
        });
    }

    log_in(&session, account, means)?;
    let sftp = session.sftp().map_err(|err| other(&err))?;
    let link = Link {
        _session: session,
        sftp,
        used: Instant::now(),
    };
    Ok((link, key))
}

fn reach(host: &str, port: u16) -> Result<TcpStream, Failure> {
    let failed = |err: io::Error| Failure::Other(err.to_string());
    let mut last = io::Error::other("The name of the server gave no address");
    for address in (host, port).to_socket_addrs().map_err(failed)? {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(err) => last = err,
        }
    }
    Err(failed(last))
}

fn host_key(session: &Session) -> Result<Fingerprint, Failure> {
    let hash = session.host_key_hash(HashType::Sha256);
    hash.and_then(|hash| <[u8; 32]>::try_from(hash).ok())
        .map(Fingerprint::of_hash)
        .ok_or_else(|| Failure::Other("The server showed no key".to_owned()))
}

/// What the user's `known_hosts` says to the key of the session.
fn listed(session: &Session, account: &Account, means: &Means) -> CheckResult {
    let (Some(file), Some((key, _))) = (&means.known_hosts, session.host_key()) else {
        return CheckResult::NotFound;
    };
    let Ok(mut hosts) = session.known_hosts() else {
        return CheckResult::NotFound;
    };
    if hosts.read_file(file, KnownHostFileKind::OpenSSH).is_err() {
        return CheckResult::NotFound;
    }
    hosts.check_port(&account.host, account.port, key)
}

fn log_in(session: &Session, account: &Account, means: &Means) -> Result<(), Failure> {
    let user = account.user.as_str();
    // Also where the name goes to the server first, as every login does.
    let offered = session.auth_methods(user).unwrap_or_default().to_owned();
    let takes_password = offered.split(',').any(|method| method == "password");
    let has_password = !account.password.is_empty();
    // A password that was given goes first: a server hangs up after a few refused
    // tries, and the keys could use them all up.
    if !session.authenticated() && takes_password && has_password {
        let _ = session.userauth_password(user, &account.password);
    }
    if !session.authenticated() && means.agent {
        offer_agent_keys(session, user);
    }
    for identity in &means.identities {
        if session.authenticated() {
            break;
        }
        if identity.is_file() {
            // One with a passphrase fails here and is passed over: the agent is the
            // place for those.
            let _ = session.userauth_pubkey_file(user, None, identity, None);
        }
    }
    if session.authenticated() {
        return Ok(());
    }
    let why = match (takes_password, has_password) {
        (true, false) => return Err(Failure::NeedsPassword),
        (true, true) => "The server refused the password, and took none of your keys",
        (false, _) => "The server took none of your keys, and takes no password",
    };
    Err(Failure::Other(why.to_owned()))
}

/// Offers the keys the SSH agent holds, one after another. Not more than a few: each
/// one refused is a try the server counts.
fn offer_agent_keys(session: &Session, user: &str) {
    let Ok(mut agent) = session.agent() else {
        return;
    };
    if agent.connect().is_err() || agent.list_identities().is_err() {
        return;
    }
    for identity in agent
        .identities()
        .unwrap_or_default()
        .iter()
        .take(AGENT_KEYS)
    {
        if agent.userauth(user, identity).is_ok() || session.authenticated() {
            break;
        }
    }
    let _ = agent.disconnect();
}

fn entry(name: &Path, stat: &FileStat, points_to_dir: bool) -> Option<Entry> {
    let is_link = stat.file_type().is_symlink();
    let is_dir = if is_link {
        points_to_dir
    } else {
        stat.is_dir()
    };
    let mode = stat.perm.map(|perm| perm & 0o7777);
    Some(Entry {
        name: name.file_name()?.to_owned(),
        is_dir,
        is_link,
        size: if is_dir { 0 } else { stat.size.unwrap_or(0) },
        modified: stat
            .mtime
            .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds)),
        executable: !is_dir && mode.is_some_and(|mode| mode & 0o111 != 0),
        protected: false,
        mode,
        kind: None,
    })
}

impl Backend for Sftp {
    fn apart(&self) -> Option<Arc<dyn Backend>> {
        Some(Arc::new(Self {
            account: self.account.clone(),
            means: self.means.clone(),
            key: self.key,
            link: Mutex::new(None),
        }))
    }

    fn label(&self) -> String {
        let Account {
            host, port, user, ..
        } = &self.account;
        let mut label = format!("sftp://{user}@{host}");
        if *port != DEFAULT_PORT {
            label.push_str(&format!(":{port}"));
        }
        label
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        self.with(|sftp| {
            let mut probes = LINK_PROBES;
            let listed = sftp.readdir(dir)?;
            Ok(listed
                .iter()
                .filter_map(|(path, stat)| {
                    let probe = stat.file_type().is_symlink() && probes > 0;
                    if probe {
                        probes -= 1;
                    }
                    let points_to_dir =
                        probe && sftp.stat(path).is_ok_and(|target| target.is_dir());
                    entry(path, stat, points_to_dir)
                })
                .collect())
        })
    }

    fn local_path(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    fn read(&self, path: &Path, sink: &mut dyn Write, progress: Progress) -> io::Result<()> {
        self.with(|sftp| {
            let mut file = sftp.open(path)?;
            pump(&mut file, sink, progress).map_err(Fault::Local)
        })
    }

    fn write(&self, path: &Path, source: &mut dyn io::Read, progress: Progress) -> io::Result<()> {
        self.with(|sftp| {
            let mut file = sftp.create(path)?;
            pump(source, &mut file, progress).map_err(Fault::Local)?;
            // Not left to the drop, which would keep quiet about a write that failed.
            Ok(file.close()?)
        })
    }

    fn has_file(&self, path: &Path) -> io::Result<bool> {
        self.with(|sftp| match sftp.lstat(path) {
            Ok(_) => Ok(true),
            Err(err) if err.code() == ErrorCode::SFTP(NO_SUCH_FILE) => Ok(false),
            Err(err) => Err(err.into()),
        })
    }

    fn make_dir(&self, path: &Path) -> io::Result<()> {
        self.with(|sftp| Ok(sftp.mkdir(path, 0o755)?))
    }

    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        let stat = FileStat {
            size: None,
            uid: None,
            gid: None,
            perm: Some(mode),
            atime: None,
            mtime: None,
        };
        self.with(|sftp| Ok(sftp.setstat(path, stat)?))
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.with(|sftp| Ok(sftp.unlink(path)?))
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.with(|sftp| Ok(sftp.rmdir(path)?))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.with(|sftp| Ok(sftp.rename(from, to, None)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(digit: char) -> Fingerprint {
        digit.to_string().repeat(64).parse().unwrap()
    }

    #[test]
    fn a_host_key_passes_when_known_hosts_lists_it_or_the_user_accepted_it() {
        let accepted = [key('a')];
        assert_eq!(standing(CheckResult::Match, key('b'), &[]), Standing::Known);
        assert_eq!(
            standing(CheckResult::NotFound, key('a'), &accepted),
            Standing::Known
        );
        assert_eq!(
            standing(CheckResult::NotFound, key('b'), &accepted),
            Standing::Unknown
        );
        assert_eq!(
            standing(CheckResult::Failure, key('b'), &[]),
            Standing::Unknown
        );
        assert_eq!(
            standing(CheckResult::Mismatch, key('b'), &accepted),
            Standing::Differs
        );
        // Accepted in the app after the user was told that known_hosts differs.
        assert_eq!(
            standing(CheckResult::Mismatch, key('a'), &accepted),
            Standing::Known
        );
    }

    #[test]
    fn a_key_is_written_as_ssh_keygen_writes_it() {
        // The SHA-256 of nothing, which `printf '' | openssl dgst -sha256 -binary |
        // base64` gives as 47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=.
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(
            key_text(empty.parse().unwrap()),
            "SHA256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU"
        );
    }

    #[test]
    fn an_entry_is_read_from_what_the_server_says_of_a_file() {
        let stat = |perm, size| FileStat {
            size: Some(size),
            uid: None,
            gid: None,
            perm: Some(perm),
            atime: None,
            mtime: Some(86_400),
        };
        let file = entry(Path::new("/srv/run.sh"), &stat(0o100_755, 12), false).unwrap();
        assert_eq!(file.name, "run.sh");
        assert!(!file.is_dir && !file.is_link && file.executable);
        assert_eq!((file.size, file.mode), (12, Some(0o755)));
        assert_eq!(
            file.modified,
            Some(UNIX_EPOCH + Duration::from_secs(86_400))
        );

        let dir = entry(Path::new("/srv/www"), &stat(0o040_755, 4096), false).unwrap();
        assert!(dir.is_dir && !dir.executable);
        assert_eq!(dir.size, 0);

        let link = entry(Path::new("/srv/current"), &stat(0o120_777, 7), true).unwrap();
        assert!(link.is_link && link.is_dir);
        let link = entry(Path::new("/srv/latest"), &stat(0o120_777, 7), false).unwrap();
        assert!(link.is_link && !link.is_dir);

        assert!(entry(Path::new("/"), &stat(0o040_755, 0), false).is_none());
    }

    #[test]
    fn a_server_that_is_not_there_fails_without_asking_anything() {
        // A port nothing listens on: bound, then let go.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let account = Account {
            host: "127.0.0.1".to_owned(),
            port,
            user: "user".to_owned(),
            password: String::new(),
        };
        let failed = Sftp::connect(account, &[], Means::default());
        assert!(
            matches!(failed, Err(Failure::Other(_))),
            "{:?}",
            failed.err()
        );
    }
}
