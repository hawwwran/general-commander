//! Alt+F7: looking for files below a folder, by name and by text inside, and the box
//! over the window that asks what to look for and lists what was found.
//!
//! The search runs off the UI thread and puts its hits where the box reads them, so the
//! list grows while the search goes on. Text inside is looked for in files on the local
//! disk only: on a server it would mean downloading every file.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use iced::alignment::Vertical;
use iced::keyboard::{Key, key::Named};
use iced::widget::{button, column, container, row, scrollable, space, text, text_input};
use iced::{Element, Length, Task};

use crate::fs::{self, Location};
use crate::theme;
use crate::ui::{here, plain};

const NAME: &str = "find-name";
const LIST: &str = "find-hits";
/// The height of a hit in the list, and the room between two.
const HIT_HEIGHT: f32 = 28.0;
const HIT_GAP: f32 = 3.0;
const WIDTH: f32 = 640.0;
const LIST_HEIGHT: f32 = 230.0;
/// More hits than this are of no use in a list, and the search stops there.
const MOST_HITS: usize = 2000;
/// How much of a file is read at a time when text is looked for in it.
const PIECE: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub enum Message {
    Name(String),
    Text(String),
    /// Enter in a field, or the button: starts the search, or goes to the hit that is
    /// picked when the search for what the fields hold is through.
    Submitted,
    Stop,
    /// The search with that number is through.
    Ended(u64, Result<(), String>),
    Picked(usize),
    Close,
}

pub enum Action {
    None,
    Run(Task<Message>),
    Close,
    /// Show that folder with the cursor on that name.
    Go(Location, OsString),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub dir: PathBuf,
    pub name: OsString,
}

#[derive(Debug, Default)]
struct Found {
    hits: Vec<Hit>,
    folders: u64,
}

/// What a running search and the box that shows it share.
#[derive(Debug, Default)]
pub struct Search {
    stopped: AtomicBool,
    found: Mutex<Found>,
}

/// What to look for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// Lower case. With `*` or `?` it is matched against the whole name, without them
    /// it is a part of the name. Empty: every name.
    name: String,
    /// Lower case. Empty: the content is not looked at.
    text: String,
}

impl Wanted {
    pub fn new(name: &str, text: &str) -> Self {
        Self {
            name: name.trim().to_lowercase(),
            text: text.to_lowercase(),
        }
    }

    fn fits_name(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        if self.name.contains(['*', '?']) {
            glob(self.name.as_bytes(), name.as_bytes())
        } else {
            name.contains(&self.name)
        }
    }
}

/// `*` stands for any run of bytes and `?` for one.
fn glob(pattern: &[u8], name: &[u8]) -> bool {
    let (mut at, mut seen) = (0, 0);
    // Where the last `*` was, and how much of the name it had taken when it was tried.
    let mut star: Option<(usize, usize)> = None;
    while seen < name.len() {
        match pattern.get(at) {
            Some(b'*') => {
                star = Some((at, seen));
                at += 1;
            }
            Some(&byte) if byte == b'?' || byte == name[seen] => {
                at += 1;
                seen += 1;
            }
            _ => match star {
                Some((star_at, taken)) => {
                    star = Some((star_at, taken + 1));
                    at = star_at + 1;
                    seen = taken + 1;
                }
                None => return false,
            },
        }
    }
    pattern[at..].iter().all(|byte| *byte == b'*')
}

/// Whether the file has `needle` in it, whatever the case of ASCII letters. `needle`
/// is lower case and not empty.
fn has_text(path: &Path, needle: &[u8], search: &Search) -> io::Result<bool> {
    // Opening a pipe waits for a writer, and a device may never end.
    if !std::fs::metadata(path)?.is_file() {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let keep = needle.len() - 1;
    let mut held = Vec::with_capacity(PIECE + keep);
    let mut piece = vec![0u8; PIECE];
    loop {
        if search.stopped.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let count = file.read(&mut piece)?;
        if count == 0 {
            return Ok(false);
        }
        held.extend(piece[..count].iter().map(u8::to_ascii_lowercase));
        if held.windows(needle.len()).any(|window| window == needle) {
            return Ok(true);
        }
        // The end of this piece may be the start of a match that goes on in the next.
        let from = held.len().saturating_sub(keep);
        held.drain(..from);
    }
}

impl Search {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    fn found(&self) -> std::sync::MutexGuard<'_, Found> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn hits(&self) -> Vec<Hit> {
        self.found().hits.clone()
    }

    /// Looks through `from` and all below it. Blocks. A folder that cannot be read is
    /// passed over, as a search through a home folder meets some; only the folder the
    /// search starts in has to be readable.
    pub fn run(&self, from: &Location, wanted: &Wanted) -> io::Result<()> {
        let mut dirs = vec![from.dir.clone()];
        let mut first = true;
        while let Some(dir) = dirs.pop() {
            if self.stopped.load(Ordering::Relaxed) {
                return Ok(());
            }
            let entries = match from.backend.list(&dir) {
                Ok(entries) => entries,
                Err(err) if first => return Err(err),
                Err(_) => continue,
            };
            first = false;
            self.found().folders += 1;
            for entry in entries {
                let path = dir.join(&entry.name);
                // A link to a folder is not gone into: it could lead round in circles.
                if entry.is_dir && !entry.is_link {
                    dirs.push(path.clone());
                }
                if !wanted.fits_name(&entry.name.to_string_lossy()) {
                    continue;
                }
                if !wanted.text.is_empty() {
                    let local = from.backend.local_path(&path).filter(|_| !entry.is_dir);
                    let has = local.is_some_and(|local| {
                        has_text(&local, wanted.text.as_bytes(), self).unwrap_or(false)
                    });
                    if !has {
                        continue;
                    }
                }
                let mut found = self.found();
                found.hits.push(Hit {
                    dir: dir.clone(),
                    name: entry.name,
                });
                if found.hits.len() >= MOST_HITS {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

pub struct Finder {
    from: Location,
    name: String,
    text: String,
    search: Arc<Search>,
    /// Counts the searches, to tell the end of the one that runs from the end of one
    /// that was stopped to make room for it.
    runs: u64,
    running: bool,
    /// What the search that was run last looked for.
    searched: Option<Wanted>,
    failed: Option<String>,
    picked: usize,
}

impl Finder {
    pub fn new(from: Location) -> Self {
        Self {
            from,
            name: String::new(),
            text: String::new(),
            search: Arc::default(),
            runs: 0,
            running: false,
            searched: None,
            failed: None,
            picked: 0,
        }
    }

    /// The name field takes the keys.
    pub fn opened<T: Send + 'static>(&self) -> Task<T> {
        iced::widget::operation::focus(NAME)
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn stop(&self) {
        self.search.stop();
    }

    fn wanted(&self) -> Wanted {
        Wanted::new(&self.name, &self.text)
    }

    fn start(&mut self) -> Action {
        self.search.stop();
        self.search = Arc::default();
        self.runs += 1;
        self.running = true;
        self.failed = None;
        self.picked = 0;
        let wanted = self.wanted();
        self.searched = Some(wanted.clone());
        let from = self.from.clone();
        let search = Arc::clone(&self.search);
        let run = self.runs;
        Action::Run(Task::perform(
            fs::off_thread(move || search.run(&from, &wanted)),
            move |ended| Message::Ended(run, ended),
        ))
    }

    fn go(&self) -> Action {
        match self.search.hits().into_iter().nth(self.picked) {
            Some(hit) => {
                let location = Location {
                    backend: Arc::clone(&self.from.backend),
                    dir: hit.dir,
                };
                Action::Go(location, hit.name)
            }
            None => Action::None,
        }
    }

    pub fn update(&mut self, message: Message) -> Action {
        match message {
            Message::Name(name) => self.name = name,
            Message::Text(text) => self.text = text,
            Message::Submitted => {
                let through = !self.running && self.searched.as_ref() == Some(&self.wanted());
                return if through { self.go() } else { self.start() };
            }
            Message::Stop => self.search.stop(),
            Message::Ended(run, ended) => {
                if run == self.runs {
                    self.running = false;
                    self.failed = ended.err();
                }
            }
            Message::Picked(index) => {
                self.picked = index;
                return self.go();
            }
            Message::Close => {
                self.search.stop();
                return Action::Close;
            }
        }
        Action::None
    }

    /// Does on the calling thread what [`Message::Submitted`] starts, for those fields,
    /// and gives the message the search ends with.
    #[cfg(test)]
    pub fn run_here(&mut self, name: &str, text: &str) -> Message {
        self.name = name.to_owned();
        self.text = text.to_owned();
        let _ = self.start();
        let ended = self.search.run(&self.from, &self.wanted());
        Message::Ended(self.runs, ended.map_err(|err| err.to_string()))
    }

    /// A key the fields did not take.
    pub fn key(&mut self, key: &Key, shift: bool) -> Action {
        let last = self.search.hits().len().saturating_sub(1);
        match key.as_ref() {
            Key::Named(Named::Escape) if self.running => {
                self.search.stop();
                return Action::None;
            }
            Key::Named(Named::Escape) => return Action::Close,
            Key::Named(Named::Tab) if shift => {
                return Action::Run(iced::widget::operation::focus_previous());
            }
            Key::Named(Named::Tab) => return Action::Run(iced::widget::operation::focus_next()),
            Key::Named(Named::ArrowDown) => self.picked = (self.picked + 1).min(last),
            Key::Named(Named::ArrowUp) => self.picked = self.picked.saturating_sub(1),
            Key::Named(Named::PageDown) => self.picked = (self.picked + 8).min(last),
            Key::Named(Named::PageUp) => self.picked = self.picked.saturating_sub(8),
            _ => return Action::None,
        }
        // The list follows the pick, which is kept near its middle.
        let above = self.picked as f32 * (HIT_HEIGHT + HIT_GAP);
        let offset = scrollable::AbsoluteOffset {
            x: 0.0,
            y: (above - (LIST_HEIGHT - HIT_HEIGHT) / 2.0).max(0.0),
        };
        Action::Run(iced::widget::operation::scroll_to(LIST, offset))
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Finder {
    pub fn view(&self) -> Element<'_, Message> {
        let field = |hint: &str, value: &str| {
            text_input(hint, value)
                .padding(8)
                .style(theme::field)
                .on_submit(Message::Submitted)
        };
        let (hits, folders) = {
            let found = self.search.found();
            (found.hits.clone(), found.folders)
        };
        let status = match (&self.failed, self.running, &self.searched) {
            (Some(why), _, _) => why.clone(),
            (None, true, _) => format!("Looking: {} found in {folders} folders", hits.len()),
            (None, false, Some(_)) if hits.len() >= MOST_HITS => {
                format!("The first {MOST_HITS} found; the search stopped there")
            }
            (None, false, Some(_)) => format!("{} found in {folders} folders", hits.len()),
            (None, false, None) => String::new(),
        };
        let failed = self.failed.is_some();
        let act = if self.running {
            button(text("Stop"))
                .style(theme::other_button)
                .on_press(Message::Stop)
        } else {
            button(text("Find"))
                .style(theme::main_button)
                .on_press(Message::Submitted)
        };
        let buttons = row![
            plain(status)
                .size(13)
                .width(Length::Fill)
                .style(move |theme| theme::detail(theme, failed)),
            here(act.padding([7.0, 14.0])),
            here(
                button(text("Close"))
                    .padding([7.0, 14.0])
                    .style(theme::other_button)
                    .on_press(Message::Close)
            ),
        ]
        .spacing(8)
        .align_y(Vertical::Center);
        let from = &self.from.dir;
        let list = column(hits.iter().enumerate().map(|(index, hit)| {
            let below = hit.dir.strip_prefix(from).unwrap_or(&hit.dir);
            let shown = below.join(&hit.name).display().to_string();
            let picked = index == self.picked;
            here(
                button(plain(shown).size(13))
                    .width(Length::Fill)
                    .height(HIT_HEIGHT)
                    .padding([4.0, 10.0])
                    .style(move |theme, status| theme::choice(theme, status, picked))
                    .on_press(Message::Picked(index)),
            )
        }))
        .spacing(HIT_GAP);
        let list: Element<'_, Message> = if hits.is_empty() {
            space::vertical().height(LIST_HEIGHT).into()
        } else {
            scrollable(list)
                .id(LIST)
                .spacing(6)
                .height(LIST_HEIGHT)
                .into()
        };
        let mut text_field = field("Text inside, if any", &self.text).on_input(Message::Text);
        if !self.from.is_local() {
            // On a server the content is not read: see the module's words on that.
            text_field = field("Text inside: on the local disk only", "");
        }
        container(
            column![
                text("Find files").size(18),
                plain(format!("Below {}", self.from.title())).size(13),
                field(
                    "Name or a part of it; * and ? stand for anything",
                    &self.name
                )
                .id(NAME)
                .on_input(Message::Name),
                text_field,
                buttons,
                list,
            ]
            .spacing(12),
        )
        .width(Length::Fixed(WIDTH))
        .padding(24)
        .style(theme::card)
        .into()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::testdir::TestDir;

    fn names(search: &Search) -> Vec<String> {
        let mut names: Vec<String> = search
            .hits()
            .into_iter()
            .map(|hit| hit.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn found(dir: &TestDir, name: &str, text: &str) -> Vec<String> {
        let search = Search::default();
        let from = Location::local(dir.path().to_owned());
        search.run(&from, &Wanted::new(name, text)).unwrap();
        names(&search)
    }

    fn tree() -> TestDir {
        let dir = TestDir::new();
        fs::create_dir_all(dir.path().join("docs/old")).unwrap();
        fs::write(dir.path().join("Notes.txt"), b"Buy milk").unwrap();
        fs::write(dir.path().join("docs/report.txt"), b"The MILK price").unwrap();
        fs::write(dir.path().join("docs/old/report.md"), b"nothing").unwrap();
        fs::write(dir.path().join("docs/photo.jpg"), [0u8, 159, 146, 150]).unwrap();
        dir
    }

    #[test]
    fn a_pattern_is_matched_against_the_whole_name() {
        let fits = |pattern: &str, name: &str| glob(pattern.as_bytes(), name.as_bytes());
        assert!(fits("*.txt", "notes.txt"));
        assert!(fits("*", ""));
        assert!(fits("n?tes.*", "notes.txt"));
        assert!(fits("*a*b*", "xxaxxbxx"));
        assert!(fits("a*b", "ab"));
        assert!(!fits("*.txt", "notes.txt.bak"));
        assert!(!fits("n?tes", "ntes"));
        assert!(!fits("a*b", "abc"));
        assert!(!fits("", "a"));
    }

    #[test]
    fn files_are_found_by_a_part_of_the_name_or_by_a_pattern() {
        let dir = tree();
        assert_eq!(found(&dir, "REPORT", ""), ["report.md", "report.txt"]);
        assert_eq!(found(&dir, "*.txt", ""), ["Notes.txt", "report.txt"]);
        assert_eq!(found(&dir, "old", ""), ["old"], "a folder is a hit too");
        assert_eq!(found(&dir, "", "").len(), 6);
        assert!(found(&dir, "nowhere", "").is_empty());
    }

    #[test]
    fn files_are_found_by_text_inside_whatever_its_case() {
        let dir = tree();
        assert_eq!(found(&dir, "", "milk"), ["Notes.txt", "report.txt"]);
        assert_eq!(found(&dir, "*.txt", "price"), ["report.txt"]);
        assert!(found(&dir, "", "cheese").is_empty());

        // A match that lies across two pieces of the file.
        let mut long = vec![b'x'; PIECE - 3];
        long.extend_from_slice(b"needle in a haystack");
        fs::write(dir.path().join("long.bin"), long).unwrap();
        assert_eq!(found(&dir, "", "NEEDLE"), ["long.bin"]);
    }

    #[test]
    #[cfg(unix)]
    fn a_pipe_in_the_tree_is_passed_over_when_text_is_looked_for() {
        let dir = tree();
        let pipe = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.is_ok_and(|status| status.success()));
        // Opening the pipe would wait for a writer that never comes.
        assert_eq!(found(&dir, "", "milk"), ["Notes.txt", "report.txt"]);
    }

    #[test]
    fn a_search_that_is_stopped_ends_and_one_from_a_missing_folder_fails() {
        let dir = tree();
        let search = Search::default();
        search.stop();
        let from = Location::local(dir.path().to_owned());
        search.run(&from, &Wanted::new("", "")).unwrap();
        assert!(search.hits().is_empty());

        let missing = Location::local(dir.path().join("missing"));
        assert!(
            Search::default()
                .run(&missing, &Wanted::new("", ""))
                .is_err()
        );
    }
}
