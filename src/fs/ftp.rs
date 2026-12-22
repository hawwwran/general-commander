//! Files on an FTP server.
//!
//! FTP answers one command at a time, so a backend holds one connection and its calls
//! take turns. A server hangs up on a connection that is quiet for some minutes: before
//! a call the backend asks whether the server is still there, and logs in again when it
//! is not.
//!
//! The connection is encrypted (explicit TLS) unless [`Security::Plain`] is asked for,
//! which the app does only after the user said so. The server's certificate is checked
//! against the certificate authorities of the system. One that fails the check is taken
//! all the same when its fingerprint is among those the user trusts for the server: the
//! connection is then encrypted, and whether the other end is the server the user means
//! rests on the user having accepted that very certificate before.

#[cfg(test)]
pub mod fake;

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use suppaftp::Status;
use suppaftp::list::{File, ListParser, PosixPexQuery};
use suppaftp::rustls::client::WebPkiServerVerifier;
use suppaftp::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use suppaftp::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use suppaftp::rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error as TlsError, RootCertStore,
    SignatureScheme,
};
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

/// The SHA-256 of a certificate, or of the host key of an SSH server, which tells it
/// from every other one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn of_hash(hash: [u8; 32]) -> Self {
        Self(hash)
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    fn of(certificate: &CertificateDer<'_>) -> Self {
        let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, certificate);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(hash.as_ref());
        Self(bytes)
    }
}

/// `3f9a 01bc ...`: sixteen groups of four, as it is shown to the user and kept.
impl fmt::Display for Fingerprint {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, pair) in self.0.chunks(2).enumerate() {
            let gap = if index == 0 { "" } else { " " };
            write!(out, "{gap}{:02x}{:02x}", pair[0], pair[1])?;
        }
        Ok(())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{self}")
    }
}

impl FromStr for Fingerprint {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let digits: Vec<u32> = text
            .chars()
            .filter(|character| !character.is_whitespace() && *character != ':')
            .map(|character| character.to_digit(16).ok_or(()))
            .collect::<Result<_, _>>()?;
        let bytes: Vec<u8> = digits
            .chunks(2)
            .map(|pair| (pair[0] * 16 + pair.get(1).copied().unwrap_or(0)) as u8)
            .collect();
        if digits.len() != 64 {
            return Err(());
        }
        bytes.try_into().map(Self).map_err(drop)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Security {
    /// Encrypted. A certificate that fails the check passes when it is one of these;
    /// over SSH, a host key that `known_hosts` does not list.
    Tls(Vec<Fingerprint>),
    /// The password and the files go over the network as they are.
    Plain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The server is there and the connection could not be encrypted; why.
    Unsecured(String),
    /// The server offers encryption with a certificate that fails the check and that
    /// the user has not accepted.
    Untrusted {
        why: String,
        fingerprint: Fingerprint,
    },
    /// SFTP: the server shows a host key that neither `known_hosts` vouches for nor
    /// the user has accepted. Nothing was sent to it.
    UnknownHost {
        fingerprint: Fingerprint,
        /// `known_hosts` lists the server with another key.
        differs: bool,
    },
    /// SFTP: no key got in; the server takes a password and none was given.
    NeedsPassword,
    Other(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsecured(why) => write!(out, "The connection could not be encrypted: {why}"),
            Self::Untrusted { why, .. } => {
                write!(out, "The certificate of the server is not trusted: {why}")
            }
            Self::UnknownHost { .. } => out.write_str("The key of the server is not known"),
            Self::NeedsPassword => out.write_str("The server asks for a password"),
            Self::Other(why) => out.write_str(why),
        }
    }
}

pub struct Ftp {
    account: Account,
    /// None for a connection that is not encrypted.
    tls: Option<Tls>,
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
            Security::Tls(trusted) => Some(Tls::new(trusted).map_err(Failure::Unsecured)?),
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

/// How the connections of one backend are encrypted.
#[derive(Clone)]
struct Tls {
    config: Arc<ClientConfig>,
    check: Arc<Check>,
}

impl Tls {
    fn new(trusted: Vec<Fingerprint>) -> Result<Self, String> {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        if roots.is_empty() {
            return Err("no certificate authorities were found on this system".to_owned());
        }
        let provider = Arc::new(suppaftp::rustls::crypto::aws_lc_rs::default_provider());
        let authorities =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
                .build()
                .map_err(|err| err.to_string())?;
        let check = Arc::new(Check {
            authorities,
            trusted,
            refused: Mutex::default(),
        });
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| err.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::clone(&check) as Arc<dyn ServerCertVerifier>)
            .with_no_client_auth();
        Ok(Self {
            config: Arc::new(config),
            check,
        })
    }
}

/// The check of a server's certificate: the authorities decide, and where they say no,
/// a certificate the user trusts for this server passes.
///
/// Only the verdict on the certificate is overridden. That the server holds the key of
/// the certificate is checked as ever, so a trusted certificate cannot be shown by
/// someone who merely copied it.
#[derive(Debug)]
struct Check {
    authorities: Arc<WebPkiServerVerifier>,
    trusted: Vec<Fingerprint>,
    /// The certificate turned down last, to ask the user about.
    refused: Mutex<Option<(Fingerprint, CertificateError)>>,
}

impl ServerCertVerifier for Check {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let verdict = self.authorities.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        );
        let Err(TlsError::InvalidCertificate(why)) = &verdict else {
            return verdict;
        };
        let fingerprint = Fingerprint::of(end_entity);
        if self.trusted.contains(&fingerprint) {
            return Ok(ServerCertVerified::assertion());
        }
        let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        *refused = Some((fingerprint, why.clone()));
        verdict
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.authorities
            .verify_tls12_signature(message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.authorities
            .verify_tls13_signature(message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.authorities.supported_verify_schemes()
    }
}

/// Why a certificate failed the check, in words for the user.
fn why_untrusted(why: &CertificateError, host: &str) -> String {
    match why {
        CertificateError::NotValidForNameContext { presented, .. } if !presented.is_empty() => {
            format!("it was issued for {}, not for {host}", presented.join(", "))
        }
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
            format!("it was not issued for {host}")
        }
        CertificateError::UnknownIssuer => {
            "it is not signed by an authority this system trusts".to_owned()
        }
        CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
            "it has expired".to_owned()
        }
        other => {
            let said = format!("{other:?}");
            // What `openssl req -x509` makes without further options, and so what many
            // a home server shows. The check has no variant of its own for it.
            if said.contains("CaUsedAsEndEntity") {
                "it is marked as the certificate of an authority, not of a server".to_owned()
            } else {
                format!("the check said {said}")
            }
        }
    }
}

fn open(account: &Account, tls: Option<&Tls>) -> Result<Session, Failure> {
    let socket = reach(&account.host, account.port)
        .map_err(|err| Failure::Other(format!("{} cannot be reached: {err}", account.host)))?;
    let over_ipv6 = socket.peer_addr().is_ok_and(|address| address.is_ipv6());
    let mut stream = RustlsFtpStream::connect_with_stream(socket)
        .map_err(other)?
        .passive_stream_builder(data_socket);
    if let Some(tls) = tls {
        // Before the login, so that the password is not sent in the clear.
        let connector = RustlsConnector::from(Arc::clone(&tls.config));
        stream = stream
            .into_secure(connector, &account.host)
            .map_err(|err| {
                let refused = tls.check.refused.lock().map(|mut refused| refused.take());
                match refused {
                    Ok(Some((fingerprint, why))) => Failure::Untrusted {
                        why: why_untrusted(&why, &account.host),
                        fingerprint,
                    },
                    _ => Failure::Unsecured(why_unsecured(err)),
                }
            })?;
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
    let may = |can: fn(&File, PosixPexQuery) -> bool| {
        [
            PosixPexQuery::Owner,
            PosixPexQuery::Group,
            PosixPexQuery::Others,
        ]
        .into_iter()
        .any(|who| can(&file, who))
    };
    // A listing without permissions parses as one where nobody may anything.
    let has_permissions = may(File::can_read) || may(File::can_write) || may(File::can_execute);
    let people = [
        PosixPexQuery::Owner,
        PosixPexQuery::Group,
        PosixPexQuery::Others,
    ];
    let mode = people.into_iter().fold(0, |mode, who| {
        let bit = |can: bool, bit: u32| if can { bit } else { 0 };
        (mode << 3)
            | bit(file.can_read(who), 4)
            | bit(file.can_write(who), 2)
            | bit(file.can_execute(who), 1)
    });
    Some(Entry {
        kind: None,
        name: name.into(),
        is_dir: file.is_directory(),
        is_link: file.is_symlink(),
        size: file.size() as u64,
        executable: file.is_file() && may(File::can_execute),
        // Who the login is among owner, group and others the server does not say. On
        // the hosting this app is for it is the owner.
        protected: has_permissions && !file.can_write(PosixPexQuery::Owner),
        mode: has_permissions.then_some(mode),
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
    /// Logged in when it is first asked for something, as the same user and with the
    /// same certificates trusted.
    fn apart(&self) -> Option<Arc<dyn Backend>> {
        Some(Arc::new(Self {
            account: self.account.clone(),
            tls: self.tls.clone(),
            session: Mutex::new(None),
        }))
    }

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

    /// By `SIZE`, which answers for a file and says 550 where there is none. A server
    /// that does not know the command gives an error, so that what cannot be told is
    /// not taken for "not there".
    fn has_file(&self, path: &Path) -> io::Result<bool> {
        let path = remote(path)?;
        self.with(|session| match session.stream.size(path) {
            Ok(_) => Ok(true),
            Err(FtpError::UnexpectedResponse(response))
                if response.status == Status::FileUnavailable =>
            {
                Ok(false)
            }
            Err(err) => Err(err.into()),
        })
    }

    /// By `SITE CHMOD`, which is no part of FTP proper but what Unix servers know.
    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        let path = remote(path)?;
        self.with(|session| {
            session.stream.site(format!("CHMOD {mode:o} {path}"))?;
            Ok(())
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
    fn a_connection_of_its_own_logs_in_when_it_is_first_used() {
        let server = FakeServer::start();
        fill(&server);
        let ftp = server.connect();
        let apart = ftp.apart().unwrap();
        assert_eq!(server.logins(), 1);
        assert_eq!(apart.label(), ftp.label());

        let root = Path::new("/");
        assert_eq!(
            names(&apart.list(root).unwrap()),
            names(&ftp.list(root).unwrap())
        );
        assert_eq!(server.logins(), 2);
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
    fn a_new_file_does_not_empty_one_the_listing_leaves_out() {
        let server = FakeServer::start();
        std::fs::write(server.root().join(".htaccess"), b"deny from all").unwrap();
        let ftp = server.connect();
        assert!(ftp.list(Path::new("/")).unwrap().is_empty(), "not listed");
        assert!(ftp.has_file(Path::new("/.htaccess")).unwrap());
        assert!(!ftp.has_file(Path::new("/missing")).unwrap());

        let root = crate::fs::Location {
            backend: Arc::new(ftp),
            dir: "/".into(),
        };
        root.make_file(".htaccess".as_ref()).unwrap();
        root.make_file("new.txt".as_ref()).unwrap();
        let on_disk = |name: &str| std::fs::read(server.root().join(name)).unwrap();
        assert_eq!(on_disk(".htaccess"), b"deny from all");
        assert_eq!(on_disk("new.txt"), b"");
    }

    #[test]
    fn permissions_are_read_from_the_listing_and_set_by_site_chmod() {
        use std::os::unix::fs::PermissionsExt;
        let server = FakeServer::start();
        let on_disk = server.root().join("run me.sh");
        std::fs::write(&on_disk, b"#!/bin/sh").unwrap();
        std::fs::set_permissions(&on_disk, std::fs::Permissions::from_mode(0o640)).unwrap();
        let ftp = server.connect();
        let mode = |ftp: &Ftp| ftp.list(Path::new("/")).unwrap()[0].mode;
        assert_eq!(mode(&ftp), Some(0o640));

        ftp.set_mode(Path::new("/run me.sh"), 0o755).unwrap();
        assert_eq!(mode(&ftp), Some(0o755));
        assert!(ftp.list(Path::new("/")).unwrap()[0].executable);
        assert!(ftp.set_mode(Path::new("/missing"), 0o644).is_err());
    }

    #[test]
    fn a_wrong_password_and_a_server_without_tls_are_told_apart() {
        let server = FakeServer::start();
        let mut account = server.account();
        let unsecured = Ftp::connect(account.clone(), Security::Tls(Vec::new())).unwrap_err();
        assert!(matches!(unsecured, Failure::Unsecured(_)), "{unsecured}");

        account.password = "wrong".to_owned();
        let refused = Ftp::connect(account, Security::Plain).unwrap_err();
        assert_eq!(refused, Failure::Other("530 Login incorrect".to_owned()));
    }

    #[test]
    fn a_certificate_nobody_vouches_for_is_taken_once_it_is_trusted() {
        let server = FakeServer::start_with_tls();
        fs::write(server.root().join("notes.txt"), b"over tls").unwrap();

        let refused = Ftp::connect(server.account(), Security::Tls(Vec::new())).unwrap_err();
        let Failure::Untrusted { why, fingerprint } = refused else {
            panic!("{refused:?} is not about the certificate");
        };
        assert_eq!(why, "it is not signed by an authority this system trusts");
        assert_eq!(server.logins(), 0, "the password was not sent");

        let other: Fingerprint = "0".repeat(64).parse().unwrap();
        let still = Ftp::connect(server.account(), Security::Tls(vec![other]));
        assert!(matches!(still, Err(Failure::Untrusted { .. })));

        let (ftp, _) = Ftp::connect(server.account(), Security::Tls(vec![fingerprint])).unwrap();
        assert_eq!(ftp.caution(), None);
        assert_eq!(
            names(&ftp.list(Path::new("/")).unwrap()),
            [("notes.txt".to_owned(), false)]
        );
        let mut down = Vec::new();
        ftp.read(Path::new("/notes.txt"), &mut down, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(down, b"over tls");
        ftp.write(Path::new("/up.txt"), &mut &b"sent"[..], &mut |_| Ok(()))
            .unwrap();
        assert_eq!(fs::read(server.root().join("up.txt")).unwrap(), b"sent");
    }

    #[test]
    fn a_fingerprint_reads_back_as_it_is_written() {
        let text =
            "3f9a 01bc 3f9a 01bc 3f9a 01bc 3f9a 01bc 3f9a 01bc 3f9a 01bc 3f9a 01bc 3f9a 01bc";
        let fingerprint: Fingerprint = text.parse().unwrap();
        assert_eq!(fingerprint.to_string(), text);
        assert_eq!(text.replace(' ', ":").parse(), Ok(fingerprint));
        assert!("3f9a".parse::<Fingerprint>().is_err());
        assert!("z".repeat(64).parse::<Fingerprint>().is_err());
    }

    #[test]
    fn why_a_certificate_failed_is_said_in_plain_words() {
        let for_other_names = CertificateError::NotValidForNameContext {
            expected: ServerName::try_from("ftp.example.org").unwrap(),
            presented: vec!["*.hosting.example".to_owned()],
        };
        assert_eq!(
            why_untrusted(&for_other_names, "ftp.example.org"),
            "it was issued for *.hosting.example, not for ftp.example.org"
        );
        assert_eq!(
            why_untrusted(&CertificateError::Expired, "x"),
            "it has expired"
        );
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
        let (ftp, start) = Ftp::connect(account, Security::Tls(Vec::new())).unwrap();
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
