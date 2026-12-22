//! F3: a file's content, as text, as raw characters or as a hex dump.
//!
//! Binary and hex read only the piece of the file that is on screen, so a file of any
//! size opens at once. Text needs the lines, which takes reading the file: it shows the
//! first [`TEXT_LIMIT`] bytes and says so when the file is longer.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use iced::alignment::Vertical;
use iced::keyboard::{Key, key::Named};
use iced::mouse::ScrollDelta;
use iced::widget::{button, column, container, mouse_area, row, text};
use iced::{Element, Font, Length, Task};

use crate::fs::off_thread;
use crate::pane::grouped;
use crate::theme;
use crate::ui::{here, plain};

const STRIP_HEIGHT: f32 = 40.0;
/// What the page keeps free above and under its rows.
const PAGE_PADDING: f32 = 6.0;
/// What the viewer draws above and under its rows.
const AROUND_ROWS: f32 = 2.0 * STRIP_HEIGHT + 2.0 * PAGE_PADDING;
const ROW_HEIGHT: f32 = 20.0;
const TEXT_SIZE: f32 = 14.0;
/// What text mode reads of a file.
const TEXT_LIMIT: u64 = 4 * 1024 * 1024;
/// What is read to tell a text file from a binary one.
const SNIFF: u64 = 8 * 1024;
/// What binary and hex read around the rows on screen.
const CHUNK: u64 = 256 * 1024;
const HEX_WIDTH: u64 = 16;
const BINARY_WIDTH: u64 = 80;
/// The longest piece of a line that is drawn; Left and Right move it along the line.
const COLUMNS: usize = 400;
const SIDEWAYS: usize = 8;
const WHEEL_ROWS: f32 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Text,
    Binary,
    Hex,
}

impl Mode {
    const ALL: [(Mode, &'static str); 3] = [
        (Mode::Text, "1 Text"),
        (Mode::Binary, "2 Binary"),
        (Mode::Hex, "3 Hex"),
    ];

    /// Bytes in a row, for the modes whose rows are all as long.
    fn width(self) -> Option<u64> {
        match self {
            Self::Text => None,
            Self::Binary => Some(BINARY_WIDTH),
            Self::Hex => Some(HEX_WIDTH),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Head {
    size: u64,
    binary: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    Opened(Result<Head, String>),
    Lines(Result<Arc<Vec<String>>, String>),
    Chunk {
        generation: u64,
        offset: u64,
        bytes: Result<Arc<Vec<u8>>, String>,
    },
    Mode(Mode),
    /// Rows to scroll by, positive towards the start of the file.
    Scrolled(f32),
    Close,
}

pub enum Action {
    None,
    Run(Task<Message>),
    Close,
}

pub struct Viewer {
    title: String,
    path: PathBuf,
    size: u64,
    mode: Mode,
    /// The first row on screen, counted in the rows of the mode.
    top: u64,
    /// Characters of each line that are off the left edge, in text mode.
    left: usize,
    visible_rows: u64,
    scroll_rest: f32,
    opened: bool,
    lines: Option<Arc<Vec<String>>>,
    lines_asked: bool,
    chunk_offset: u64,
    chunk: Arc<Vec<u8>>,
    /// Tells the chunk asked for last from one a later scroll overtook.
    generation: u64,
    failure: Option<String>,
}

impl Viewer {
    /// `path` is on the local disk; `title` is what the user knows the file as.
    pub fn open(title: String, path: PathBuf, height: f32) -> (Self, Task<Message>) {
        let mut viewer = Self {
            title,
            path: path.clone(),
            size: 0,
            mode: Mode::Text,
            top: 0,
            left: 0,
            visible_rows: 1,
            scroll_rest: 0.0,
            opened: false,
            lines: None,
            lines_asked: false,
            chunk_offset: 0,
            chunk: Arc::default(),
            generation: 0,
            failure: None,
        };
        viewer.set_height(height);
        let task = Task::perform(off_thread(move || sniff(&path)), Message::Opened);
        (viewer, task)
    }

    pub fn set_height(&mut self, height: f32) {
        let body = height - AROUND_ROWS;
        self.visible_rows = (body / ROW_HEIGHT).floor().max(1.0) as u64;
        self.top = self.top.min(self.top_limit());
    }

    pub fn update(&mut self, message: Message) -> Action {
        match message {
            Message::Opened(Ok(head)) => {
                self.opened = true;
                self.size = head.size;
                self.mode = if head.binary { Mode::Hex } else { Mode::Text };
                self.load()
            }
            Message::Opened(Err(err)) | Message::Lines(Err(err)) => {
                self.failure = Some(err);
                Action::None
            }
            Message::Lines(Ok(lines)) => {
                self.lines = Some(lines);
                self.top = self.top.min(self.top_limit());
                Action::None
            }
            Message::Chunk {
                generation,
                offset,
                bytes,
            } => {
                if generation == self.generation {
                    match bytes {
                        Ok(bytes) => {
                            self.chunk_offset = offset;
                            self.chunk = bytes;
                        }
                        Err(err) => self.failure = Some(err),
                    }
                }
                Action::None
            }
            Message::Mode(mode) => self.set_mode(mode),
            Message::Scrolled(rows) => {
                self.scroll_rest += rows;
                let whole = self.scroll_rest.trunc();
                self.scroll_rest -= whole;
                self.scroll_to((self.top as f64 - f64::from(whole)).max(0.0) as u64)
            }
            Message::Close => Action::Close,
        }
    }

    pub fn key(&mut self, key: &Key) -> Action {
        let page = self.visible_rows.saturating_sub(1).max(1);
        match key.as_ref() {
            Key::Named(Named::Escape | Named::F3) | Key::Character("q" | "Q") => Action::Close,
            Key::Character("1") => self.set_mode(Mode::Text),
            Key::Character("2") => self.set_mode(Mode::Binary),
            Key::Character("3") => self.set_mode(Mode::Hex),
            Key::Named(Named::ArrowUp) => self.scroll_to(self.top.saturating_sub(1)),
            Key::Named(Named::ArrowDown) => self.scroll_to(self.top + 1),
            Key::Named(Named::PageUp) => self.scroll_to(self.top.saturating_sub(page)),
            Key::Named(Named::PageDown | Named::Space) => self.scroll_to(self.top + page),
            Key::Named(Named::Home) => self.scroll_to(0),
            Key::Named(Named::End) => self.scroll_to(u64::MAX),
            Key::Named(Named::ArrowLeft) => {
                self.left = self.left.saturating_sub(SIDEWAYS);
                Action::None
            }
            Key::Named(Named::ArrowRight) => {
                if self.mode == Mode::Text {
                    self.left += SIDEWAYS;
                }
                Action::None
            }
            _ => Action::None,
        }
    }

    /// The mode changes and the place in the file stays, where both modes count bytes.
    fn set_mode(&mut self, mode: Mode) -> Action {
        if mode == self.mode || !self.opened {
            return Action::None;
        }
        let at = self.mode.width().map_or(0, |width| self.top * width);
        self.mode = mode;
        self.left = 0;
        self.top = mode.width().map_or(0, |width| at / width);
        self.top = self.top.min(self.top_limit());
        self.load()
    }

    fn scroll_to(&mut self, top: u64) -> Action {
        self.top = top.min(self.top_limit());
        self.load()
    }

    fn row_count(&self) -> u64 {
        match self.mode.width() {
            Some(width) => self.size.div_ceil(width),
            None => self.lines.as_ref().map_or(0, |lines| lines.len() as u64),
        }
    }

    fn top_limit(&self) -> u64 {
        self.row_count().saturating_sub(self.visible_rows)
    }

    /// The bytes of the rows on screen, in binary and hex.
    fn wanted(&self) -> Option<(u64, u64)> {
        let width = self.mode.width()?;
        let start = self.top * width;
        let end = ((self.top + self.visible_rows) * width).min(self.size);
        (start < end).then_some((start, end))
    }

    fn held(&self, start: u64, end: u64) -> Option<&[u8]> {
        let from = usize::try_from(start.checked_sub(self.chunk_offset)?).ok()?;
        let to = usize::try_from(end - self.chunk_offset).ok()?;
        self.chunk.get(from..to)
    }

    /// Asks for what the mode shows and is not here yet.
    fn load(&mut self) -> Action {
        match self.next_read() {
            Some(read) => Action::Run(read.task(self.path.clone())),
            None => Action::None,
        }
    }

    fn next_read(&mut self) -> Option<Fetch> {
        if self.failure.is_some() || !self.opened {
            return None;
        }
        let Some((start, end)) = self.wanted() else {
            if self.mode == Mode::Text && !self.lines_asked {
                self.lines_asked = true;
                return Some(Fetch::Lines);
            }
            return None;
        };
        if self.held(start, end).is_some() {
            return None;
        }
        // Some of what is above comes along, so that a step back is on screen at once.
        self.generation += 1;
        Some(Fetch::Chunk {
            generation: self.generation,
            offset: start.saturating_sub(CHUNK / 4),
        })
    }

    fn rows(&self) -> Vec<String> {
        let rows = self.top..self.row_count().min(self.top + self.visible_rows);
        match self.mode {
            Mode::Text => {
                let lines = self.lines.as_deref().map_or(&[][..], Vec::as_slice);
                rows.filter_map(|row| lines.get(row as usize))
                    .map(|line| line.chars().skip(self.left).take(COLUMNS).collect())
                    .collect()
            }
            Mode::Binary => rows.map(|row| self.byte_row(row, binary_row)).collect(),
            Mode::Hex => rows
                .map(|row| self.byte_row(row, |bytes| hex_row(row * HEX_WIDTH, bytes)))
                .collect(),
        }
    }

    /// Empty while the row's bytes are being read.
    fn byte_row(&self, row: u64, format: impl Fn(&[u8]) -> String) -> String {
        let width = self.mode.width().unwrap_or(1);
        let start = row * width;
        let end = (start + width).min(self.size);
        self.held(start, end).map(format).unwrap_or_default()
    }

    fn status(&self) -> String {
        if let Some(failure) = &self.failure {
            return failure.clone();
        }
        if !self.opened {
            return "Reading".to_owned();
        }
        let size = format!("{} bytes", grouped(self.size));
        match self.mode.width() {
            Some(width) => format!("{size}, at {}", grouped((self.top * width).min(self.size))),
            None if self.lines.is_none() => format!("{size}, reading"),
            None if self.size > TEXT_LIMIT => {
                format!("{size}, text shows the first {} only", grouped(TEXT_LIMIT))
            }
            None => format!(
                "{size}, line {} of {}",
                self.top + 1,
                self.row_count().max(1)
            ),
        }
    }

    /// Does the reading that is asked for, on the calling thread, until nothing is left
    /// to read: what the tasks do while the app runs.
    #[cfg(test)]
    pub fn settle(&mut self) {
        if !self.opened {
            let head = sniff(&self.path).map_err(|err| err.to_string());
            self.update(Message::Opened(head));
        }
        // `update` asked for the first read and its task was dropped: ask again.
        self.lines_asked = false;
        self.generation += 1;
        self.chunk = Arc::default();
        while let Some(read) = self.next_read() {
            let message = read.run(&self.path);
            self.update(message);
        }
    }
}

/// A piece of the file to read off the UI thread.
enum Fetch {
    Lines,
    Chunk { generation: u64, offset: u64 },
}

impl Fetch {
    fn task(self, path: PathBuf) -> Task<Message> {
        match self {
            Self::Lines => Task::perform(
                off_thread(move || read_lines(&path).map(Arc::new)),
                Message::Lines,
            ),
            Self::Chunk { generation, offset } => Task::perform(
                off_thread(move || read_at(&path, offset, CHUNK).map(Arc::new)),
                move |bytes| Message::Chunk {
                    generation,
                    offset,
                    bytes,
                },
            ),
        }
    }

    #[cfg(test)]
    fn run(self, path: &Path) -> Message {
        match self {
            Self::Lines => Message::Lines(
                read_lines(path)
                    .map(Arc::new)
                    .map_err(|err| err.to_string()),
            ),
            Self::Chunk { generation, offset } => Message::Chunk {
                generation,
                offset,
                bytes: read_at(path, offset, CHUNK)
                    .map(Arc::new)
                    .map_err(|err| err.to_string()),
            },
        }
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Viewer {
    pub fn view(&self) -> Element<'_, Message> {
        let status = plain(self.status()).style(|theme: &iced::Theme| text::Style {
            color: Some(theme::muted(theme)),
        });
        let header = strip(
            row![plain(self.title.as_str()).width(Length::Fill), status]
                .spacing(16)
                .into(),
        );
        let rows = column(self.rows().into_iter().map(|line| {
            container(plain(line).font(Font::MONOSPACE).size(TEXT_SIZE))
                .height(ROW_HEIGHT)
                .align_y(Vertical::Center)
                .into()
        }));
        let body = mouse_area(
            container(rows)
                .height(Length::Fill)
                .width(Length::Fill)
                .padding([PAGE_PADDING, 12.0])
                .clip(true)
                .style(|theme| theme::side(theme, false)),
        )
        .on_scroll(|delta| {
            Message::Scrolled(match delta {
                ScrollDelta::Lines { y, .. } => y * WHEEL_ROWS,
                ScrollDelta::Pixels { y, .. } => y / ROW_HEIGHT,
            })
        });
        let modes = Mode::ALL.iter().map(|(mode, label)| {
            here(
                key_button(label)
                    .style(theme::picked_button(*mode == self.mode))
                    .on_press(Message::Mode(*mode)),
            )
        });
        let close = here(
            key_button("Esc Close")
                .style(theme::other_button)
                .on_press(Message::Close),
        );
        let footer = strip(row(modes.chain([close])).spacing(6).into());
        container(column![header, body, footer])
            .padding([0.0, 8.0])
            .style(theme::window)
            .into()
    }
}

fn key_button<'a>(label: &'a str) -> button::Button<'a, Message> {
    button(text(label).size(13)).padding([5.0, 12.0])
}

fn strip<'a>(content: Element<'a, Message>) -> Element<'a, Message> {
    container(content)
        .height(STRIP_HEIGHT)
        .width(Length::Fill)
        .padding([0.0, 4.0])
        .align_y(Vertical::Center)
        .clip(true)
        .into()
}

fn sniff(path: &Path) -> io::Result<Head> {
    let metadata = fs::metadata(path)?;
    // A pipe or a device would be read without an end.
    if !metadata.is_file() {
        return Err(io::Error::other("Only a regular file can be viewed"));
    }
    let start = read_at(path, 0, SNIFF)?;
    Ok(Head {
        size: metadata.len(),
        binary: start.contains(&0),
    })
}

fn read_at(path: &Path, offset: u64, length: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(length).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_lines(path: &Path) -> io::Result<Vec<String>> {
    let bytes = read_at(path, 0, TEXT_LIMIT)?;
    Ok(String::from_utf8_lossy(&bytes)
        .split('\n')
        .map(clean)
        .collect())
}

/// A line as it is drawn: tabs become spaces, and what has no shape becomes a dot.
fn clean(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for character in line.chars() {
        match character {
            '\t' => out.push_str("    "),
            '\r' => {}
            character if character.is_control() => out.push('.'),
            character => out.push(character),
        }
    }
    out
}

fn printable(byte: u8) -> char {
    if byte.is_ascii_graphic() || byte == b' ' {
        char::from(byte)
    } else {
        '.'
    }
}

fn binary_row(bytes: &[u8]) -> String {
    bytes.iter().copied().map(printable).collect()
}

/// `00000010  48 65 6c 6c 6f 20 77 6f  72 6c 64 0a              |Hello world.|`
fn hex_row(offset: u64, bytes: &[u8]) -> String {
    let mut out = format!("{offset:08x} ");
    for index in 0..HEX_WIDTH as usize {
        if index % 8 == 0 {
            out.push(' ');
        }
        match bytes.get(index) {
            Some(byte) => out.push_str(&format!("{byte:02x} ")),
            None => out.push_str("   "),
        }
    }
    out.push_str(" |");
    out.extend(bytes.iter().copied().map(printable));
    out.push('|');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    const HEIGHT: f32 = AROUND_ROWS + 4.0 * ROW_HEIGHT;

    fn viewer(dir: &TestDir, content: &[u8]) -> Viewer {
        let path = dir.path().join("file");
        fs::write(&path, content).unwrap();
        let (mut viewer, _) = Viewer::open("file".into(), path, HEIGHT);
        viewer.settle();
        viewer
    }

    fn key(viewer: &mut Viewer, key: Key) {
        viewer.key(&key);
        viewer.settle();
    }

    fn character(viewer: &mut Viewer, character: &str) {
        key(viewer, Key::Character(character.into()));
    }

    #[test]
    fn a_hex_row_has_the_offset_the_bytes_and_the_characters() {
        assert_eq!(
            hex_row(16, b"Hello world\n"),
            "00000010  48 65 6c 6c 6f 20 77 6f  72 6c 64 0a              |Hello world.|"
        );
        assert_eq!(
            hex_row(0, b"0123456789abcdef"),
            "00000000  30 31 32 33 34 35 36 37  38 39 61 62 63 64 65 66  |0123456789abcdef|"
        );
    }

    #[test]
    fn a_text_file_opens_as_text_and_scrolls_within_its_lines() {
        let dir = TestDir::new();
        let mut viewer = viewer(&dir, b"one\ntwo\tx\r\nthree\nfour\nfive\nsix");
        assert_eq!(viewer.mode, Mode::Text);
        assert_eq!(viewer.rows(), ["one", "two    x", "three", "four"]);

        key(&mut viewer, Key::Named(Named::End));
        assert_eq!(viewer.rows(), ["three", "four", "five", "six"]);
        key(&mut viewer, Key::Named(Named::ArrowDown));
        assert_eq!(viewer.top, 2);
        key(&mut viewer, Key::Named(Named::ArrowRight));
        assert_eq!(viewer.rows(), ["", "", "", ""]);
        key(&mut viewer, Key::Named(Named::ArrowLeft));
        assert_eq!(viewer.status(), "30 bytes, line 3 of 6");
    }

    #[test]
    fn a_file_with_a_zero_byte_opens_as_hex() {
        let dir = TestDir::new();
        let mut viewer = viewer(&dir, b"\x7fELF\x00\x01binary");
        assert_eq!(viewer.mode, Mode::Hex);
        assert_eq!(
            viewer.rows(),
            ["00000000  7f 45 4c 46 00 01 62 69  6e 61 72 79              |.ELF..binary|"]
        );
        character(&mut viewer, "2");
        assert_eq!(viewer.rows(), [".ELF..binary"]);
        character(&mut viewer, "1");
        assert_eq!(viewer.rows(), [".ELF..binary"]);
    }

    #[test]
    fn a_change_of_mode_keeps_the_place_in_the_file() {
        let dir = TestDir::new();
        let content: Vec<u8> = (0..2000u32).map(|n| (n % 251) as u8).collect();
        let mut viewer = viewer(&dir, &content);
        assert_eq!(viewer.mode, Mode::Hex);
        for _ in 0..10 {
            key(&mut viewer, Key::Named(Named::ArrowDown));
        }
        assert!(viewer.rows()[0].starts_with("000000a0  a0 a1"));
        character(&mut viewer, "2");
        assert_eq!(viewer.top, 2);
        character(&mut viewer, "3");
        assert_eq!(viewer.top, 10);
        key(&mut viewer, Key::Named(Named::End));
        assert_eq!(viewer.top, 125 - 4);
        assert!(viewer.rows()[3].starts_with("000007c0  "));
    }

    #[test]
    fn a_large_file_is_read_a_piece_at_a_time() {
        let dir = TestDir::new();
        let content = vec![0u8; 3 * CHUNK as usize];
        let mut viewer = viewer(&dir, &content);
        assert_eq!(viewer.chunk.len() as u64, CHUNK);
        key(&mut viewer, Key::Named(Named::End));
        assert!(viewer.chunk_offset > CHUNK);
        assert!(viewer.rows()[3].starts_with("000bfff0  00 00"));
        assert_eq!(viewer.status(), "786 432 bytes, at 786 368");
    }

    #[test]
    fn what_is_no_regular_file_is_refused() {
        let dir = TestDir::new();
        let (mut viewer, _) = Viewer::open("dir".into(), dir.path().to_owned(), HEIGHT);
        viewer.settle();
        assert_eq!(viewer.status(), "Only a regular file can be viewed");
    }

    #[test]
    fn escape_q_and_f3_close() {
        let dir = TestDir::new();
        let mut viewer = viewer(&dir, b"text");
        for key in [
            Key::Named(Named::Escape),
            Key::Named(Named::F3),
            Key::Character("q".into()),
        ] {
            assert!(matches!(viewer.key(&key), Action::Close));
        }
    }
}
