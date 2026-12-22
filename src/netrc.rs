//! The user's `~/.netrc`: which login goes with which machine. The format is the one
//! `ftp` and `curl` read:
//!
//! ```text
//! machine ftp.example.org login alice password "with space"
//! default login anonymous password guest
//! ```
//!
//! Passwords are in here, so nothing of this module is `Debug`.

use std::fs;
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::str::Chars;

#[derive(Default, Clone, PartialEq, Eq)]
pub struct Login {
    pub user: Option<String>,
    pub password: Option<String>,
}

#[derive(Default)]
pub struct Netrc {
    machines: Vec<(String, Login)>,
    /// The `default` entry: the login for a machine that has none of its own.
    default: Option<Login>,
}

impl Netrc {
    /// Where the user's file is: `$NETRC`, else `~/.netrc`.
    pub fn path() -> Option<PathBuf> {
        std::env::var_os("NETRC")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(std::env::home_dir()?.join(".netrc")))
    }

    /// A file that is not there, or cannot be read, is an empty one.
    pub fn read(path: &Path) -> Self {
        fs::read_to_string(path)
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn parse(text: &str) -> Self {
        let mut netrc = Self::default();
        let mut tokens = Tokens(text.chars().peekable());
        // The entry the next `login` and `password` belong to.
        let mut current: Option<Login> = None;
        let mut machine: Option<String> = None;
        while let Some(keyword) = tokens.next(true) {
            match keyword.as_str() {
                "machine" => {
                    netrc.add(machine.take(), current.take());
                    machine = tokens.next(false);
                    current = machine.is_some().then(Login::default);
                }
                "default" => {
                    netrc.add(machine.take(), current.take());
                    current = Some(Login::default());
                }
                "login" => {
                    let user = tokens.next(false);
                    if let Some(login) = &mut current {
                        login.user = user;
                    }
                }
                "password" => {
                    let password = tokens.next(false);
                    if let Some(login) = &mut current {
                        login.password = password;
                    }
                }
                "account" | "port" => {
                    tokens.next(false);
                }
                "macdef" => tokens.skip_macro(),
                _ => {}
            }
        }
        netrc.add(machine, current);
        netrc
    }

    fn add(&mut self, machine: Option<String>, login: Option<Login>) {
        match (machine, login) {
            (Some(machine), Some(login)) => self.machines.push((machine, login)),
            (None, Some(login)) => self.default = Some(login),
            _ => {}
        }
    }

    /// The entries of machines, each with its user if it names one, in the order of
    /// the file. A machine may have several, one for each user.
    pub fn logins(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.machines
            .iter()
            .map(|(machine, login)| (machine.as_str(), login.user.as_deref()))
    }

    /// The machine's entry for `user`; without one, or without a user asked for, the
    /// machine's first entry, else the `default` one.
    pub fn login(&self, machine: &str, user: Option<&str>) -> Option<&Login> {
        let of_machine = || {
            self.machines
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case(machine))
                .map(|(_, login)| login)
        };
        user.and_then(|user| of_machine().find(|login| login.user.as_deref() == Some(user)))
            .or_else(|| of_machine().next())
            .or(self.default.as_ref())
    }
}

struct Tokens<'a>(Peekable<Chars<'a>>);

impl Tokens<'_> {
    /// The next word. In quotes it may hold spaces, and a backslash takes the character
    /// after it as it is. Where a keyword is expected, `#` starts a comment that runs to
    /// the end of the line; a password may well start with one.
    fn next(&mut self, keyword: bool) -> Option<String> {
        loop {
            while self.0.next_if(|next| next.is_whitespace()).is_some() {}
            if keyword && self.0.peek() == Some(&'#') {
                while self.0.next_if(|next| *next != '\n').is_some() {}
            } else {
                break;
            }
        }
        self.0.peek()?;
        let mut token = String::new();
        let quoted = self.0.next_if_eq(&'"').is_some();
        while let Some(next) = self.0.next() {
            match next {
                '\\' => token.extend(self.0.next()),
                '"' if quoted => break,
                next if next.is_whitespace() && !quoted => break,
                next => token.push(next),
            }
        }
        Some(token)
    }

    /// A macro is its name and the lines up to the first empty one.
    fn skip_macro(&mut self) {
        let mut line_is_empty = false;
        for next in self.0.by_ref() {
            match next {
                '\n' if line_is_empty => return,
                '\n' => line_is_empty = true,
                '\r' => {}
                _ => line_is_empty = false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(user: &str, password: &str) -> Login {
        Login {
            user: Some(user.to_owned()),
            password: Some(password.to_owned()),
        }
    }

    #[test]
    fn machines_have_their_logins() {
        let netrc = Netrc::parse(
            "machine ftp.example.org login alice password s3cret\n\
             machine files.example.org\n  login bob\n  password hunter2\n",
        );
        assert_eq!(
            netrc
                .logins()
                .map(|(machine, _)| machine)
                .collect::<Vec<_>>(),
            ["ftp.example.org", "files.example.org"]
        );
        assert!(netrc.login("FTP.example.org", None) == Some(&login("alice", "s3cret")));
        assert!(netrc.login("files.example.org", None) == Some(&login("bob", "hunter2")));
        assert!(netrc.login("other.example.org", None).is_none());
    }

    #[test]
    fn the_default_entry_is_for_every_other_machine() {
        let netrc = Netrc::parse(
            "machine ftp.example.org login alice password one\n\
             default login anonymous password guest\n",
        );
        assert!(netrc.login("other.example.org", None) == Some(&login("anonymous", "guest")));
        assert!(netrc.login("ftp.example.org", None) == Some(&login("alice", "one")));
        assert_eq!(netrc.logins().count(), 1);
    }

    #[test]
    fn quotes_escapes_and_comments_are_read() {
        let netrc = Netrc::parse(
            "# my servers\n\
             machine a.example.org login \"first last\" password \"with \\\"quote\\\" in\"\n\
             machine b.example.org login bob password #hash\\ and\\ space # not a comment\n\
             machine c.example.org login carol # no password here\n",
        );
        assert!(
            netrc.login("a.example.org", None) == Some(&login("first last", "with \"quote\" in"))
        );
        assert!(netrc.login("b.example.org", None) == Some(&login("bob", "#hash and space")));
        let carol = netrc.login("c.example.org", None).unwrap();
        assert!(carol.user.as_deref() == Some("carol") && carol.password.is_none());
    }

    #[test]
    fn a_macro_and_an_account_are_passed_over() {
        let netrc = Netrc::parse(
            "machine a.example.org login alice account billing password one\n\
             macdef init\ncd /pub\nmachine not.a.machine login x\n\n\
             machine b.example.org login bob password two\n",
        );
        assert_eq!(
            netrc
                .logins()
                .map(|(machine, _)| machine)
                .collect::<Vec<_>>(),
            ["a.example.org", "b.example.org"]
        );
        assert!(netrc.login("a.example.org", None) == Some(&login("alice", "one")));
    }

    #[test]
    fn a_machine_has_an_entry_for_each_of_its_users() {
        let netrc = Netrc::parse(
            "machine ftp.example.org login alice password one\n\
             machine ftp.example.org login bob password two\n\
             machine files.example.org\n",
        );
        assert_eq!(
            netrc.logins().collect::<Vec<_>>(),
            [
                ("ftp.example.org", Some("alice")),
                ("ftp.example.org", Some("bob")),
                ("files.example.org", None),
            ]
        );
        assert!(netrc.login("ftp.example.org", Some("bob")) == Some(&login("bob", "two")));
        assert!(netrc.login("ftp.example.org", None) == Some(&login("alice", "one")));
        assert!(netrc.login("ftp.example.org", Some("carol")) == Some(&login("alice", "one")));
    }

    #[test]
    fn nothing_and_nonsense_give_no_machines() {
        assert_eq!(Netrc::parse("").logins().count(), 0);
        assert_eq!(
            Netrc::parse("login alice password x machine")
                .logins()
                .count(),
            0
        );
    }
}
