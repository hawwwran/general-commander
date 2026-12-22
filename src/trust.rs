//! The certificates the user accepted for servers whose certificate fails the check:
//! `general-commander/trusted-certificates` in the config directory, a line per server.
//! The host keys accepted for SSH servers are kept the same way, in
//! `trusted-host-keys`.
//!
//! ```text
//! ftp.example.org:21 3f9a 01bc ...
//! ```

use std::fs;
use std::io;
use std::path::PathBuf;

use crate::config;
use crate::fs::ftp::Fingerprint;

/// Where the lines are kept; nowhere, for a run that is to leave nothing behind.
pub struct Trust(Option<PathBuf>);

impl Trust {
    pub fn of_user() -> Self {
        Self(config::dir().map(|dir| dir.join("trusted-certificates")))
    }

    pub fn of_user_host_keys() -> Self {
        Self(config::dir().map(|dir| dir.join("trusted-host-keys")))
    }

    pub fn nowhere() -> Self {
        Self(None)
    }

    #[cfg(test)]
    pub fn at(file: PathBuf) -> Self {
        Self(Some(file))
    }

    pub fn trusted(&self, host: &str, port: u16) -> Vec<Fingerprint> {
        let server = server(host, port);
        self.lines()
            .iter()
            .filter_map(|line| line.split_once(' '))
            .filter(|(named, _)| *named == server)
            .filter_map(|(_, fingerprint)| fingerprint.parse().ok())
            .collect()
    }

    /// From now on this is the certificate of the server, in place of any trusted for
    /// it before.
    pub fn trust(&self, host: &str, port: u16, fingerprint: Fingerprint) -> io::Result<()> {
        let Some(file) = &self.0 else {
            return Ok(());
        };
        let server = server(host, port);
        let mut lines = self.lines();
        lines.retain(|line| {
            line.split_once(' ')
                .is_none_or(|(named, _)| named != server)
        });
        lines.push(format!("{server} {fingerprint}"));
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(file, lines.join("\n") + "\n")
    }

    fn lines(&self) -> Vec<String> {
        let text = self
            .0
            .as_ref()
            .and_then(|file| fs::read_to_string(file).ok());
        text.unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn server(host: &str, port: u16) -> String {
    format!("{}:{port}", host.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    fn fingerprint(digit: char) -> Fingerprint {
        digit.to_string().repeat(64).parse().unwrap()
    }

    #[test]
    fn a_trusted_certificate_is_kept_for_its_server_and_replaced_by_the_next() {
        let dir = TestDir::new();
        let trust = Trust::at(dir.path().join("config/trusted-certificates"));
        assert!(trust.trusted("ftp.example.org", 21).is_empty());

        trust
            .trust("FTP.example.org", 21, fingerprint('a'))
            .unwrap();
        trust
            .trust("ftp.example.org", 2121, fingerprint('b'))
            .unwrap();
        assert_eq!(trust.trusted("ftp.example.org", 21), [fingerprint('a')]);
        assert_eq!(trust.trusted("ftp.example.org", 2121), [fingerprint('b')]);
        assert!(trust.trusted("other.example.org", 21).is_empty());

        trust
            .trust("ftp.example.org", 21, fingerprint('c'))
            .unwrap();
        assert_eq!(trust.trusted("ftp.example.org", 21), [fingerprint('c')]);
        assert_eq!(trust.trusted("ftp.example.org", 2121), [fingerprint('b')]);
    }

    #[test]
    fn nowhere_keeps_nothing() {
        let trust = Trust::nowhere();
        trust
            .trust("ftp.example.org", 21, fingerprint('a'))
            .unwrap();
        assert!(trust.trusted("ftp.example.org", 21).is_empty());
    }
}
