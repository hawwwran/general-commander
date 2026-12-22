//! The user's settings: `general-commander/config` in the config directory, lines of
//! `key = value`. A file that is not there means the defaults.
//!
//! ```text
//! # The editor F4 starts, with the file as its last argument.
//! editor = code --wait
//! ```

use std::fs;
use std::path::PathBuf;

pub fn value(key: &str) -> Option<String> {
    let text = fs::read_to_string(path()?).ok()?;
    parse(&text, key)
}

/// The directory of the app's files in the user's config directory.
pub fn dir() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => std::env::home_dir()?.join(".config"),
    };
    Some(base.join("general-commander"))
}

fn path() -> Option<PathBuf> {
    Some(dir()?.join("config"))
}

/// The last line that sets `key`, without quotes around the value. None for a key that
/// is not set, or set to nothing.
fn parse(text: &str, key: &str) -> Option<String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(name, _)| name.trim() == key)
        .map(|(_, value)| value.trim().trim_matches('"').trim().to_owned())
        .next_back()
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_read_from_its_line() {
        let text = "# comment\neditor = code --wait\nother=1\n";
        assert_eq!(parse(text, "editor").as_deref(), Some("code --wait"));
        assert_eq!(parse(text, "other").as_deref(), Some("1"));
        assert_eq!(parse(text, "missing"), None);
    }

    #[test]
    fn quotes_go_and_the_last_line_wins() {
        let text = "editor = \"gedit\"\neditor = \"kate -n\"\n";
        assert_eq!(parse(text, "editor").as_deref(), Some("kate -n"));
        assert_eq!(parse("editor =\n", "editor"), None);
        assert_eq!(parse("# editor = vim\n", "editor"), None);
    }
}
