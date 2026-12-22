//! One pane: the directory it shows, the cursor, the selection and the rows on screen.
//!
//! The list is not a scrollable: the pane draws only the rows that fit its height and
//! moves that window itself, so a directory of any size costs the same to draw and the
//! cursor decides what is in view.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local};
use iced::alignment::{Horizontal, Vertical};
use iced::mouse::ScrollDelta;
use iced::widget::{
    Id, button, column, container, image, mouse_area, operation, row, stack, text, text_input,
};
use iced::{Element, Font, Length, Padding, Task, Theme, font, mouse};

use crate::filetype;
use crate::fs::{self, Entry, Location};
use crate::icon;
use crate::scrollbar::scrollbar;
use crate::theme;
use crate::ui::plain;

const HEADER_HEIGHT: f32 = 36.0;
const TITLES_HEIGHT: f32 = 24.0;
const FOOTER_HEIGHT: f32 = 28.0;
const DIVIDER: f32 = 1.0;
const ROW_HEIGHT: f32 = 26.0;
const SIZE_WIDTH: f32 = 110.0;
const MODIFIED_WIDTH: f32 = 125.0;
/// The rows stand in from the edge of the list, and their text in from their own.
const LIST_PADDING: [f32; 2] = [0.0, 4.0];
const ROW_PADDING: [f32; 2] = [0.0, 8.0];
const SIDE_PADDING: [f32; 2] = [0.0, 12.0];
const COLUMN_GAP: f32 = 12.0;
/// Between a row's picture and its name.
const ICON_GAP: f32 = 8.0;
const SMALL: f32 = 12.0;
const PATH_FIELD_PADDING: [f32; 2] = [3.0, 7.0];
/// Around the picture on the button that copies the path.
const COPY_PADDING: f32 = 5.0;
/// What a pane draws above and under its list.
const AROUND_LIST: f32 = HEADER_HEIGHT + TITLES_HEIGHT + FOOTER_HEIGHT + 3.0 * DIVIDER;
/// Rows a notch of the mouse wheel moves the list by.
const WHEEL_ROWS: f32 = 3.0;

#[derive(Debug, Clone)]
pub enum Message {
    Listed {
        generation: u64,
        listing: Result<Vec<Entry>, String>,
    },
    Move(Motion),
    /// Acts on the row under the cursor: a directory is entered, a file handed to the app.
    Enter,
    Parent,
    Reload,
    Select {
        advance: bool,
    },
    /// Moves the cursor and selects the rows from where the selecting began to it.
    Extend(Motion),
    SelectAll,
    Deselect,
    /// Characters typed over the list: the cursor goes to the first name they are in.
    Search(String),
    /// Takes the last character of the search back.
    SearchBack,
    /// To the next name the search finds, or with false to the one before.
    SearchStep(bool),
    /// Any message but these three ends the search; this one does nothing else.
    SearchEnd,
    /// A click on the row, which selects as the keys held say: see [`Held`].
    Pressed(usize),
    /// A click in the list under its last row.
    PressedBeside,
    /// The right button went down on that row, or beside the rows.
    RightPressed(Option<usize>),
    RightReleased,
    Opened(usize),
    /// Rows to scroll by, positive towards the top of the list.
    Scrolled(f32),
    /// The row the scrollbar was dragged to have at the top.
    ScrolledTo(usize),
    /// A click on the title of the column.
    Sorted(Column),
    /// The path in the header becomes a field to type in.
    EditPath,
    PathTyped(String),
    PathSubmitted,
    CopyPath,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Name,
    Size,
    Modified,
}

/// What the entries are ordered by. Folders come first whatever it is.
#[derive(Clone, Copy)]
struct Order {
    by: Column,
    descending: bool,
}

impl Order {
    /// After a click on the title of `column`: its other direction, or for a column
    /// that did not order the list, the direction one looks for first: names from A,
    /// the largest and the newest at the top.
    fn clicked(self, column: Column) -> Self {
        if self.by == column {
            Self {
                descending: !self.descending,
                ..self
            }
        } else {
            Self {
                by: column,
                descending: column != Column::Name,
            }
        }
    }

    fn sort(self, entries: &mut [Entry]) {
        // By name whatever its case; what the column leaves equal stays in that order.
        entries.sort_by_cached_key(|entry| {
            (
                entry.name.to_string_lossy().to_lowercase(),
                entry.name.clone(),
            )
        });
        if self.by == Column::Name && self.descending {
            entries.reverse();
        }
        entries.sort_by(|a, b| {
            let by_column = match self.by {
                Column::Name => Ordering::Equal,
                // A folder's size says nothing: folders stay by name.
                Column::Size if a.is_dir => Ordering::Equal,
                Column::Size => a.size.cmp(&b.size),
                Column::Modified => a.modified.cmp(&b.modified),
            };
            let by_column = if self.descending {
                by_column.reverse()
            } else {
                by_column
            };
            b.is_dir.cmp(&a.is_dir).then(by_column)
        });
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Motion {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

/// The keys that change what a click on a row selects.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Held {
    /// Ctrl: the row joins the selection, or leaves it.
    pub toggle: bool,
    /// Shift: the rows from where the selecting began to this one.
    pub range: bool,
}

/// What the app does after the pane took a message.
pub enum Action {
    None,
    Run(Task<Message>),
    /// Enter on a file, with its path in the pane's location.
    Activate(PathBuf),
    /// A right click, on an entry or not. Held for a while, it asks for more than
    /// this app's menu: for the file manager of the desktop.
    Menu {
        on_entry: bool,
        long: bool,
    },
}

/// How long the right button is held for a long click.
const LONG_PRESS: Duration = Duration::from_millis(450);

pub struct Pane {
    location: Location,
    /// What the folder holds, as it was read.
    listing: Vec<Entry>,
    /// What of it the list shows, in the order it shows it.
    entries: Vec<Entry>,
    show_hidden: bool,
    order: Order,
    cursor: usize,
    top: usize,
    visible_rows: usize,
    /// What a touchpad scrolled beyond the last whole row.
    scroll_rest: f32,
    /// Where the right button went down and when, while it is down.
    right_since: Option<(Option<usize>, Instant)>,
    selected: BTreeSet<OsString>,
    /// The row a range is selected from, by Shift with a click or a cursor key: the
    /// row clicked last, or the one the cursor was on when Shift came into it.
    anchor: Option<usize>,
    held: Held,
    /// What was typed over the list to find a name, while that goes on.
    search: Option<String>,
    /// Tells the listing asked for last from one a newer request overtook.
    generation: u64,
    heading: Option<Heading>,
    notice: Option<Notice>,
    /// The path being typed in the header, while it is a field.
    typed_path: Option<String>,
    path_field: Id,
}

/// A line under the list, in place of the summary, until the next key or click.
struct Notice {
    text: String,
    failed: bool,
}

/// A directory being read; the pane shows it once the listing is in, and stays where it
/// is when the reading fails.
struct Heading {
    location: Location,
    /// The row to put the cursor on.
    focus: Option<OsString>,
    /// The same directory read again: the selection and the scroll position stay.
    reload: bool,
}

impl Pane {
    pub fn new(location: Location) -> (Self, Task<Message>) {
        let mut pane = Self {
            location: location.clone(),
            listing: Vec::new(),
            entries: Vec::new(),
            show_hidden: true,
            order: Order {
                by: Column::Name,
                descending: false,
            },
            cursor: 0,
            top: 0,
            visible_rows: 1,
            scroll_rest: 0.0,
            right_since: None,
            selected: BTreeSet::new(),
            anchor: None,
            held: Held::default(),
            search: None,
            generation: 0,
            heading: None,
            notice: None,
            typed_path: None,
            path_field: Id::unique(),
        };
        let task = pane.go(location, None, false);
        (pane, task)
    }

    pub fn location(&self) -> &Location {
        &self.location
    }

    /// Shows another directory, of whatever backend, once it is read.
    pub fn open(&mut self, location: Location) -> Task<Message> {
        self.go(location, None, false)
    }

    /// As [`Pane::open`], with the cursor on that name.
    pub fn open_at(&mut self, location: Location, name: OsString) -> Task<Message> {
        self.go(location, Some(name), false)
    }

    /// Says under the list that something failed.
    pub fn notify(&mut self, text: String) {
        self.notice = Some(Notice { text, failed: true });
    }

    pub fn clear_notice(&mut self) {
        self.notice = None;
    }

    /// Says under the list what was done.
    pub fn inform(&mut self, text: String) {
        self.notice = Some(Notice {
            text,
            failed: false,
        });
    }

    /// While it is, the keys are the field's and not the list's.
    pub fn is_editing_path(&self) -> bool {
        self.typed_path.is_some()
    }

    /// The header shows the folder again, and what was typed is gone.
    /// Names are being looked for by typing, which changes what some keys do.
    pub fn is_searching(&self) -> bool {
        self.search.is_some()
    }

    pub fn end_search(&mut self) {
        self.search = None;
    }

    pub fn drop_path_edit(&mut self) {
        self.typed_path = None;
    }

    /// What an operation acts on: the selection, or the row under the cursor when
    /// nothing is selected. Never the `..` row.
    pub fn marked(&self) -> Vec<Entry> {
        if self.selected.is_empty() {
            return self.cursor_entry().cloned().into_iter().collect();
        }
        self.entries
            .iter()
            .filter(|entry| self.selected.contains(&entry.name))
            .cloned()
            .collect()
    }

    pub fn cursor_entry(&self) -> Option<&Entry> {
        self.entry_at(self.cursor)
    }

    /// Whether the folder has an entry of that name, shown or not.
    pub fn holds(&self, name: &OsStr) -> bool {
        self.listing.iter().any(|entry| entry.name == name)
    }

    /// Hidden entries, the ones whose names begin with a dot, are listed or left out.
    pub fn show_hidden(&mut self, show: bool) {
        if self.show_hidden == show {
            return;
        }
        self.show_hidden = show;
        let under_cursor = self.cursor_entry().map(|entry| entry.name.clone());
        self.arrange();
        if let Some(row) = under_cursor.and_then(|name| self.row_of(&name)) {
            self.cursor = row;
        }
        self.cursor = self.cursor.min(self.last_row());
        self.keep_cursor_visible();
    }

    /// Makes the list of what was read: without the hidden entries where they are not
    /// shown, in the order asked for. Nothing that is left out stays selected, as an
    /// operation must not take what the user does not see.
    fn arrange(&mut self) {
        let show_hidden = self.show_hidden;
        self.entries = self
            .listing
            .iter()
            .filter(|entry| show_hidden || !entry.is_hidden())
            .cloned()
            .collect();
        self.order.sort(&mut self.entries);
        let shown: HashSet<&OsStr> = self
            .entries
            .iter()
            .map(|entry| entry.name.as_os_str())
            .collect();
        self.selected
            .retain(|name| shown.contains(name.as_os_str()));
        self.anchor = None;
        self.search = None;
    }

    /// How many of `entries` have a namesake in this pane's folder, shown or not.
    pub fn count_held(&self, entries: &[Entry]) -> usize {
        let names: HashSet<&OsStr> = self
            .listing
            .iter()
            .map(|entry| entry.name.as_os_str())
            .collect();
        entries
            .iter()
            .filter(|entry| names.contains(entry.name.as_os_str()))
            .count()
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    /// The keys the next click on a row comes with.
    pub fn hold(&mut self, held: Held) {
        self.held = held;
    }

    /// Reads the directory again, with the cursor on `focus`, or left where it is.
    pub fn refresh(&mut self, focus: Option<OsString>) -> Task<Message> {
        let focus = focus.or_else(|| self.cursor_entry().map(|entry| entry.name.clone()));
        self.go(self.location.clone(), focus, true)
    }

    /// Reads again what the pane shows, or what it is on its way to: for a change that
    /// comes while the user works on, whose step to another folder must not be lost.
    pub fn reread(&mut self) -> Task<Message> {
        match self.heading.take() {
            Some(heading) => self.go(heading.location, heading.focus, heading.reload),
            None => self.refresh(None),
        }
    }

    /// The height the pane has to draw in, which decides how many rows fit.
    pub fn set_height(&mut self, height: f32) {
        let list = height - AROUND_LIST;
        self.visible_rows = (list / ROW_HEIGHT).floor().max(1.0) as usize;
        self.keep_cursor_visible();
    }

    pub fn update(&mut self, message: Message) -> Action {
        if !matches!(
            message,
            Message::Listed { .. } | Message::Scrolled(_) | Message::ScrolledTo(_)
        ) {
            self.notice = None;
        }
        if !matches!(
            message,
            Message::Listed { .. }
                | Message::Scrolled(_)
                | Message::ScrolledTo(_)
                | Message::Search(_)
                | Message::SearchBack
                | Message::SearchStep(_)
        ) {
            self.search = None;
        }
        // Anything done to the list ends the typing: the field no longer has the keys.
        if !matches!(
            message,
            Message::Listed { .. }
                | Message::Scrolled(_)
                | Message::PathTyped(_)
                | Message::PathSubmitted
        ) {
            self.typed_path = None;
        }
        match message {
            Message::Listed {
                generation,
                listing,
            } => {
                if generation == self.generation {
                    self.listed(listing);
                }
                Action::None
            }
            Message::Move(motion) => {
                self.anchor = None;
                self.move_cursor(motion);
                Action::None
            }
            Message::Extend(motion) => {
                let anchor = self.anchor.unwrap_or(self.cursor);
                self.move_cursor(motion);
                self.selected.clear();
                self.select_rows(anchor, self.cursor);
                self.anchor = Some(anchor);
                Action::None
            }
            Message::SelectAll => {
                self.selected = self
                    .entries
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect();
                Action::None
            }
            Message::Deselect | Message::PressedBeside => {
                self.clear_selection();
                Action::None
            }
            Message::RightPressed(row) => {
                self.right_since = Some((row, Instant::now()));
                Action::None
            }
            Message::RightReleased => {
                let Some((row, since)) = self.right_since.take() else {
                    return Action::None;
                };
                // A click on what is selected is for all of it; one elsewhere is
                // for the row alone, or for the folder.
                let name = row.and_then(|row| Some(self.entry_at(row)?.name.clone()));
                if name
                    .as_ref()
                    .is_none_or(|name| !self.selected.contains(name))
                {
                    self.selected.clear();
                }
                if let (Some(row), Some(_)) = (row, &name) {
                    self.put_cursor(row);
                }
                Action::Menu {
                    on_entry: name.is_some(),
                    long: since.elapsed() >= LONG_PRESS,
                }
            }
            Message::Enter => self.enter(),
            Message::Parent => self.go_up(),
            Message::Reload => Action::Run(self.refresh(None)),
            Message::Select { advance } => {
                if let Some(name) = self.entry_at(self.cursor).map(|entry| entry.name.clone())
                    && !self.selected.remove(&name)
                {
                    self.selected.insert(name);
                }
                self.anchor = None;
                if advance {
                    self.move_cursor(Motion::Down);
                }
                Action::None
            }
            Message::Search(typed) => {
                let mut search = self.search.clone().unwrap_or_default();
                search.push_str(&typed);
                // A character that leads to no name is not taken, so that what is
                // shown as typed is always in the name under the cursor.
                if let Some(&row) = self.found(&search).first() {
                    self.search = Some(search);
                    self.put_cursor(row);
                }
                Action::None
            }
            Message::SearchBack => {
                if let Some(search) = &mut self.search {
                    search.pop();
                    if search.is_empty() {
                        self.search = None;
                    }
                }
                Action::None
            }
            Message::SearchStep(forward) => {
                let found = self.search.as_deref().map(|search| self.found(search));
                if let Some(found) = found.filter(|found| !found.is_empty()) {
                    // Round the end to the other end.
                    let row = if forward {
                        found
                            .iter()
                            .find(|row| **row > self.cursor)
                            .or(found.first())
                    } else {
                        found
                            .iter()
                            .rfind(|row| **row < self.cursor)
                            .or(found.last())
                    };
                    self.put_cursor(*row.unwrap_or(&self.cursor));
                }
                Action::None
            }
            Message::SearchEnd => Action::None,
            Message::Pressed(index) => {
                self.press(index);
                Action::None
            }
            Message::Opened(index) => {
                self.put_cursor(index);
                self.enter()
            }
            Message::Scrolled(rows) => {
                self.scroll(rows);
                Action::None
            }
            Message::ScrolledTo(top) => {
                self.top = top.min(self.top_limit());
                self.scroll_rest = 0.0;
                Action::None
            }
            Message::Sorted(column) => {
                self.order = self.order.clicked(column);
                let under_cursor = self.entry_at(self.cursor).map(|entry| entry.name.clone());
                self.anchor = None;
                self.order.sort(&mut self.entries);
                if let Some(row) = under_cursor.and_then(|name| self.row_of(&name)) {
                    self.cursor = row;
                }
                self.keep_cursor_visible();
                Action::None
            }
            Message::EditPath => {
                self.typed_path = Some(self.location.dir.to_string_lossy().into_owned());
                // Selected, so that typing or pasting replaces the path.
                Action::Run(Task::batch([
                    operation::focus(self.path_field.clone()),
                    operation::select_all(self.path_field.clone()),
                ]))
            }
            Message::PathTyped(typed) => {
                if self.typed_path.is_some() {
                    self.typed_path = Some(typed);
                }
                Action::None
            }
            Message::PathSubmitted => {
                let typed = self.typed_path.take().unwrap_or_default();
                match self.location.typed(&typed) {
                    Some(location) if location.dir != self.location.dir => {
                        Action::Run(self.go(location, None, false))
                    }
                    _ => Action::None,
                }
            }
            Message::CopyPath => {
                self.inform("Path copied".to_owned());
                Action::Run(iced::clipboard::write(self.location.title()))
            }
        }
    }

    fn go(&mut self, location: Location, focus: Option<OsString>, reload: bool) -> Task<Message> {
        self.generation += 1;
        let generation = self.generation;
        let shown = location.clone();
        self.heading = Some(Heading {
            location,
            focus,
            reload,
        });
        Task::perform(
            fs::off_thread(move || filetype::listing(&shown)),
            move |listing| Message::Listed {
                generation,
                listing,
            },
        )
    }

    fn listed(&mut self, listing: Result<Vec<Entry>, String>) {
        let Some(heading) = self.heading.take() else {
            return;
        };
        self.listing = match listing {
            Ok(entries) => entries,
            Err(err) => {
                self.notify(err);
                return;
            }
        };
        self.location = heading.location;
        if !heading.reload {
            self.selected.clear();
            self.cursor = 0;
            self.top = 0;
        }
        let search = self.search.take().filter(|_| heading.reload);
        self.arrange();
        self.search = search;
        if let Some(row) = heading.focus.and_then(|name| self.row_of(&name)) {
            self.cursor = row;
        }
        self.cursor = self.cursor.min(self.last_row());
        self.keep_cursor_visible();
    }

    fn has_parent(&self) -> bool {
        self.location.has_parent()
    }

    /// The rows of the list: `..` first where there is a parent, then the entries.
    fn row_count(&self) -> usize {
        self.entries.len() + usize::from(self.has_parent())
    }

    fn last_row(&self) -> usize {
        self.row_count().saturating_sub(1)
    }

    /// None for the `..` row and for a row beyond the list.
    fn entry_at(&self, row: usize) -> Option<&Entry> {
        let index = row.checked_sub(usize::from(self.has_parent()))?;
        self.entries.get(index)
    }

    fn row_of(&self, name: &OsStr) -> Option<usize> {
        let index = self.entries.iter().position(|entry| entry.name == name)?;
        Some(index + usize::from(self.has_parent()))
    }

    /// The rows whose names begin with `search`, whatever the case; where none does,
    /// the rows whose names have it anywhere.
    fn found(&self, search: &str) -> Vec<usize> {
        let search = search.to_lowercase();
        let first = usize::from(self.has_parent());
        let names: Vec<String> = self
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().to_lowercase())
            .collect();
        let rows = |fits: &dyn Fn(&String) -> bool| -> Vec<usize> {
            (first..)
                .zip(&names)
                .filter(|(_, name)| fits(name))
                .map(|(row, _)| row)
                .collect()
        };
        let begin = rows(&|name| name.starts_with(&search));
        if begin.is_empty() {
            rows(&|name| name.contains(&search))
        } else {
            begin
        }
    }

    fn enter(&mut self) -> Action {
        let Some(entry) = self.entry_at(self.cursor) else {
            return self.go_up();
        };
        if entry.is_dir {
            let location = self.location.child(&entry.name);
            Action::Run(self.go(location, None, false))
        } else {
            Action::Activate(self.location.dir.join(&entry.name))
        }
    }

    fn go_up(&mut self) -> Action {
        let Some((above, left)) = self.location.up() else {
            return Action::None;
        };
        Action::Run(self.go(above, left, false))
    }

    fn move_cursor(&mut self, motion: Motion) {
        let last = self.last_row();
        let page = self.visible_rows.saturating_sub(1).max(1);
        self.cursor = match motion {
            Motion::Up => self.cursor.saturating_sub(1),
            Motion::Down => (self.cursor + 1).min(last),
            Motion::PageUp => self.cursor.saturating_sub(page),
            Motion::PageDown => (self.cursor + page).min(last),
            Motion::Home => 0,
            Motion::End => last,
        };
        self.keep_cursor_visible();
    }

    /// A click on a row, as the file managers of the desktops take it. Alone it leaves
    /// only the cursor, which is what an operation acts on when nothing is selected.
    fn press(&mut self, row: usize) {
        let row = row.min(self.last_row());
        match self.held {
            Held {
                range: true,
                toggle,
            } => {
                let anchor = self.anchor.unwrap_or(self.cursor);
                if !toggle {
                    self.selected.clear();
                }
                self.select_rows(anchor, row);
                self.anchor = Some(anchor);
            }
            Held { toggle: true, .. } => {
                // The row under the cursor was what an operation would have taken:
                // it stays in when another row joins it.
                if self.selected.is_empty() && self.cursor != row {
                    self.select_rows(self.cursor, self.cursor);
                }
                if let Some(name) = self.entry_at(row).map(|entry| entry.name.clone())
                    && !self.selected.remove(&name)
                {
                    self.selected.insert(name);
                }
                self.anchor = Some(row);
            }
            Held { .. } => {
                self.selected.clear();
                self.anchor = Some(row);
            }
        }
        self.put_cursor(row);
    }

    /// Adds the rows from one to the other, both included, to the selection. Not the
    /// `..` row.
    fn select_rows(&mut self, one: usize, other: usize) {
        for row in one.min(other)..=one.max(other) {
            if let Some(entry) = self.entry_at(row) {
                self.selected.insert(entry.name.clone());
            }
        }
    }

    fn put_cursor(&mut self, row: usize) {
        self.cursor = row.min(self.last_row());
        self.keep_cursor_visible();
    }

    fn top_limit(&self) -> usize {
        self.row_count().saturating_sub(self.visible_rows)
    }

    fn keep_cursor_visible(&mut self) {
        if self.cursor < self.top {
            self.top = self.cursor;
        } else if self.cursor >= self.top + self.visible_rows {
            self.top = self.cursor + 1 - self.visible_rows;
        }
        self.top = self.top.min(self.top_limit());
    }

    /// Moves the rows in view and leaves the cursor, which the next key brings back.
    fn scroll(&mut self, rows: f32) {
        self.scroll_rest += rows;
        let whole = self.scroll_rest.trunc();
        self.scroll_rest -= whole;
        let top = (self.top as f32 - whole).clamp(0.0, self.top_limit() as f32);
        self.top = top as usize;
    }

    fn summary(&self) -> String {
        if self.selected.is_empty() {
            let folders = self.entries.iter().filter(|entry| entry.is_dir).count();
            let files = self.entries.len() - folders;
            return format!("Files: {files}, folders: {folders}");
        }
        let bytes: u64 = self
            .entries
            .iter()
            .filter(|entry| !entry.is_dir && self.selected.contains(&entry.name))
            .map(|entry| entry.size)
            .sum();
        format!(
            "Selected: {}, {} bytes",
            self.selected.len(),
            grouped(bytes)
        )
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Pane {
    pub fn view(&self, active: bool) -> Element<'_, Message> {
        let header = self.header(active);
        // A click on a title orders the list by its column, and again turns it round.
        let column_title =
            |column: Column, title: &str, width: Length, side: Horizontal| {
                let orders = self.order.by == column;
                let title = match (orders, self.order.descending) {
                    (false, _) => title.to_owned(),
                    (true, false) => format!("{title} \u{2191}"),
                    (true, true) => format!("{title} \u{2193}"),
                };
                let title = plain(title).size(SMALL).width(width).align_x(side).style(
                    move |theme: &Theme| text::Style {
                        color: (!orders).then(|| theme::muted(theme)),
                    },
                );
                mouse_area(title)
                    .interaction(mouse::Interaction::Pointer)
                    .on_press(Message::Sorted(column))
            };
        let titles = band(
            TITLES_HEIGHT,
            row![
                column_title(Column::Name, "Name", Length::Fill, Horizontal::Left),
                column_title(Column::Size, "Size", SIZE_WIDTH.into(), Horizontal::Right),
                column_title(
                    Column::Modified,
                    "Modified",
                    MODIFIED_WIDTH.into(),
                    Horizontal::Left
                ),
            ]
            .spacing(COLUMN_GAP)
            .into(),
        );
        let in_view = self.top..self.row_count().min(self.top + self.visible_rows);
        let rows = column(in_view.map(|index| self.row(index, active)));
        let rows = container(rows)
            .height(Length::Fill)
            .width(Length::Fill)
            .padding(LIST_PADDING)
            .clip(true);
        let bar = scrollbar(
            self.top,
            self.visible_rows,
            self.row_count(),
            Message::ScrolledTo,
        );
        let list = mouse_area(stack![rows, bar])
            .on_press(Message::PressedBeside)
            .on_right_press(Message::RightPressed(None))
            .on_right_release(Message::RightReleased)
            .on_scroll(|delta| {
                Message::Scrolled(match delta {
                    ScrollDelta::Lines { y, .. } => y * WHEEL_ROWS,
                    ScrollDelta::Pixels { y, .. } => y / ROW_HEIGHT,
                })
            });
        let footer = band(
            FOOTER_HEIGHT,
            match (&self.search, &self.notice) {
                (Some(search), _) => plain(format!("Search: {search}")).size(SMALL).into(),
                (None, Some(notice)) => {
                    let failed = notice.failed;
                    plain(notice.text.as_str())
                        .size(SMALL)
                        .style(move |theme: &Theme| text::Style {
                            color: failed.then(|| theme::failure(theme)),
                        })
                        .into()
                }
                (None, None) => plain(self.summary()).size(SMALL).style(quiet).into(),
            },
        );
        column![
            header,
            divider(),
            titles,
            divider(),
            list,
            divider(),
            footer
        ]
        .into()
    }

    /// The path, which a click turns into a field, and the button that copies it.
    fn header(&self, active: bool) -> Element<'_, Message> {
        let path: Element<'_, Message> = match &self.typed_path {
            Some(typed) => {
                let field = text_input("", typed)
                    .id(self.path_field.clone())
                    .padding(PATH_FIELD_PADDING)
                    .style(theme::field)
                    .on_input(Message::PathTyped)
                    .on_submit(Message::PathSubmitted);
                if self.location.is_local() {
                    field.into()
                } else {
                    // What the field holds is a path of this server.
                    row![plain(self.location.backend.label()), field]
                        .spacing(6)
                        .align_y(Vertical::Center)
                        .into()
                }
            }
            None => mouse_area(plain(self.location.title()).width(Length::Fill).style(
                move |theme: &Theme| text::Style {
                    color: (!active).then(|| theme::muted(theme)),
                },
            ))
            .interaction(mouse::Interaction::Text)
            .on_press(Message::EditPath)
            .into(),
        };
        let caution = self.location.backend.caution().unwrap_or_default();
        let caution = plain(caution)
            .size(SMALL)
            .style(|theme: &Theme| text::Style {
                color: Some(theme::failure(theme)),
            });
        let copy = button(icon::copy())
            .padding(COPY_PADDING)
            .style(theme::quiet_button)
            .on_press(Message::CopyPath);
        // The field's frame and padding take the room the header leaves before the
        // path, so that the path stays where it is when the field comes.
        let before = if self.typed_path.is_some() && self.location.is_local() {
            SIDE_PADDING[1] - PATH_FIELD_PADDING[1] - 1.0
        } else {
            SIDE_PADDING[1]
        };
        container(
            row![path, caution, copy]
                .spacing(COLUMN_GAP)
                .align_y(Vertical::Center),
        )
        .height(HEADER_HEIGHT)
        .width(Length::Fill)
        .padding(Padding {
            left: before,
            // The picture ends where the columns under it do.
            right: SIDE_PADDING[1] - COPY_PADDING,
            ..Padding::ZERO
        })
        .align_y(Vertical::Center)
        .clip(true)
        .style(move |theme| theme::header(theme, active))
        .into()
    }

    fn row(&self, index: usize, active: bool) -> Element<'_, Message> {
        let (name, size, modified, is_dir, selected) = match self.entry_at(index) {
            None => ("..".to_owned(), String::new(), String::new(), true, false),
            Some(entry) => (
                entry.name.to_string_lossy().into_owned(),
                if entry.is_dir {
                    "Folder".to_owned()
                } else {
                    grouped(entry.size)
                },
                entry.modified.map(stamp).unwrap_or_default(),
                entry.is_dir,
                self.selected.contains(&entry.name),
            ),
        };
        let tone = Tone::of(self.entry_at(index), selected);
        // A folder is told by its picture and its weight, not by a colour: colours
        // are for what is out of the ordinary.
        let (drawn, weight) = if is_dir {
            (icon::folder(), font::Weight::Bold)
        } else {
            (icon::file(), font::Weight::Normal)
        };
        // What Files shows for the type, where the desktop's theme has a picture of it.
        let picture = match filetype::picture(self.entry_at(index)) {
            Some(picture) => image(picture)
                .width(icon::ROW_SIDE)
                .height(icon::ROW_SIDE)
                .into(),
            None => drawn,
        };
        let name = plain(name).font(Font {
            weight,
            ..Font::DEFAULT
        });
        let name = container(
            row![picture, name]
                .spacing(ICON_GAP)
                .align_y(Vertical::Center),
        )
        .clip(true)
        .style(move |theme: &Theme| container::Style {
            text_color: tone.color(theme),
            ..container::Style::default()
        });
        let detail = move |content: String| {
            plain(content).style(move |theme: &Theme| text::Style {
                color: Some(if selected {
                    theme::selected(theme)
                } else {
                    theme::muted(theme)
                }),
            })
        };
        let cursor = index == self.cursor;
        let line = row![
            name.width(Length::Fill),
            detail(size).width(SIZE_WIDTH).align_x(Horizontal::Right),
            detail(modified).width(MODIFIED_WIDTH),
        ]
        .spacing(COLUMN_GAP);
        mouse_area(
            container(line)
                .height(ROW_HEIGHT)
                .width(Length::Fill)
                .padding(ROW_PADDING)
                .align_y(Vertical::Center)
                .clip(true)
                .style(move |theme| theme::row(theme, cursor, active)),
        )
        .on_press(Message::Pressed(index))
        .on_double_click(Message::Opened(index))
        .on_right_press(Message::RightPressed(Some(index)))
        .on_right_release(Message::RightReleased)
        .into()
    }
}

/// What colours a row's name and picture.
#[derive(Clone, Copy)]
enum Tone {
    Plain,
    Selected,
    Protected,
    Hidden,
    Executable,
}

impl Tone {
    /// The first that applies. `entry` is None for the `..` row.
    fn of(entry: Option<&Entry>, selected: bool) -> Self {
        match entry {
            _ if selected => Self::Selected,
            Some(entry) if entry.protected => Self::Protected,
            Some(entry) if entry.is_hidden() => Self::Hidden,
            Some(entry) if entry.executable => Self::Executable,
            _ => Self::Plain,
        }
    }

    fn color(self, theme: &Theme) -> Option<iced::Color> {
        match self {
            Self::Plain => None,
            Self::Selected => Some(theme::selected(theme)),
            Self::Protected => Some(theme::protected(theme)),
            Self::Hidden => Some(theme::muted(theme)),
            Self::Executable => Some(theme::executable(theme)),
        }
    }
}

fn quiet(theme: &Theme) -> text::Style {
    text::Style {
        color: Some(theme::muted(theme)),
    }
}

/// A line of the pane above or under the list.
fn band<'a>(height: f32, content: Element<'a, Message>) -> Element<'a, Message> {
    container(content)
        .height(height)
        .width(Length::Fill)
        .padding(SIDE_PADDING)
        .align_y(Vertical::Center)
        .clip(true)
        .into()
}

fn divider<'a>() -> Element<'a, Message> {
    container(text(""))
        .height(DIVIDER)
        .width(Length::Fill)
        .style(theme::divider)
        .into()
}

/// `1234567` as `1 234 567`.
pub fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(digit);
    }
    out
}

pub fn stamp(time: SystemTime) -> String {
    DateTime::<Local>::from(time)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn height_for_rows(rows: f32) -> f32 {
        AROUND_LIST + rows * ROW_HEIGHT
    }

    fn entry(name: &str, is_dir: bool) -> Entry {
        Entry {
            name: name.into(),
            is_dir,
            is_link: false,
            size: 10,
            modified: None,
            executable: false,
            protected: false,
            mode: None,
            kind: None,
        }
    }

    fn listed(pane: &mut Pane, entries: Vec<Entry>) {
        let generation = pane.generation;
        pane.update(Message::Listed {
            generation,
            listing: Ok(entries),
        });
    }

    /// A pane in `/home/user` with `count` files `file-00`, `file-01` and so on.
    fn pane_with_files(count: usize) -> Pane {
        let (mut pane, _) = Pane::new(Location::local("/home/user".into()));
        listed(
            &mut pane,
            (0..count)
                .map(|n| entry(&format!("file-{n:02}"), false))
                .collect(),
        );
        pane
    }

    fn names(pane: &Pane) -> Vec<&str> {
        pane.entries
            .iter()
            .map(|entry| entry.name.to_str().unwrap())
            .collect()
    }

    #[test]
    fn directories_come_first_and_case_does_not_order() {
        let (mut pane, _) = Pane::new(Location::local("/home/user".into()));
        listed(
            &mut pane,
            vec![
                entry("beta.txt", false),
                entry("Alpha.txt", false),
                entry("zoo", true),
                entry("Docs", true),
            ],
        );
        assert_eq!(names(&pane), ["Docs", "zoo", "Alpha.txt", "beta.txt"]);
        assert_eq!(pane.row_count(), 5);
        assert!(pane.entry_at(0).is_none());
    }

    #[test]
    fn a_click_on_a_title_orders_by_its_column_and_again_turns_it_round() {
        let sized = |name: &str, is_dir: bool, size: u64, age: u64| Entry {
            size,
            modified: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(age)),
            ..entry(name, is_dir)
        };
        let (mut pane, _) = Pane::new(Location::local("/home/user".into()));
        listed(
            &mut pane,
            vec![
                sized("b.txt", false, 300, 10),
                sized("a.txt", false, 100, 30),
                sized("c.txt", false, 300, 20),
                sized("zoo", true, 4096, 5),
                sized("ant", true, 0, 40),
            ],
        );
        pane.update(Message::Pressed(pane.row_of("a.txt".as_ref()).unwrap()));

        pane.update(Message::Sorted(Column::Size));
        assert_eq!(names(&pane), ["ant", "zoo", "b.txt", "c.txt", "a.txt"]);
        assert_eq!(pane.entry_at(pane.cursor).unwrap().name, "a.txt");
        pane.update(Message::Sorted(Column::Size));
        assert_eq!(names(&pane), ["ant", "zoo", "a.txt", "b.txt", "c.txt"]);

        pane.update(Message::Sorted(Column::Modified));
        assert_eq!(names(&pane), ["ant", "zoo", "a.txt", "c.txt", "b.txt"]);
        pane.update(Message::Sorted(Column::Name));
        assert_eq!(names(&pane), ["ant", "zoo", "a.txt", "b.txt", "c.txt"]);
        pane.update(Message::Sorted(Column::Name));
        assert_eq!(names(&pane), ["zoo", "ant", "c.txt", "b.txt", "a.txt"]);

        // The order holds in the next folder too.
        pane.update(Message::Pressed(1));
        pane.update(Message::Enter);
        listed(&mut pane, vec![entry("one", false), entry("two", false)]);
        assert_eq!(names(&pane), ["two", "one"]);
    }

    #[test]
    fn the_scrollbar_moves_the_view_within_the_list() {
        let mut pane = pane_with_files(20);
        pane.set_height(height_for_rows(5.0));
        pane.update(Message::ScrolledTo(7));
        assert_eq!((pane.top, pane.cursor), (7, 0));
        pane.update(Message::ScrolledTo(500));
        assert_eq!(pane.top, 16, "21 rows, 5 in view");
    }

    #[test]
    fn the_root_has_no_parent_row() {
        let (mut pane, _) = Pane::new(Location::local("/".into()));
        listed(&mut pane, vec![entry("etc", true)]);
        assert_eq!(pane.row_count(), 1);
        assert_eq!(pane.entry_at(0).unwrap().name, "etc");
        assert!(matches!(pane.update(Message::Parent), Action::None));
    }

    #[test]
    fn the_cursor_stays_in_the_list_and_in_view() {
        let mut pane = pane_with_files(20);
        pane.set_height(height_for_rows(5.0));
        assert_eq!(pane.visible_rows, 5);

        pane.update(Message::Move(Motion::Up));
        assert_eq!((pane.cursor, pane.top), (0, 0));
        pane.update(Message::Move(Motion::PageDown));
        assert_eq!((pane.cursor, pane.top), (4, 0));
        pane.update(Message::Move(Motion::Down));
        assert_eq!((pane.cursor, pane.top), (5, 1));
        pane.update(Message::Move(Motion::End));
        assert_eq!((pane.cursor, pane.top), (20, 16));
        pane.update(Message::Move(Motion::Down));
        assert_eq!(pane.cursor, 20);
        pane.update(Message::Move(Motion::Home));
        assert_eq!((pane.cursor, pane.top), (0, 0));
    }

    #[test]
    fn scrolling_moves_the_view_within_the_list() {
        let mut pane = pane_with_files(20);
        pane.set_height(height_for_rows(5.0));
        pane.update(Message::Scrolled(-3.0));
        assert_eq!((pane.cursor, pane.top), (0, 3));
        pane.update(Message::Scrolled(-0.6));
        pane.update(Message::Scrolled(-0.6));
        assert_eq!(pane.top, 4);
        pane.update(Message::Scrolled(-100.0));
        assert_eq!(pane.top, 16);
        pane.update(Message::Scrolled(100.0));
        assert_eq!(pane.top, 0);
    }

    #[test]
    fn going_up_puts_the_cursor_on_the_directory_left() {
        let (mut pane, _) = Pane::new(Location::local("/home/user/music".into()));
        listed(&mut pane, vec![entry("song.ogg", false)]);
        assert!(matches!(pane.update(Message::Parent), Action::Run(_)));
        listed(
            &mut pane,
            vec![
                entry("docs", true),
                entry("music", true),
                entry("video", true),
            ],
        );
        assert_eq!(pane.location.dir, PathBuf::from("/home/user"));
        assert_eq!(pane.entry_at(pane.cursor).unwrap().name, "music");
    }

    #[test]
    fn enter_goes_into_a_directory_and_hands_a_file_over() {
        let (mut pane, _) = Pane::new(Location::local("/home/user".into()));
        listed(&mut pane, vec![entry("docs", true), entry("a.txt", false)]);
        pane.update(Message::Move(Motion::End));
        let Action::Activate(path) = pane.update(Message::Enter) else {
            panic!("a file is handed to the app");
        };
        assert_eq!(path, PathBuf::from("/home/user/a.txt"));

        pane.update(Message::Pressed(1));
        assert!(matches!(pane.update(Message::Enter), Action::Run(_)));
        listed(&mut pane, vec![]);
        assert_eq!(pane.location.dir, PathBuf::from("/home/user/docs"));
    }

    #[test]
    fn a_directory_that_cannot_be_read_is_not_entered() {
        let (mut pane, _) = Pane::new(Location::local("/home/user".into()));
        listed(&mut pane, vec![entry("locked", true)]);
        pane.update(Message::Pressed(1));
        pane.update(Message::Enter);
        let generation = pane.generation;
        pane.update(Message::Listed {
            generation,
            listing: Err("Permission denied".into()),
        });
        assert_eq!(pane.location.dir, PathBuf::from("/home/user"));
        assert_eq!(names(&pane), ["locked"]);
        let notice = pane.notice.as_ref().unwrap();
        assert_eq!(
            (notice.text.as_str(), notice.failed),
            ("Permission denied", true)
        );
    }

    #[test]
    fn a_typed_path_is_gone_to_and_one_that_cannot_be_read_is_not() {
        let (mut pane, _) = Pane::new(Location::local("/home/user".into()));
        listed(&mut pane, vec![entry("docs", true)]);
        pane.update(Message::EditPath);
        assert_eq!(pane.typed_path.as_deref(), Some("/home/user"));
        pane.update(Message::PathTyped("docs/../../other".into()));
        assert!(matches!(
            pane.update(Message::PathSubmitted),
            Action::Run(_)
        ));
        assert!(!pane.is_editing_path());
        listed(&mut pane, vec![]);
        assert_eq!(pane.location.dir, PathBuf::from("/home/other"));

        pane.update(Message::EditPath);
        pane.update(Message::PathTyped("/nowhere".into()));
        pane.update(Message::PathSubmitted);
        let generation = pane.generation;
        pane.update(Message::Listed {
            generation,
            listing: Err("No such file or directory".into()),
        });
        assert_eq!(pane.location.dir, PathBuf::from("/home/other"));
        assert!(pane.notice.as_ref().unwrap().failed);
    }

    #[test]
    fn the_path_shown_typed_again_reads_nothing_and_the_list_ends_the_typing() {
        let (mut pane, _) = Pane::new(Location::local("/home/user".into()));
        listed(&mut pane, vec![entry("docs", true)]);
        pane.update(Message::EditPath);
        pane.update(Message::PathTyped("/home/user/".into()));
        assert!(matches!(pane.update(Message::PathSubmitted), Action::None));
        assert!(!pane.is_editing_path());

        pane.update(Message::EditPath);
        pane.update(Message::Move(Motion::Down));
        assert!(!pane.is_editing_path());
        pane.update(Message::PathTyped("/late".into()));
        assert!(!pane.is_editing_path(), "the field is gone");
    }

    #[test]
    fn a_listing_overtaken_by_a_newer_request_is_dropped() {
        let (mut pane, _) = Pane::new(Location::local("/home/user".into()));
        listed(&mut pane, vec![entry("docs", true)]);
        pane.update(Message::Pressed(1));
        pane.update(Message::Enter);
        let overtaken = pane.generation;
        pane.update(Message::Parent);
        pane.update(Message::Listed {
            generation: overtaken,
            listing: Ok(vec![entry("inside", false)]),
        });
        assert_eq!(pane.location.dir, PathBuf::from("/home/user"));
        assert_eq!(names(&pane), ["docs"]);
    }

    #[test]
    fn a_reload_keeps_the_selection_that_is_still_there() {
        let mut pane = pane_with_files(3);
        pane.update(Message::Pressed(1));
        pane.update(Message::Select { advance: true });
        pane.update(Message::Select { advance: true });
        assert_eq!(pane.cursor, 3);
        assert_eq!(pane.summary(), "Selected: 2, 20 bytes");

        pane.update(Message::Reload);
        listed(
            &mut pane,
            vec![entry("file-01", false), entry("file-02", false)],
        );
        assert_eq!(pane.selected.len(), 1);
        assert!(pane.selected.contains(OsStr::new("file-01")));
        assert_eq!(pane.entry_at(pane.cursor).unwrap().name, "file-02");
    }

    /// The names selected, in the order of the list.
    fn selected(pane: &Pane) -> Vec<&str> {
        names(pane)
            .into_iter()
            .filter(|name| pane.selected.contains(OsStr::new(name)))
            .collect()
    }

    fn click(pane: &mut Pane, row: usize, toggle: bool, range: bool) {
        pane.hold(Held { toggle, range });
        pane.update(Message::Pressed(row));
    }

    // Row 0 is `..`, so file-00 is on row 1.

    #[test]
    fn a_click_alone_leaves_only_the_cursor() {
        let mut pane = pane_with_files(5);
        pane.update(Message::SelectAll);
        assert_eq!(selected(&pane).len(), 5);
        click(&mut pane, 3, false, false);
        assert!(pane.selected.is_empty());
        assert_eq!(pane.cursor, 3);
        assert_eq!(pane.marked()[0].name, "file-02");
    }

    #[test]
    fn a_click_with_ctrl_puts_the_row_in_or_takes_it_out() {
        let mut pane = pane_with_files(5);
        click(&mut pane, 1, false, false);
        click(&mut pane, 3, true, false);
        assert_eq!(
            selected(&pane),
            ["file-00", "file-02"],
            "the clicked row stays in"
        );
        click(&mut pane, 5, true, false);
        click(&mut pane, 3, true, false);
        assert_eq!(selected(&pane), ["file-00", "file-04"]);
        assert_eq!(pane.cursor, 3);

        // From the `..` row there is nothing to keep in.
        let mut pane = pane_with_files(5);
        click(&mut pane, 2, true, false);
        assert_eq!(selected(&pane), ["file-01"]);
    }

    #[test]
    fn a_click_with_shift_selects_from_the_row_clicked_before() {
        let mut pane = pane_with_files(8);
        click(&mut pane, 3, false, false);
        click(&mut pane, 6, false, true);
        assert_eq!(
            selected(&pane),
            ["file-02", "file-03", "file-04", "file-05"]
        );
        // Another one is from the same row, not from the last.
        click(&mut pane, 1, false, true);
        assert_eq!(selected(&pane), ["file-00", "file-01", "file-02"]);
        assert_eq!(pane.cursor, 1);

        // With Ctrl too, the range joins what is selected.
        click(&mut pane, 8, true, false);
        click(&mut pane, 7, true, true);
        assert_eq!(
            selected(&pane),
            ["file-00", "file-01", "file-02", "file-06", "file-07"]
        );

        // Up to the top, the `..` row stays out.
        click(&mut pane, 2, false, false);
        click(&mut pane, 0, false, true);
        assert_eq!(selected(&pane), ["file-00", "file-01"]);
    }

    #[test]
    fn shift_with_a_cursor_key_selects_from_where_it_began() {
        let mut pane = pane_with_files(8);
        pane.update(Message::Move(Motion::Down));
        pane.update(Message::Move(Motion::Down));
        pane.update(Message::Extend(Motion::Down));
        pane.update(Message::Extend(Motion::Down));
        assert_eq!(selected(&pane), ["file-01", "file-02", "file-03"]);
        pane.update(Message::Extend(Motion::Up));
        assert_eq!(selected(&pane), ["file-01", "file-02"]);
        pane.update(Message::Extend(Motion::Home));
        assert_eq!(selected(&pane), ["file-00", "file-01"]);
        pane.update(Message::Extend(Motion::End));
        assert_eq!(selected(&pane).len(), 7, "from file-01 to the last");

        // A move without Shift keeps what is selected, and the next range starts anew.
        pane.update(Message::Move(Motion::Home));
        pane.update(Message::Move(Motion::Down));
        assert_eq!(selected(&pane).len(), 7);
        pane.update(Message::Extend(Motion::Down));
        assert_eq!(selected(&pane), ["file-00", "file-01"]);
    }

    #[test]
    fn all_is_selected_at_once_and_let_go_at_once() {
        let mut pane = pane_with_files(3);
        pane.update(Message::SelectAll);
        assert_eq!(selected(&pane), ["file-00", "file-01", "file-02"]);
        assert_eq!(pane.summary(), "Selected: 3, 30 bytes");
        pane.update(Message::Deselect);
        assert!(pane.selected.is_empty());

        pane.update(Message::SelectAll);
        pane.update(Message::PressedBeside);
        assert!(pane.selected.is_empty());
    }

    #[test]
    fn typing_takes_the_cursor_to_the_name() {
        let (mut pane, _) = Pane::new(Location::local("/home/user".into()));
        let names = ["Makefile", "main.rs", "map.txt", "notes.md", "old-map.txt"];
        listed(
            &mut pane,
            names.iter().map(|name| entry(name, false)).collect(),
        );
        let under_cursor = |pane: &Pane| pane.cursor_entry().unwrap().name.clone();
        let search = |pane: &mut Pane, typed: &str| pane.update(Message::Search(typed.into()));

        search(&mut pane, "m");
        assert_eq!(under_cursor(&pane), "main.rs", "the case does not count");
        search(&mut pane, "A");
        search(&mut pane, "p");
        assert_eq!(under_cursor(&pane), "map.txt");
        assert_eq!(pane.search.as_deref(), Some("mAp"));

        // Nothing has `mapx` in its name: the character is not taken.
        search(&mut pane, "x");
        assert_eq!(pane.search.as_deref(), Some("mAp"));

        pane.update(Message::SearchBack);
        pane.update(Message::SearchStep(true));
        assert_eq!(
            under_cursor(&pane),
            "main.rs",
            "round the end, to the first"
        );
        pane.update(Message::SearchStep(false));
        assert_eq!(under_cursor(&pane), "map.txt");
        assert!(pane.is_searching());

        pane.update(Message::Move(Motion::Down));
        assert!(!pane.is_searching(), "another key ends the search");

        // Where no name begins with it, one that has it anywhere.
        search(&mut pane, "-map");
        assert_eq!(under_cursor(&pane), "old-map.txt");
        pane.update(Message::SearchBack);
        pane.update(Message::SearchBack);
        pane.update(Message::SearchBack);
        pane.update(Message::SearchBack);
        assert!(!pane.is_searching());
    }

    #[test]
    fn hidden_entries_can_be_left_out_of_the_list() {
        let (mut pane, _) = Pane::new(Location::local("/home/user".into()));
        let listing = || {
            vec![
                entry(".cache", true),
                entry(".profile", false),
                entry("notes.txt", false),
                entry("work", true),
            ]
        };
        listed(&mut pane, listing());
        pane.update(Message::SelectAll);
        pane.update(Message::Move(Motion::End));
        assert_eq!(pane.cursor_entry().unwrap().name, "notes.txt");

        pane.show_hidden(false);
        assert_eq!(names(&pane), ["work", "notes.txt"]);
        assert_eq!(pane.cursor_entry().unwrap().name, "notes.txt");
        assert_eq!(pane.selected.len(), 2, "what is not seen is not selected");
        assert_eq!(pane.summary(), "Selected: 2, 10 bytes");
        assert!(
            pane.holds(OsStr::new(".profile")),
            "it is still in the folder"
        );
        assert_eq!(pane.count_held(&[entry(".cache", true)]), 1);

        // The next listing is cut the same way.
        pane.update(Message::Reload);
        listed(&mut pane, listing());
        assert_eq!(names(&pane), ["work", "notes.txt"]);

        pane.show_hidden(true);
        assert_eq!(names(&pane), [".cache", "work", ".profile", "notes.txt"]);
        assert_eq!(pane.cursor_entry().unwrap().name, "notes.txt");
    }

    #[test]
    fn the_parent_row_cannot_be_selected() {
        let mut pane = pane_with_files(2);
        pane.update(Message::Select { advance: false });
        assert!(pane.selected.is_empty());
        pane.update(Message::Pressed(1));
        pane.update(Message::Select { advance: false });
        pane.update(Message::Select { advance: false });
        assert!(pane.selected.is_empty());
    }

    #[test]
    fn numbers_are_grouped_in_threes() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1 000");
        assert_eq!(grouped(1234567), "1 234 567");
    }
}
