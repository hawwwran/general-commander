//! What the window showed when the app was last used, to show it again: the folders of
//! the tabs of each side, and whether hidden entries were left out (`hidden no`). Kept
//! in `general-commander/session` in the user's state
//! directory, a line each:
//!
//! ```text
//! active right
//! hidden no
//! left tab /home/user
//! left shown /home/user/docs
//! right shown /srv
//! ```
//!
//! A tab on a server is kept as the local folder it came from: the app does not log in
//! anywhere on its own when it starts.

use std::fs;
use std::path::PathBuf;

/// The tabs of one side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tabs {
    pub dirs: Vec<PathBuf>,
    /// Which of `dirs` is the tab shown.
    pub shown: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Left, then right.
    pub sides: [Tabs; 2],
    /// The side the keys go to: 0 for left.
    pub active: usize,
    pub show_hidden: bool,
}

const SIDES: [&str; 2] = ["left", "right"];

impl Session {
    /// None for a text that gives either side no tab.
    fn parse(text: &str) -> Option<Self> {
        let mut sides = [const { Vec::new() }; 2];
        let mut shown = [0; 2];
        let mut active = 0;
        let mut show_hidden = true;
        for line in text.lines() {
            let Some((word, rest)) = line.split_once(' ') else {
                continue;
            };
            if word == "active" {
                active = SIDES.iter().position(|side| *side == rest).unwrap_or(0);
            } else if word == "hidden" {
                show_hidden = rest != "no";
            } else if let Some(side) = SIDES.iter().position(|side| *side == word)
                && let Some((kind, dir)) = rest.split_once(' ')
                && !dir.is_empty()
            {
                if kind == "shown" {
                    shown[side] = sides[side].len();
                }
                sides[side].push(PathBuf::from(dir));
            }
        }
        let [left, right] = sides;
        if left.is_empty() || right.is_empty() {
            return None;
        }
        let tabs = |dirs, shown| Tabs { dirs, shown };
        Some(Self {
            sides: [tabs(left, shown[0]), tabs(right, shown[1])],
            active,
            show_hidden,
        })
    }

    /// A folder whose path cannot stand on a line of text is left out; the tab shown
    /// is then the nearest one before it.
    fn to_text(&self) -> String {
        let mut text = format!("active {}\n", SIDES[self.active.min(1)]);
        if !self.show_hidden {
            text.push_str("hidden no\n");
        }
        for (side, tabs) in SIDES.iter().zip(&self.sides) {
            let fits = |dir: &&PathBuf| dir.to_str().is_some_and(|dir| !dir.contains('\n'));
            let shown = tabs.dirs.iter().take(tabs.shown).filter(fits).count();
            for (index, dir) in tabs.dirs.iter().filter(fits).enumerate() {
                let kind = if index == shown { "shown" } else { "tab" };
                text.push_str(&format!("{side} {kind} {}\n", dir.display()));
            }
        }
        text
    }

    /// With each folder that is gone replaced by the nearest one above it that is
    /// still there.
    fn on_this_disk(mut self) -> Self {
        for dir in self.sides.iter_mut().flat_map(|tabs| &mut tabs.dirs) {
            if let Some(there) = dir.ancestors().find(|dir| dir.is_dir()) {
                *dir = there.to_owned();
            }
        }
        self
    }
}

/// Where the session is kept; nowhere, for a run that is to leave nothing behind.
pub struct Store {
    file: Option<PathBuf>,
    /// What the file holds, so that it is written only when something changed.
    kept: Option<Session>,
}

impl Store {
    pub fn of_user() -> Self {
        let state = match std::env::var_os("XDG_STATE_HOME").filter(|dir| !dir.is_empty()) {
            Some(dir) => Some(PathBuf::from(dir)),
            None => std::env::home_dir().map(|home| home.join(".local/state")),
        };
        Self::at(state.map(|dir| dir.join("general-commander/session")))
    }

    pub fn nowhere() -> Self {
        Self::at(None)
    }

    pub fn at(file: Option<PathBuf>) -> Self {
        Self { file, kept: None }
    }

    /// The session of the last run, if one was kept.
    pub fn last(&self) -> Option<Session> {
        let text = fs::read_to_string(self.file.as_ref()?).ok()?;
        Session::parse(&text).map(Session::on_this_disk)
    }

    /// Writes the session if it is not the one kept. A session that cannot be written
    /// is not worth a word to the user: the app starts as a new one next time.
    pub fn keep(&mut self, session: Session) {
        if self.kept.as_ref() == Some(&session) {
            return;
        }
        if let Some(file) = &self.file {
            // Written beside and moved over, so that the file is never half a session.
            let beside = file.with_extension("new");
            let _ = file
                .parent()
                .map_or(Ok(()), fs::create_dir_all)
                .and_then(|()| fs::write(&beside, session.to_text()))
                .and_then(|()| fs::rename(&beside, file));
        }
        self.kept = Some(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    fn tabs(dirs: &[&str], shown: usize) -> Tabs {
        Tabs {
            dirs: dirs.iter().map(PathBuf::from).collect(),
            shown,
        }
    }

    #[test]
    fn a_session_is_read_as_it_was_written() {
        let session = Session {
            sides: [
                tabs(&["/home/user", "/home/user/with space", "/srv"], 1),
                tabs(&["/"], 0),
            ],
            active: 1,
            show_hidden: false,
        };
        assert_eq!(Session::parse(&session.to_text()), Some(session));
    }

    #[test]
    fn a_text_without_a_tab_for_each_side_is_no_session() {
        assert_eq!(Session::parse(""), None);
        assert_eq!(Session::parse("left shown /home/user\nnonsense\n"), None);
        assert_eq!(Session::parse("left shown \nright shown /srv\n"), None);
    }

    #[test]
    fn a_path_with_a_line_break_is_left_out() {
        let session = Session {
            sides: [tabs(&["/a", "/b\nc", "/d"], 2), tabs(&["/e"], 0)],
            active: 0,
            show_hidden: true,
        };
        let read = Session::parse(&session.to_text()).unwrap();
        assert_eq!(read.sides[0], tabs(&["/a", "/d"], 1));
    }

    #[test]
    fn a_folder_that_is_gone_gives_the_nearest_one_above_it() {
        let dir = TestDir::new();
        let file = dir.path().join("state/session");
        let mut store = Store::at(Some(file.clone()));
        assert_eq!(store.last(), None);

        let gone = dir.path().join("gone/deeper");
        let here = dir.path().to_str().unwrap();
        store.keep(Session {
            sides: [tabs(&[gone.to_str().unwrap()], 0), tabs(&[here], 0)],
            active: 0,
            show_hidden: true,
        });
        let last = Store::at(Some(file)).last().unwrap();
        assert_eq!(last.sides[0], tabs(&[here], 0));
    }
}
