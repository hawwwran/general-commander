//! From what the user typed to a pane on a server: the address is taken apart, and
//! `.netrc` fills in the login the address leaves out. `sftp://` goes over SSH, anything
//! else is FTP.

use std::path::PathBuf;
use std::sync::Arc;

use crate::fs::ftp::{self, ANONYMOUS, Account, Failure, Ftp, Security};
use crate::fs::sftp::{self, Means, Sftp};
use crate::fs::{Backend, Location};
use crate::netrc::Netrc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Ftp,
    Sftp,
}

impl Protocol {
    fn default_port(self) -> u16 {
        match self {
            Self::Ftp => ftp::DEFAULT_PORT,
            Self::Sftp => sftp::DEFAULT_PORT,
        }
    }
}

/// What to log in with and where to go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub protocol: Protocol,
    pub account: Account,
    /// The directory of the address, when it names one.
    dir: Option<PathBuf>,
    /// Nothing gave the password: the user is to be asked.
    pub needs_password: bool,
}

/// `typed` is `host`, `user@host`, `host:port`, or an `ftp://` or `sftp://` address with
/// any of them. `me` is the user's name on this machine, which SSH logs in with when
/// nothing names another.
pub fn plan(typed: &str, netrc: &Netrc, me: Option<&str>) -> Result<Plan, &'static str> {
    let target = Target::parse(typed)?;
    let known = netrc.login(&target.host, target.user.as_deref());
    let fallback = match target.protocol {
        Protocol::Ftp => Some(ANONYMOUS),
        Protocol::Sftp => me,
    };
    let user = target
        .user
        .or_else(|| known.and_then(|login| login.user.clone()))
        .or_else(|| fallback.map(str::to_owned))
        .ok_or("Give the user, as sftp://user@host")?;
    // The password of another user of the machine is not this one's.
    let password = known
        .filter(|login| login.user.as_deref().is_none_or(|named| named == user))
        .and_then(|login| login.password.clone())
        .or_else(|| (user == ANONYMOUS).then(|| ANONYMOUS.to_owned()));
    Ok(Plan {
        protocol: target.protocol,
        // Over SSH the keys are tried first, and the password is asked for only when
        // the server wants one.
        needs_password: password.is_none() && target.protocol == Protocol::Ftp,
        account: Account {
            host: target.host,
            port: target.port,
            user,
            password: password.unwrap_or_default(),
        },
        dir: target.dir,
    })
}

/// Logs in off the UI thread and gives the directory the pane starts in. `means` are
/// the user's SSH files, for an `sftp://` address.
pub async fn open(plan: Plan, security: Security, means: Means) -> Result<Location, Failure> {
    let connecting = tokio::task::spawn_blocking(move || {
        let (backend, start): (Arc<dyn Backend>, PathBuf) = match (plan.protocol, security) {
            (Protocol::Ftp, security) => {
                let (ftp, start) = Ftp::connect(plan.account, security)?;
                (Arc::new(ftp), start)
            }
            (Protocol::Sftp, Security::Tls(accepted)) => {
                let (sftp, start) = Sftp::connect(plan.account, &accepted, means)?;
                (Arc::new(sftp), start)
            }
            (Protocol::Sftp, Security::Plain) => {
                return Err(Failure::Other("SSH is never unencrypted".to_owned()));
            }
        };
        Ok(Location {
            backend,
            dir: plan.dir.unwrap_or(start),
        })
    });
    match connecting.await {
        Ok(opened) => opened,
        Err(err) => Err(Failure::Other(err.to_string())),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Target {
    protocol: Protocol,
    user: Option<String>,
    host: String,
    port: u16,
    dir: Option<PathBuf>,
}

impl Target {
    fn parse(typed: &str) -> Result<Self, &'static str> {
        let typed = typed.trim();
        let (protocol, rest) = match typed.split_once("://") {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("ftp") => (Protocol::Ftp, rest),
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("sftp") => (Protocol::Sftp, rest),
            Some(_) => return Err("Only ftp:// and sftp:// addresses can be opened"),
            None => (Protocol::Ftp, typed),
        };
        let (authority, dir) = match rest.find('/') {
            Some(at) => (&rest[..at], Some(&rest[at..])),
            None => (rest, None),
        };
        let (user, address) = match authority.rsplit_once('@') {
            Some((user, address)) => (Some(user), address),
            None => (None, authority),
        };
        if user.is_some_and(|user| user.is_empty() || user.contains(':')) {
            return Err("Give the user without a password, as user@host");
        }
        let (host, port) = match address.strip_prefix('[') {
            // An IPv6 address has colons of its own and stands in brackets.
            Some(bracketed) => match bracketed.split_once(']') {
                Some((host, "")) => (host, None),
                Some((host, after)) => (host, after.strip_prefix(':').or(Some(""))),
                None => return Err("The address has an opening bracket and no closing one"),
            },
            None => match address.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (address, None),
            },
        };
        let port = match port {
            Some(port) => port.parse().map_err(|_| "The port is not a number")?,
            None => protocol.default_port(),
        };
        if host.is_empty() || host.chars().any(char::is_whitespace) {
            return Err("A server is needed, as ftp.example.org");
        }
        Ok(Self {
            protocol,
            user: user.map(str::to_owned),
            host: host.to_owned(),
            port,
            dir: dir.filter(|dir| *dir != "/").map(PathBuf::from),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::ftp::fake::FakeServer;

    fn target(user: Option<&str>, host: &str, port: u16, dir: Option<&str>) -> Target {
        Target {
            protocol: Protocol::Ftp,
            user: user.map(str::to_owned),
            host: host.to_owned(),
            port,
            dir: dir.map(PathBuf::from),
        }
    }

    #[test]
    fn an_address_is_taken_apart() {
        let parsed = |typed| Target::parse(typed).unwrap();
        assert_eq!(
            parsed(" ftp.example.org "),
            target(None, "ftp.example.org", 21, None)
        );
        assert_eq!(
            parsed("alice@ftp.example.org:2121"),
            target(Some("alice"), "ftp.example.org", 2121, None)
        );
        assert_eq!(
            parsed("FTP://alice@ftp.example.org/pub/photos"),
            target(Some("alice"), "ftp.example.org", 21, Some("/pub/photos"))
        );
        assert_eq!(
            parsed("ftp://ftp.example.org/"),
            target(None, "ftp.example.org", 21, None)
        );
        assert_eq!(parsed("[::1]:2121"), target(None, "::1", 2121, None));
        assert_eq!(parsed("[::1]"), target(None, "::1", 21, None));
    }

    #[test]
    fn an_address_that_cannot_be_is_refused() {
        for typed in [
            "",
            "http://ftp.example.org",
            "alice:secret@ftp.example.org",
            "@ftp.example.org",
            "ftp.example.org:ftp",
            "ftp.example.org:99999",
            "[::1",
            "[::1]21",
            "two words",
        ] {
            assert!(Target::parse(typed).is_err(), "{typed:?} was taken");
        }
    }

    #[test]
    fn netrc_gives_the_login_the_address_leaves_out() {
        let netrc = Netrc::parse(
            "machine ftp.example.org login alice password one\n\
             machine open.example.org login carol\n",
        );
        let known = plan("ftp.example.org", &netrc, None).unwrap();
        assert_eq!(
            (known.account.user.as_str(), known.account.password.as_str()),
            ("alice", "one")
        );
        assert!(!known.needs_password);

        let other_user = plan("bob@ftp.example.org", &netrc, None).unwrap();
        assert_eq!(other_user.account.user, "bob");
        assert!(other_user.needs_password && other_user.account.password.is_empty());

        assert!(
            plan("open.example.org", &netrc, None)
                .unwrap()
                .needs_password
        );

        let stranger = plan("else.example.org", &netrc, None).unwrap();
        assert_eq!(stranger.account.user, ANONYMOUS);
        assert!(!stranger.needs_password);
    }

    #[test]
    fn each_user_of_a_machine_gets_their_own_password() {
        let netrc = Netrc::parse(
            "machine ftp.example.org login alice password one\n\
             machine ftp.example.org login bob password two\n",
        );
        let second = plan("bob@ftp.example.org", &netrc, None).unwrap();
        assert_eq!(
            (
                second.account.user.as_str(),
                second.account.password.as_str()
            ),
            ("bob", "two")
        );
        assert!(!second.needs_password);
    }

    #[test]
    fn a_login_gives_the_directory_the_pane_starts_in() {
        let server = FakeServer::start();
        std::fs::create_dir(server.root().join("pub")).unwrap();
        let port = server.account().port;
        let netrc = Netrc::parse("machine 127.0.0.1 login user password secret\n");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        let planned = plan(&format!("127.0.0.1:{port}"), &netrc, None).unwrap();
        let encrypted = runtime.block_on(open(
            planned.clone(),
            Security::Tls(Vec::new()),
            Means::default(),
        ));
        assert!(
            matches!(encrypted, Err(Failure::Unsecured(_))),
            "{encrypted:?}"
        );
        let plain = runtime
            .block_on(open(planned, Security::Plain, Means::default()))
            .unwrap();
        assert_eq!(plain.title(), format!("ftp://user@127.0.0.1:{port}/"));
        assert!(!plain.is_local());

        let planned = plan(&format!("ftp://127.0.0.1:{port}/pub"), &netrc, None).unwrap();
        let named = runtime
            .block_on(open(planned, Security::Plain, Means::default()))
            .unwrap();
        assert_eq!(named.dir, PathBuf::from("/pub"));
    }

    #[test]
    fn an_sftp_address_goes_over_ssh_with_the_users_own_name_and_no_password_asked() {
        let parsed = Target::parse("SFTP://alice@files.example.org/srv/www").unwrap();
        assert_eq!(parsed.protocol, Protocol::Sftp);
        assert_eq!(
            (parsed.host.as_str(), parsed.port),
            ("files.example.org", 22)
        );
        assert_eq!(parsed.dir, Some(PathBuf::from("/srv/www")));
        assert_eq!(Target::parse("sftp://[::1]:2222").unwrap().port, 2222);

        let netrc = Netrc::parse("machine known.example.org login carol password three\n");
        let own = plan("sftp://files.example.org", &netrc, Some("me")).unwrap();
        assert_eq!(own.protocol, Protocol::Sftp);
        assert_eq!(own.account.user, "me");
        assert!(own.account.password.is_empty() && !own.needs_password);

        let known = plan("sftp://known.example.org", &netrc, Some("me")).unwrap();
        assert_eq!(
            (known.account.user.as_str(), known.account.password.as_str()),
            ("carol", "three")
        );
        // Another user's password is not sent for this one.
        let other = plan("sftp://dave@known.example.org", &netrc, Some("me")).unwrap();
        assert!(other.account.password.is_empty());

        assert!(plan("sftp://files.example.org", &netrc, None).is_err());
        assert_eq!(
            plan("files.example.org", &netrc, None).unwrap().protocol,
            Protocol::Ftp
        );
    }

    #[test]
    fn the_default_entry_of_netrc_is_for_the_machines_it_does_not_name() {
        let netrc = Netrc::parse("default login guest password visitor\n");
        let planned = plan("ftp.example.org:2121", &netrc, None).unwrap();
        assert_eq!(
            planned.account,
            Account {
                host: "ftp.example.org".to_owned(),
                port: 2121,
                user: "guest".to_owned(),
                password: "visitor".to_owned(),
            }
        );
    }
}
