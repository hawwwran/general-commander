//! The window: two sides, each with its tabs of panes, one side active, the keys that
//! drive them and what is asked or shown over them.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use iced::alignment::Vertical;
use iced::event::{self, Event};
use iced::keyboard::{
    self, Key, Modifiers,
    key::{Code, Named, Physical},
};
use iced::widget::{button, center, column, container, opaque, row, stack, text, toggler};
use iced::{Element, Length, Point, Size, Subscription, Task, mouse, window};

use crate::clipboard;
use crate::connect::{self, Plan, Protocol};
use crate::dialog::{self, Dialog};
use crate::editor;
use crate::edits::{Edits, Upload};
use crate::filetype;
use crate::find::{self, Finder};
use crate::fs::archive::{self, Archive};
use crate::fs::ftp::{Failure, Fingerprint, Security};
use crate::fs::sftp;
use crate::fs::{self, Entry, Location};
use crate::launcher;
use crate::menu::{self, Menu};
use crate::netrc::Netrc;
use crate::ops::{self, Existing, Job, Tracker, Transfer};
use crate::pane::{self, Motion};
use crate::queue::{self, Queue};
use crate::scratch;
use crate::session::{self, Session};
use crate::tabs::{self, Tabs};
use crate::theme;
use crate::trust::Trust;
use crate::ui::{here, plain};
use crate::viewer::{self, Viewer};

const BAR_HEIGHT: f32 = 44.0;
/// What is left free around the sides and between them.
const MARGIN: f32 = 8.0;
/// How often the progress of a job is drawn again.
const TICK: Duration = Duration::from_millis(150);
/// How often the copies of remote files in the editor are looked at for a save.
const EDITS_TICK: Duration = Duration::from_secs(1);

/// The bar under the panes: what its buttons say and the key each one stands for.
const BAR: [(&str, &str, Named); 6] = [
    ("F3", "View", Named::F3),
    ("F4", "Edit", Named::F4),
    ("F5", "Copy", Named::F5),
    ("F6", "Move", Named::F6),
    ("F7", "New folder", Named::F7),
    ("F8", "Delete", Named::F8),
];
/// The buttons for the keys that go with Ctrl.
const BAR_CTRL: [(&str, &str, &str); 3] = [
    ("Ctrl+F", "Connect", "f"),
    ("Ctrl+D", "Disconnect", "d"),
    ("Ctrl+T", "New tab", "t"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Pane(Side, tabs::Message),
    /// A key pressed in that window, with the text it types, if it types any.
    Key(window::Id, Key, Modifiers, Option<String>),
    /// A click on the bar, which stands for the key.
    Bar(Key, Modifiers),
    Menu(menu::Message),
    /// What unpacking an archive copies, and where to.
    Unpacking(Result<(Location, Vec<Entry>, Location), String>),
    /// The text of the clipboard, for a paste into the active side.
    Clipboard(Option<String>),
    /// The files a pasted text names, with their folder.
    Pasting(Result<(Location, Vec<Entry>), String>),
    WindowOpened(window::Id),
    WindowResized(window::Id, Size),
    WindowClosed(window::Id),
    /// The size of the window with the panes.
    Resized(Size),
    Queue(queue::Message),
    /// The modifier keys held from now on.
    Held(Modifiers),
    Launched(Side, Result<(), String>),
    Dialog(dialog::Message),
    Viewer(viewer::Message),
    /// A folder was made or an entry renamed in the pane; the name is what it is now.
    Changed(Side, Result<OsString, String>),
    /// A file was made in that folder, or was found there, for the editor to open.
    Made(Side, Location, Result<OsString, String>),
    JobDone(Result<(), String>),
    /// The folder of that side was compared with the other side's: both as they were
    /// then, what was found, and the entries of the first to bring the second up to
    /// date with.
    Compared(
        Side,
        [Location; 2],
        Result<(ops::Comparison, Vec<Entry>), String>,
    ),
    Find(find::Message),
    /// What to do with the file the running job asks about.
    Clash(Existing),
    ClashForRest(bool),
    CancelJob,
    /// The login the attempt of that number ended with.
    Connected(u64, Result<Location, Failure>),
    CancelConnect,
    /// The remote file being waited for is on the local disk, or is not.
    Fetched(Result<(), String>),
    EditsTick,
    /// A file saved in the editor is back in its folder on the server, or is not.
    Uploaded(String, Result<Location, String>),
    Tick,
    /// Whether the desktop is set to light or to dark.
    Mode(iced::theme::Mode),
    #[cfg(feature = "tasket")]
    Probe(tasket_probe::Message),
}

/// What is over the panes and takes the keys.
enum Modal {
    Ask(Dialog, Pending),
    Working(Working),
    Connecting(Connecting),
    /// Takes the whole window, not a box over it.
    Viewing(Box<Viewer>),
    /// Alt+F7, with the side whose folder is searched.
    Finding(Side, Finder),
    /// A right click, for the active side: on an entry of it, or on its folder.
    Menu(Menu, bool),
}

/// Where the pointer is in the window it is over. Kept here and not in the app: the
/// app would be told of every move of the mouse, and drawn again for each, to know
/// one thing, where a menu opens.
static POINTER: Mutex<Point> = Mutex::new(Point::ORIGIN);

fn pointer_moved(event: Event, _: event::Status, _: window::Id) -> Option<Message> {
    if let Event::Mouse(mouse::Event::CursorMoved { position }) = event {
        *POINTER.lock().unwrap_or_else(PoisonError::into_inner) = position;
    }
    None
}

/// What F5 and F6 do with what is marked.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Carry {
    Copy,
    Move,
}

/// What F2 does on the question before a job, in place of its answers.
enum Background {
    /// The job goes to the queue, with what it is done to in a few words.
    Job(String, Job),
    /// Files are in the way of a copy or a move to that side's folder. Nobody is in
    /// front of the queue to be asked at each of them, so it is asked once more what
    /// to do with all.
    Ask(Carry, Location, Vec<Entry>, Side),
}

/// What the answer to a dialog sets off.
enum Pending {
    /// A job for each button that does not cancel.
    Jobs(Vec<Job>),
    /// A job for each answer, and after them the button F2 stands for.
    JobsOrQueue(Vec<Job>, Background),
    /// A job for the queue for each button that does not cancel, with what it is done
    /// to in a few words.
    Queue(String, Vec<Job>),
    NewFolder(Side),
    NewFile(Side),
    /// The permission bits to give those entries of the side's folder.
    Mode(Side, Vec<Entry>),
    Rename(Side, OsString),
    /// The server to connect the pane to, with the logins `.netrc` knows.
    Connect(Side, Netrc),
    Password(Side, Plan),
    /// Whether to log in without encryption, after encryption failed.
    Unencrypted(Side, Plan),
    /// Whether to take the certificate of that fingerprint for the server's.
    Trust(Side, Plan, Fingerprint),
}

/// A remote file being copied to the local disk, and what it is wanted for.
#[derive(Clone)]
struct Fetch {
    then: Then,
    side: Side,
    /// The folder the file is in.
    home: Location,
    remote: PathBuf,
    copy: PathBuf,
}

impl Fetch {
    fn run(&self, tracker: &Tracker) -> std::io::Result<()> {
        ops::fetch(&*self.home.backend, &self.remote, &self.copy, tracker)
    }
}

#[derive(Debug, Clone, Copy)]
enum Then {
    View,
    Edit,
    Open,
    /// The copy is an archive, to go into.
    Browse,
}

struct Connecting {
    /// Tells this login from one the user gave up on, which may still answer.
    attempt: u64,
    side: Side,
    plan: Plan,
    security: Security,
}

struct Working {
    verb: &'static str,
    tracker: Arc<Tracker>,
    /// For a download of one file, in place of a job: what it is and what it is for.
    fetch: Option<Fetch>,
    /// The answer to a file that is there already is for all that follow too.
    for_rest: bool,
    /// The job, to offer it again should it stop half way.
    job: Option<Job>,
}

pub struct App {
    /// The tabs of the left and of the right side; of each, one is shown.
    panes: [Tabs; 2],
    active: Side,
    modal: Option<Modal>,
    window_height: f32,
    window_width: f32,
    /// What Copy took last, with the text that went to the clipboard for it: a
    /// paste of that text is a paste of these, also where they are on no disk.
    copied: Option<(String, Location, Vec<Entry>)>,
    dark: bool,
    connect_attempts: u64,
    /// The `.netrc` the logins are read from, each time a connection is asked for.
    netrc: Option<PathBuf>,
    trust: Trust,
    /// The host keys accepted for SSH servers.
    host_keys: Trust,
    /// The user's SSH files; none of them in a test.
    ssh: sftp::Means,
    session: session::Store,
    edits: Edits,
    queue: Queue,
    /// The keys that change what a click selects.
    held: pane::Held,
    /// The window with the panes; none in a test, and once it is closed while the
    /// queue still copies.
    main_window: Option<window::Id>,
    queue_window: Option<window::Id>,
    #[cfg(feature = "tasket")]
    probe: tasket_probe::Probe,
}

impl App {
    /// With the tabs of the last run. Without one, the left pane starts where the app
    /// was started from and the right one at home.
    pub fn boot() -> (Self, Task<Message>) {
        let (mut app, tasks) = Self::starting(session::Store::of_user());
        app.netrc = Netrc::path();
        app.trust = Trust::of_user();
        app.host_keys = Trust::of_user_host_keys();
        app.ssh = sftp::Means::of_user();
        filetype::follow_desktop();
        let (window, opened) = window::open(window_settings(Size::new(1100.0, 700.0)));
        app.main_window = Some(window);
        (app, Task::batch([tasks, opened.discard()]))
    }

    /// Without the user's `.netrc` and trusted certificates.
    pub fn starting(session: session::Store) -> (Self, Task<Message>) {
        let last = session.last();
        let show_hidden = last.as_ref().is_none_or(|last| last.show_hidden);
        let ((left, list_left), (right, list_right), active) = match last {
            Some(last) => (
                Tabs::restored(&last.sides[0]),
                Tabs::restored(&last.sides[1]),
                last.active,
            ),
            None => {
                let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
                let started_in = std::env::current_dir().unwrap_or_else(|_| home.clone());
                (
                    Tabs::new(Location::local(started_in)),
                    Tabs::new(Location::local(home)),
                    0,
                )
            }
        };
        let mut app = Self::with(left, right);
        app.show_hidden(show_hidden);
        if active == Side::Right.index() {
            app.active = Side::Right;
        }
        app.session = session;
        let tasks = Task::batch([
            list_left.map(|message| Message::Pane(Side::Left, message)),
            list_right.map(|message| Message::Pane(Side::Right, message)),
            window::latest()
                .and_then(window::size)
                .map(Message::Resized),
            iced::system::theme().map(Message::Mode),
        ]);
        (app, tasks)
    }

    /// Without the user's `.netrc` and trusted certificates: a test must not depend on
    /// them, show what is in them or add to them.
    #[cfg(test)]
    pub fn showing(left: Location, right: Location) -> Self {
        Self::with(Tabs::new(left).0, Tabs::new(right).0)
    }

    #[cfg(test)]
    pub fn reading_netrc(mut self, path: PathBuf) -> Self {
        self.netrc = Some(path);
        self
    }

    #[cfg(test)]
    pub fn keeping_trust_in(mut self, file: PathBuf) -> Self {
        self.trust = Trust::at(file);
        self
    }

    #[cfg(test)]
    pub fn keeping_host_keys_in(mut self, file: PathBuf) -> Self {
        self.host_keys = Trust::at(file);
        self
    }

    fn with(left: Tabs, right: Tabs) -> Self {
        Self {
            // The right side's bar ends at the corner of the window, where the switch
            // for the whole window is looked for.
            panes: [left, right.with_hidden_switch()],
            active: Side::Left,
            modal: None,
            window_height: 0.0,
            window_width: 0.0,
            copied: None,
            dark: false,
            connect_attempts: 0,
            netrc: None,
            trust: Trust::nowhere(),
            host_keys: Trust::nowhere(),
            ssh: sftp::Means::default(),
            session: session::Store::nowhere(),
            edits: Edits::default(),
            queue: Queue::default(),
            held: pane::Held::default(),
            main_window: None,
            queue_window: None,
            #[cfg(feature = "tasket")]
            probe: tasket_probe::Probe::new(),
        }
    }

    pub fn theme(&self) -> iced::Theme {
        if self.dark {
            theme::dark()
        } else {
            theme::light()
        }
    }

    pub fn theme_of(&self, _window: window::Id) -> iced::Theme {
        self.theme()
    }

    pub fn title(&self, window: window::Id) -> String {
        if self.queue_window == Some(window) {
            "Queue - General Commander".to_owned()
        } else {
            "General Commander".to_owned()
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = vec![
            event::listen_with(key_pressed),
            event::listen_with(modifiers_held),
            event::listen_with(pointer_moved),
            iced::system::theme_changes().map(Message::Mode),
            // The size at boot can be asked for before the window exists, and not every
            // desktop sends a resize when it opens.
            window::open_events().map(Message::WindowOpened),
            window::resize_events().map(|(window, size)| Message::WindowResized(window, size)),
            window::close_events().map(Message::WindowClosed),
        ];
        let finding = matches!(&self.modal, Some(Modal::Finding(_, finder)) if finder.is_running());
        if matches!(self.modal, Some(Modal::Working(_))) || self.queue.is_busy() || finding {
            subscriptions.push(iced::time::every(TICK).map(|_| Message::Tick));
        }
        if !self.edits.is_empty() {
            subscriptions.push(iced::time::every(EDITS_TICK).map(|_| Message::EditsTick));
        }
        #[cfg(feature = "tasket")]
        subscriptions.push(self.probe.subscription().map(Message::Probe));
        Subscription::batch(subscriptions)
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.react(message);
        // After every message, as the folders of the tabs change with many of them;
        // the store writes only when what it keeps is no longer so.
        self.session.keep(Session {
            sides: [self.panes[0].session(), self.panes[1].session()],
            active: self.active.index(),
            show_hidden: self.panes[0].shows_hidden(),
        });
        task
    }

    fn react(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Pane(side, message) => {
                if message.is_click() {
                    self.active = side;
                    self.panes[side.other().index()]
                        .current_mut()
                        .drop_path_edit();
                    self.panes[side.index()].current_mut().hold(self.held);
                }
                self.tabs(side, message)
            }
            Message::Key(window, key, modifiers, typed) => {
                if self.queue_window != Some(window) {
                    self.key(&key, modifiers, typed.as_deref())
                } else if matches!(key, Key::Named(Named::Escape)) {
                    window::close(window)
                } else {
                    Task::none()
                }
            }
            Message::Bar(key, modifiers) => {
                self.drop_path_edits();
                self.key(&key, modifiers, None)
            }
            Message::WindowOpened(window) | Message::WindowResized(window, _)
                if self.queue_window == Some(window) =>
            {
                Task::none()
            }
            Message::WindowOpened(window) => window::size(window).map(Message::Resized),
            Message::WindowClosed(window) => self.window_closed(window),
            Message::Held(modifiers) => {
                self.held = pane::Held {
                    toggle: modifiers.command(),
                    range: modifiers.shift(),
                };
                Task::none()
            }
            Message::Queue(message) => match self.queue.update(message) {
                queue::Action::None => Task::none(),
                queue::Action::Run(task) => task.map(Message::Queue),
                queue::Action::Ended { next, stopped } => {
                    let reread = |side: Side| move |message| Message::Pane(side, message);
                    // A copy that did not get through brings the queue's window
                    // back, unless the user has left the app.
                    let shown = if stopped && self.main_window.is_some() {
                        self.show_queue()
                    } else {
                        Task::none()
                    };
                    Task::batch([
                        next.map(Message::Queue),
                        self.panes[0].reread().map(reread(Side::Left)),
                        self.panes[1].reread().map(reread(Side::Right)),
                        shown,
                        self.exit_when_left(),
                    ])
                }
            },
            Message::WindowResized(_, size) | Message::Resized(size) => {
                self.window_height = size.height;
                self.window_width = size.width;
                let side = Size::new((size.width - 3.0 * MARGIN) / 2.0, size.height - BAR_HEIGHT);
                for tabs in &mut self.panes {
                    tabs.set_size(side);
                }
                if let Some(Modal::Viewing(viewer)) = &mut self.modal {
                    viewer.set_height(size.height);
                }
                Task::none()
            }
            Message::Menu(message) => {
                let Some(Modal::Menu(_, on_entry)) = self.modal else {
                    return Task::none();
                };
                self.modal = None;
                match message {
                    menu::Message::Chosen(item) => self.do_item(item, on_entry),
                    menu::Message::Close => Task::none(),
                }
            }
            // The archive took its time to be read, and something else was started
            // meanwhile: a job that runs is not pushed off the window.
            Message::Unpacking(Ok(_)) | Message::Pasting(Ok(_)) if self.modal.is_some() => {
                let pane = self.panes[self.active.index()].current_mut();
                pane.notify("Not done: something else was started meanwhile".to_owned());
                Task::none()
            }
            Message::Unpacking(Ok((from, entries, to))) => self.start(Job::Copy(Transfer {
                from,
                entries,
                to,
                existing: Existing::Ask,
                resume: false,
            })),
            Message::Clipboard(text) => self.paste(text),
            Message::Pasting(Ok((from, entries))) => {
                self.ask_carry(Carry::Copy, false, from, entries, self.active)
            }
            Message::Unpacking(Err(err)) | Message::Pasting(Err(err)) => {
                self.panes[self.active.index()].current_mut().notify(err);
                Task::none()
            }
            Message::Launched(side, launched) => {
                if let Err(err) = launched {
                    self.panes[side.index()].current_mut().notify(err);
                }
                Task::none()
            }
            Message::Dialog(message) => {
                let Some(Modal::Ask(dialog, _)) = &mut self.modal else {
                    return Task::none();
                };
                let outcome = dialog.update(message);
                self.answer(outcome)
            }
            Message::Viewer(message) => {
                let Some(Modal::Viewing(viewer)) = &mut self.modal else {
                    return Task::none();
                };
                let action = viewer.update(message);
                self.viewer_did(action)
            }
            Message::Changed(side, Ok(name)) => Task::batch([
                self.refresh(side, Some(name)),
                self.refresh(side.other(), None),
            ]),
            Message::Made(side, location, Ok(name)) => Task::batch([
                self.refresh(side, Some(name.clone())),
                self.refresh(side.other(), None),
                self.edit_made(side, &location, &name),
            ]),
            Message::Made(side, _, Err(err)) | Message::Changed(side, Err(err)) => {
                self.panes[side.index()].current_mut().notify(err);
                Task::none()
            }
            Message::JobDone(done) => self.job_done(done),
            Message::Compared(side, compared, found) => self.compared(side, compared, found),
            Message::Find(message) => {
                let Some(Modal::Finding(_, finder)) = &mut self.modal else {
                    return Task::none();
                };
                let action = finder.update(message);
                self.finder_did(action)
            }
            Message::Clash(existing) => {
                if let Some(Modal::Working(working)) = &self.modal {
                    working.tracker.answer(existing, working.for_rest);
                }
                Task::none()
            }
            Message::ClashForRest(for_rest) => {
                if let Some(Modal::Working(working)) = &mut self.modal {
                    working.for_rest = for_rest;
                }
                Task::none()
            }
            Message::CancelJob => {
                if let Some(Modal::Working(working)) = &self.modal {
                    working.tracker.cancel();
                }
                Task::none()
            }
            Message::Connected(attempt, opened) => self.connected(attempt, opened),
            Message::CancelConnect => {
                if matches!(self.modal, Some(Modal::Connecting(_))) {
                    self.modal = None;
                }
                Task::none()
            }
            Message::Fetched(fetched) => self.fetched(fetched),
            Message::EditsTick => Task::batch(self.edits.saved().into_iter().map(upload)),
            Message::Uploaded(name, uploaded) => self.uploaded(name, uploaded),
            Message::Tick => Task::none(),
            Message::Mode(mode) => {
                self.dark = mode == iced::theme::Mode::Dark;
                Task::none()
            }
            #[cfg(feature = "tasket")]
            Message::Probe(message) => self.probe.update(message).map(Message::Probe),
        }
    }

    fn key(&mut self, key: &Key, modifiers: Modifiers, typed: Option<&str>) -> Task<Message> {
        // A modifier is pressed for the key that follows, and is no key of its own:
        // Shift before a capital must not end the search the capital goes on with.
        if matches!(
            key,
            Key::Named(
                Named::Shift
                    | Named::Control
                    | Named::Alt
                    | Named::AltGraph
                    | Named::Super
                    | Named::Meta
                    | Named::CapsLock
                    | Named::NumLock
            )
        ) {
            return Task::none();
        }
        match &mut self.modal {
            Some(Modal::Ask(dialog, _)) => {
                let outcome = dialog.key(key);
                return self.answer(outcome);
            }
            Some(Modal::Working(working)) => {
                match key {
                    Key::Named(Named::Escape) => working.tracker.cancel(),
                    // On a question Enter is the answer that loses nothing; where
                    // nothing is asked, the tracker does not take it.
                    Key::Named(Named::Enter) => {
                        working.tracker.answer(Existing::Skip, working.for_rest);
                    }
                    _ => {}
                }
                return Task::none();
            }
            Some(Modal::Connecting(_)) => {
                if matches!(key, Key::Named(Named::Escape)) {
                    self.modal = None;
                }
                return Task::none();
            }
            Some(Modal::Viewing(viewer)) => {
                let action = viewer.key(key);
                return self.viewer_did(action);
            }
            Some(Modal::Finding(_, finder)) => {
                let action = finder.key(key, modifiers.shift());
                return self.finder_did(action);
            }
            Some(Modal::Menu(menu, _)) => {
                return match menu.key(key) {
                    menu::Outcome::None => Task::none(),
                    menu::Outcome::Close => self.update(Message::Menu(menu::Message::Close)),
                    menu::Outcome::Do(item) => {
                        self.update(Message::Menu(menu::Message::Chosen(item)))
                    }
                };
            }
            None => {}
        }
        // A path is being typed: the field took the keys it knows, and the others,
        // Delete and F8 among them, must not reach the list behind it.
        if self
            .panes
            .iter()
            .any(|tabs| tabs.current().is_editing_path())
        {
            if matches!(key, Key::Named(Named::Escape)) {
                self.drop_path_edits();
            }
            return Task::none();
        }
        if let Some(message) = self.search_key(key, modifiers, typed) {
            return self.pane(self.active, message);
        }
        // Any other key ends the search, also one that never reaches the pane, as Tab
        // and the function keys.
        self.panes[self.active.index()].current_mut().end_search();
        let message = match key.as_ref() {
            Key::Named(Named::Tab) if modifiers.command() => {
                let forward = !modifiers.shift();
                return self.on_tabs(|tabs| tabs.step(forward));
            }
            Key::Character("t" | "T") if modifiers.command() => return self.on_tabs(Tabs::add),
            Key::Character("w" | "W") if modifiers.command() => {
                return self.on_tabs(Tabs::close_current);
            }
            Key::Named(Named::Tab) => {
                self.active = self.active.other();
                return Task::none();
            }
            Key::Named(Named::F2) if modifiers.shift() => return self.show_queue(),
            Key::Named(Named::F3) => return self.view_file(),
            Key::Named(Named::F4) if modifiers.shift() => return self.ask_new_file(),
            Key::Named(Named::F4) => return self.edit_file(),
            Key::Named(Named::F5) => return self.ask_transfer(Carry::Copy),
            Key::Named(Named::F6) if modifiers.shift() => return self.ask_rename(),
            Key::Named(Named::F6) => return self.ask_transfer(Carry::Move),
            Key::Named(Named::F7) if modifiers.alt() => return self.find(),
            Key::Named(Named::F7) => return self.ask_new_folder(),
            Key::Named(Named::F8 | Named::Delete) => return self.ask_delete(modifiers.shift()),
            Key::Named(Named::PageDown) if modifiers.command() => {
                return self.browse_at_cursor();
            }
            Key::Named(Named::PageUp) if modifiers.command() => pane::Message::Parent,
            Key::Named(
                moves @ (Named::ArrowUp
                | Named::ArrowDown
                | Named::PageUp
                | Named::PageDown
                | Named::Home
                | Named::End),
            ) => {
                let motion = match moves {
                    Named::ArrowUp => Motion::Up,
                    Named::ArrowDown => Motion::Down,
                    Named::PageUp => Motion::PageUp,
                    Named::PageDown => Motion::PageDown,
                    Named::Home => Motion::Home,
                    _ => Motion::End,
                };
                if modifiers.shift() {
                    pane::Message::Extend(motion)
                } else {
                    pane::Message::Move(motion)
                }
            }
            Key::Character("a" | "A") if modifiers.command() => pane::Message::SelectAll,
            Key::Named(Named::Escape) => pane::Message::Deselect,
            Key::Named(Named::Enter) => pane::Message::Enter,
            Key::Named(Named::Backspace) => pane::Message::Parent,
            Key::Named(Named::Insert) => pane::Message::Select { advance: true },
            Key::Named(Named::Space) => pane::Message::Select { advance: false },
            Key::Character("h" | "H") if modifiers.command() => {
                self.show_hidden(!self.panes[0].shows_hidden());
                return Task::none();
            }
            Key::Character("s" | "S") if modifiers.command() => return self.compare(),
            Key::Character("p" | "P") if modifiers.command() => return self.ask_mode(),
            Key::Character("c" | "C") if modifiers.command() => return self.copy_marked(),
            Key::Character("v" | "V") if modifiers.command() => {
                return iced::clipboard::read().map(Message::Clipboard);
            }
            Key::Named(Named::ContextMenu) => return self.open_menu(true),
            Key::Character("r" | "R") if modifiers.command() => pane::Message::Reload,
            Key::Character("l" | "L") if modifiers.command() => pane::Message::EditPath,
            Key::Character("f" | "F") if modifiers.command() => return self.ask_connect(),
            Key::Character("d" | "D") if modifiers.command() => {
                return self.on_tabs(Tabs::disconnect);
            }
            _ => return Task::none(),
        };
        self.pane(self.active, message)
    }

    /// A message for the pane the side shows.
    fn pane(&mut self, side: Side, message: pane::Message) -> Task<Message> {
        let message = self.panes[side.index()].to_current(message);
        self.tabs(side, message)
    }

    #[cfg(test)]
    pub fn tell_pane(&mut self, side: Side, message: pane::Message) {
        let message = self.panes[side.index()].to_current(message);
        let _ = self.update(Message::Pane(side, message));
    }

    fn tabs(&mut self, side: Side, message: tabs::Message) -> Task<Message> {
        match self.panes[side.index()].update(message) {
            tabs::Action::None => Task::none(),
            tabs::Action::Run(task) => task.map(move |message| Message::Pane(side, message)),
            tabs::Action::Activate(path) => self.launch(side, path),
            tabs::Action::ShowHidden(show) => {
                self.show_hidden(show);
                Task::none()
            }
            tabs::Action::Menu { on_entry, long } => {
                self.active = side;
                if long {
                    self.show_in_files(on_entry)
                } else {
                    self.open_menu(on_entry)
                }
            }
        }
    }

    /// The menu for what is marked in the active side, or for its folder.
    fn open_menu(&mut self, on_entry: bool) -> Task<Message> {
        self.drop_path_edits();
        let pane = self.panes[self.active.index()].current();
        let location = pane.location();
        // The Menu key on the `..` row is for the folder, as a click beside the rows.
        let marked = if on_entry { pane.marked() } else { Vec::new() };
        let on_entry = !marked.is_empty();
        let on = match marked.as_slice() {
            [] => menu::On::Folder,
            [entry] => menu::On::Entry(kind_of(location, entry)),
            _ => menu::On::Several,
        };
        let facts = menu::Facts {
            on,
            local: location.is_local(),
            in_archive: location.backend.outside().is_some(),
        };
        let at = *POINTER.lock().unwrap_or_else(PoisonError::into_inner);
        self.modal = Some(Modal::Menu(Menu::new(&facts, at), on_entry));
        Task::none()
    }

    /// Does what was chosen in the menu, for the entry under the cursor or what is
    /// selected; with `on_entry` unset, for the folder.
    fn do_item(&mut self, item: menu::Item, on_entry: bool) -> Task<Message> {
        use menu::Item;
        let side = self.active;
        match item {
            Item::Open | Item::Run => self.pane(side, pane::Message::Enter),
            Item::Browse => self.browse_at_cursor(),
            Item::OpenOutside => match self.cursor_path() {
                Some(path) => self.open_outside(side, path),
                None => Task::none(),
            },
            Item::View => self.view_file(),
            Item::Edit => self.edit_file(),
            Item::ExtractHere => self.unpack(false),
            Item::ExtractOther => self.unpack(true),
            Item::Copy => self.copy_marked(),
            Item::Paste => iced::clipboard::read().map(Message::Clipboard),
            Item::CopyOver => self.ask_transfer(Carry::Copy),
            Item::MoveOver => self.ask_transfer(Carry::Move),
            Item::Rename => self.ask_rename(),
            Item::Delete => self.ask_delete(false),
            Item::Permissions => self.ask_mode(),
            Item::CopyPath => {
                let pane = self.panes[side.index()].current();
                let location = pane.location();
                let path = match pane.cursor_entry().filter(|_| on_entry) {
                    Some(entry) => location.child(&entry.name).title(),
                    None => location.title(),
                };
                iced::clipboard::write(path)
            }
            Item::ShowInFiles => self.show_in_files(on_entry),
            Item::NewFolder => self.ask_new_folder(),
            Item::NewFile => self.ask_new_file(),
            Item::Reload => self.pane(side, pane::Message::Reload),
        }
    }

    /// The path of the entry under the cursor of the active side.
    fn cursor_path(&self) -> Option<PathBuf> {
        let pane = self.panes[self.active.index()].current();
        let entry = pane.cursor_entry()?;
        Some(pane.location().dir.join(&entry.name))
    }

    /// Has Files show the entry under the cursor, or the folder where the click was
    /// on none. Files has no way to be asked for its menu from outside; with the
    /// file marked there, the menu is one click away.
    fn show_in_files(&mut self, on_entry: bool) -> Task<Message> {
        let side = self.active;
        let pane = self.panes[side.index()].current_mut();
        let location = pane.location();
        let (path, marked) = match pane.cursor_entry().filter(|_| on_entry) {
            Some(entry) => (location.dir.join(&entry.name), true),
            None => (location.dir.clone(), false),
        };
        let Some(local) = location.backend.local_path(&path) else {
            pane.notify("Files shows only what is on the local disk".to_owned());
            return Task::none();
        };
        Task::perform(
            fs::off_thread(move || launcher::show_in_files(&local, marked)),
            move |shown| Message::Launched(side, shown),
        )
    }

    /// What is marked goes to the clipboard, as the paths of it.
    fn copy_marked(&mut self) -> Task<Message> {
        let pane = self.panes[self.active.index()].current_mut();
        let entries = pane.marked();
        if entries.is_empty() {
            return Task::none();
        }
        let location = pane.location().clone();
        let text = clipboard::text_of(&location, &entries);
        pane.inform(format!("Copied: {}", entries.len()));
        self.copied = Some((text.clone(), location, entries));
        iced::clipboard::write(text)
    }

    /// Copies into the active side's folder what the clipboard's text stands for:
    /// what Copy took here, or files of the local disk named in it, as Files names
    /// what was copied there.
    fn paste(&mut self, text: Option<String>) -> Task<Message> {
        // Without a clipboard to read, what was copied here is still pasted.
        let own = |(copied, ..): &(String, _, _)| text.as_ref().is_none_or(|text| text == copied);
        if let Some((_, from, entries)) = self.copied.clone().filter(own) {
            return self.ask_carry(Carry::Copy, false, from, entries, self.active);
        }
        let paths = clipboard::paths_in(&text.unwrap_or_default());
        if paths.is_empty() {
            let pane = self.panes[self.active.index()].current_mut();
            pane.notify("Nothing to paste".to_owned());
            return Task::none();
        }
        Task::perform(
            fs::off_thread(move || clipboard::found(&paths)),
            Message::Pasting,
        )
    }

    /// Unpacks the archive under the cursor beside itself, or into the other side's
    /// folder.
    fn unpack(&mut self, other: bool) -> Task<Message> {
        let pane = self.panes[self.active.index()].current();
        let Some(entry) = pane.cursor_entry() else {
            return Task::none();
        };
        let (holder, name) = (pane.location().clone(), entry.name.clone());
        let target = match other {
            true => (self.panes[self.active.other().index()].current().location()).clone(),
            false => holder.clone(),
        };
        Task::perform(
            fs::off_thread(move || archive::unpacking(&holder, &name, &target)),
            Message::Unpacking,
        )
    }

    /// Opens the file in the application the desktop has for it.
    fn open_outside(&mut self, side: Side, path: PathBuf) -> Task<Message> {
        let location = self.panes[side.index()].current().location();
        match location.backend.local_path(&path) {
            Some(local) => Task::perform(
                fs::off_thread(move || launcher::open_outside(&local)),
                move |launched| Message::Launched(side, launched),
            ),
            None => self.fetch(side, path, Then::Open),
        }
    }

    /// Does to the tabs of the active side what a key asks for.
    fn on_tabs(&mut self, change: impl FnOnce(&mut Tabs) -> Task<tabs::Message>) -> Task<Message> {
        let side = self.active;
        change(&mut self.panes[side.index()]).map(move |message| Message::Pane(side, message))
    }

    fn show_hidden(&mut self, show: bool) {
        for tabs in &mut self.panes {
            tabs.show_hidden(show);
        }
    }

    fn refresh(&mut self, side: Side, focus: Option<OsString>) -> Task<Message> {
        self.panes[side.index()]
            .refresh(focus)
            .map(move |message| Message::Pane(side, message))
    }

    fn launch(&mut self, side: Side, path: PathBuf) -> Task<Message> {
        if path.file_name().is_some_and(archive::goes_by_name) {
            return self.browse(side, path);
        }
        match self.panes[side.index()]
            .current()
            .location()
            .backend
            .local_path(&path)
        {
            Some(local) => open_file(side, local),
            None => self.fetch(side, path, Then::Open),
        }
    }

    /// Goes into the archive at that path of the side's folder. One that is not on
    /// the local disk is looked into as a copy of it.
    fn browse(&mut self, side: Side, path: PathBuf) -> Task<Message> {
        let Some(name) = path.file_name() else {
            return Task::none();
        };
        let tabs = &mut self.panes[side.index()];
        match Archive::at(tabs.current().location(), name) {
            Some(inside) => tabs
                .connect(inside)
                .map(move |message| Message::Pane(side, message)),
            None => self.fetch(side, path, Then::Browse),
        }
    }

    /// Ctrl+PageDown: into the file under the cursor as an archive, whatever its
    /// name. A folder is gone into as Enter does.
    fn browse_at_cursor(&mut self) -> Task<Message> {
        let side = self.active;
        let pane = self.panes[side.index()].current();
        match pane.cursor_entry() {
            Some(entry) if !entry.is_dir => {
                let path = pane.location().dir.join(&entry.name);
                self.browse(side, path)
            }
            _ => self.pane(side, pane::Message::Enter),
        }
    }

    /// Copies a remote file to the local disk, for what works on local files only.
    fn fetch(&mut self, side: Side, remote: PathBuf, then: Then) -> Task<Message> {
        let pane = self.panes[side.index()].current_mut();
        let copy = match scratch::file(remote.file_name().unwrap_or_default()) {
            Ok(copy) => copy,
            Err(err) => {
                pane.notify(err.to_string());
                return Task::none();
            }
        };
        let fetch = Fetch {
            then,
            side,
            home: pane.location().clone(),
            remote,
            copy,
        };
        let tracker = Arc::new(Tracker::default());
        self.modal = Some(Modal::Working(Working {
            verb: "Downloaded",
            tracker: Arc::clone(&tracker),
            fetch: Some(fetch.clone()),
            for_rest: false,
            job: None,
        }));
        Task::perform(
            fs::off_thread(move || fetch.run(&tracker)),
            Message::Fetched,
        )
    }

    /// Does on the calling thread what the task of a download does.
    #[cfg(test)]
    pub fn finish_fetch(&mut self) {
        let Some(Modal::Working(working)) = &self.modal else {
            panic!("nothing is being downloaded");
        };
        let fetch = working.fetch.clone().expect("a download, not a job");
        let fetched = fetch.run(&working.tracker).map_err(|err| err.to_string());
        let _ = self.update(Message::Fetched(fetched));
    }

    fn fetched(&mut self, fetched: Result<(), String>) -> Task<Message> {
        let downloading = matches!(
            &self.modal,
            Some(Modal::Working(working)) if working.fetch.is_some()
        );
        let Some(Modal::Working(Working {
            fetch: Some(fetch), ..
        })) = self.modal.take_if(|_| downloading)
        else {
            return Task::none();
        };
        let Fetch {
            then,
            side,
            home,
            remote,
            copy,
        } = fetch;
        if let Err(err) = fetched {
            scratch::discard(&copy);
            self.panes[side.index()].current_mut().notify(err);
            return Task::none();
        }
        match then {
            Then::View => {
                let title = format!("{}{}", home.backend.label(), remote.display());
                self.show(title, copy)
            }
            Then::Open => open_file(side, copy),
            Then::Browse => {
                let name = remote.file_name().unwrap_or_default();
                (self.panes[side.index()])
                    .connect(Archive::of_copy(&home, name, copy))
                    .map(move |message| Message::Pane(side, message))
            }
            Then::Edit => {
                self.edits.watch(copy.clone(), home, remote);
                edit_file(side, copy)
            }
        }
    }

    fn uploaded(&mut self, name: String, uploaded: Result<Location, String>) -> Task<Message> {
        let home = match uploaded {
            Ok(home) => home,
            Err(err) => {
                let pane = self.panes[self.active.index()].current_mut();
                pane.notify(format!("{name} was not uploaded: {err}"));
                return Task::none();
            }
        };
        let mut tasks = Vec::new();
        for side in [Side::Left, Side::Right] {
            let pane = self.panes[side.index()].current_mut();
            let shown = pane.location();
            if shown.same_tree(&home) && shown.dir == home.dir {
                pane.inform(format!("Uploaded: {name}"));
                tasks.push(self.refresh(side, None));
            }
        }
        Task::batch(tasks)
    }

    fn show(&mut self, title: String, local: PathBuf) -> Task<Message> {
        let (viewer, task) = Viewer::open(title, local, self.window_height);
        self.modal = Some(Modal::Viewing(Box::new(viewer)));
        task.map(Message::Viewer)
    }

    /// F3: the file under the cursor, whatever is selected.
    fn view_file(&mut self) -> Task<Message> {
        let pane = self.panes[self.active.index()].current_mut();
        let Some(entry) = pane.cursor_entry().filter(|entry| !entry.is_dir) else {
            return Task::none();
        };
        let path = pane.location().dir.join(&entry.name);
        match pane.location().backend.local_path(&path) {
            Some(local) => self.show(path.display().to_string(), local),
            None => self.fetch(self.active, path, Then::View),
        }
    }

    /// F4: the file under the cursor, in the user's editor. A remote file is edited as
    /// a local copy, which goes back to the server each time it is saved.
    fn edit_file(&mut self) -> Task<Message> {
        let side = self.active;
        let pane = self.panes[side.index()].current_mut();
        let Some(entry) = pane.cursor_entry().filter(|entry| !entry.is_dir) else {
            return Task::none();
        };
        let path = pane.location().dir.join(&entry.name);
        match pane.location().backend.local_path(&path) {
            Some(local) => edit_file(side, local),
            None => self.fetch(side, path, Then::Edit),
        }
    }

    /// Alt+F7: looks for files below the active pane's folder.
    fn find(&mut self) -> Task<Message> {
        self.drop_path_edits();
        let from = self.panes[self.active.index()].current().location().clone();
        let finder = Finder::new(from);
        let opened = finder.opened();
        self.modal = Some(Modal::Finding(self.active, finder));
        opened
    }

    fn finder_did(&mut self, action: find::Action) -> Task<Message> {
        match action {
            find::Action::None => Task::none(),
            find::Action::Run(task) => task.map(Message::Find),
            find::Action::Close => {
                self.modal = None;
                Task::none()
            }
            find::Action::Go(location, name) => {
                let Some(Modal::Finding(side, finder)) = self.modal.take() else {
                    return Task::none();
                };
                finder.stop();
                self.panes[side.index()]
                    .open_at(location, name)
                    .map(move |message| Message::Pane(side, message))
            }
        }
    }

    fn viewer_did(&mut self, action: viewer::Action) -> Task<Message> {
        match action {
            viewer::Action::None => Task::none(),
            viewer::Action::Run(task) => task.map(Message::Viewer),
            viewer::Action::Close => {
                self.modal = None;
                Task::none()
            }
        }
    }

    /// What the key does to the search for a name by typing, if it is one for that:
    /// a character begins or goes on with one, and while one goes on, some keys that
    /// do other things otherwise belong to it.
    fn search_key(
        &self,
        key: &Key,
        modifiers: Modifiers,
        typed: Option<&str>,
    ) -> Option<pane::Message> {
        let searching = self.panes[self.active.index()].current().is_searching();
        match key.as_ref() {
            Key::Named(Named::Backspace) if searching => Some(pane::Message::SearchBack),
            Key::Named(Named::Escape) if searching => Some(pane::Message::SearchEnd),
            Key::Named(Named::ArrowDown) if searching => Some(pane::Message::SearchStep(true)),
            Key::Named(Named::ArrowUp) if searching => Some(pane::Message::SearchStep(false)),
            // Space selects, unless it is a space in the name being typed.
            Key::Named(Named::Space) if !searching => None,
            _ if modifiers.command() || modifiers.alt() => None,
            _ => typed
                .filter(|typed| !typed.is_empty() && !typed.chars().any(char::is_control))
                .map(|typed| pane::Message::Search(typed.to_owned())),
        }
    }

    /// The tracker of the job the window waits for, to run the job in a test.
    #[cfg(test)]
    pub fn job_tracker(&self) -> Option<Arc<Tracker>> {
        match &self.modal {
            Some(Modal::Working(working)) => Some(Arc::clone(&working.tracker)),
            _ => None,
        }
    }

    /// Runs the search of the find box on the calling thread, as its task would.
    #[cfg(test)]
    pub fn finish_find(&mut self, name: &str, text: &str) {
        let Some(Modal::Finding(_, finder)) = &mut self.modal else {
            panic!("nothing is being looked for");
        };
        let ended = finder.run_here(name, text);
        let _ = self.update(Message::Find(ended));
    }

    #[cfg(test)]
    pub fn queue_window(&self) -> Option<window::Id> {
        self.queue_window
    }

    #[cfg(test)]
    pub fn viewer(&mut self) -> Option<&mut Viewer> {
        match &mut self.modal {
            Some(Modal::Viewing(viewer)) => Some(viewer),
            _ => None,
        }
    }

    fn drop_path_edits(&mut self) {
        for tabs in &mut self.panes {
            tabs.current_mut().drop_path_edit();
        }
    }

    fn ask(&mut self, dialog: Dialog, pending: Pending) -> Task<Message> {
        // A dialog an answer from a server brings up takes the keys from the field.
        self.drop_path_edits();
        let opened = dialog.opened();
        self.modal = Some(Modal::Ask(dialog, pending));
        opened
    }

    /// F5 and F6: what is marked in the active pane goes to the other pane's folder.
    fn ask_transfer(&mut self, carry: Carry) -> Task<Message> {
        let from = self.panes[self.active.index()].current();
        let (location, entries) = (from.location().clone(), from.marked());
        self.ask_carry(carry, false, location, entries, self.active.other())
    }

    /// Asks before these entries of `from` go to the folder that side shows: now, or
    /// with `background`, in the queue.
    fn ask_carry(
        &mut self,
        carry: Carry,
        background: bool,
        from: Location,
        entries: Vec<Entry>,
        target: Side,
    ) -> Task<Message> {
        let to = self.panes[target.index()].current();
        if entries.is_empty() {
            return Task::none();
        }
        let (verb, title, in_background) = match carry {
            Carry::Copy => (
                "Copy",
                "Copy in the background",
                "Copy in the background (F2)",
            ),
            Carry::Move => (
                "Move",
                "Move in the background",
                "Move in the background (F2)",
            ),
        };
        let clashes = to.count_held(&entries);
        let what = described(&entries);
        let mut lines = vec![format!("{verb} {what} to"), to.location().title()];
        let job = |existing| {
            let transfer = Transfer {
                from: from.clone(),
                entries: entries.clone(),
                to: to.location().clone(),
                existing,
                resume: false,
            };
            match carry {
                Carry::Copy => Job::Copy(transfer),
                Carry::Move => Job::Move(transfer),
            }
        };
        let (Job::Copy(transfer) | Job::Move(transfer)) = job(Existing::Skip) else {
            return Task::none();
        };
        if let Some(why) = transfer.refusal() {
            self.panes[self.active.index()]
                .current_mut()
                .notify(why.to_owned());
            return Task::none();
        }
        if clashes == 0 {
            // Nothing of that name is there now. Should something turn up before the
            // job gets to it, it is left alone.
            let job = job(Existing::Skip);
            if background {
                return self.enqueue(what, job);
            }
            let dialog =
                Dialog::confirm(verb, lines, &[verb, in_background], 0).with_shortcut(Named::F2, 1);
            let pending = Pending::JobsOrQueue(vec![job.clone()], Background::Job(what, job));
            return self.ask(dialog, pending);
        }
        lines.push(match (entries.len(), clashes) {
            (1, _) => "It is there already.".to_owned(),
            (_, 1) => "1 of them is there already.".to_owned(),
            _ => format!("{clashes} of them are there already."),
        });
        let choices = [
            ("Overwrite", Existing::Overwrite),
            ("Overwrite older", Existing::Older),
            ("Keep both", Existing::Rename),
            ("Ask for each", Existing::Ask),
            ("Skip existing", Existing::Skip),
        ];
        let (mut buttons, answers): (Vec<_>, Vec<_>) = choices
            .into_iter()
            .filter(|(_, existing)| !background || *existing != Existing::Ask)
            .unzip();
        // Enter is on the answer that loses nothing.
        let focus = buttons.len() - 1;
        let jobs: Vec<Job> = answers.into_iter().map(job).collect();
        if background {
            let dialog = Dialog::confirm(title, lines, &buttons, focus);
            return self.ask(dialog, Pending::Queue(what, jobs));
        }
        buttons.push(in_background);
        let dialog =
            Dialog::confirm(verb, lines, &buttons, focus).with_shortcut(Named::F2, jobs.len());
        let asked_again = Background::Ask(carry, from.clone(), entries.clone(), target);
        self.ask(dialog, Pending::JobsOrQueue(jobs, asked_again))
    }

    /// The job goes to the end of the queue, through connections of its own, so that
    /// the panes can go on asking their servers meanwhile.
    fn enqueue(&mut self, what: String, job: Job) -> Task<Message> {
        let pane = self.panes[self.active.index()].current_mut();
        pane.clear_selection();
        pane.inform("Queued".to_owned());
        let started = self.queue.add(what, job.apart()).map(Message::Queue);
        Task::batch([started, self.show_queue()])
    }

    /// Opens the queue's window, unless it is open.
    fn show_queue(&mut self) -> Task<Message> {
        if self.queue_window.is_some() {
            return Task::none();
        }
        let (window, opened) = window::open(window_settings(Size::new(560.0, 420.0)));
        self.queue_window = Some(window);
        // The keys stay with the panes, where the desktop lets a window ask for that.
        match self.main_window {
            Some(main) => opened.then(move |_| window::gain_focus(main)),
            None => opened.discard(),
        }
    }

    fn window_closed(&mut self, window: window::Id) -> Task<Message> {
        if self.queue_window == Some(window) {
            self.queue_window = None;
        } else if self.main_window == Some(window) {
            self.main_window = None;
            // A job that waits for an answer would wait for ever with its window gone.
            match &self.modal {
                Some(Modal::Working(working)) => working.tracker.cancel(),
                Some(Modal::Finding(_, finder)) => finder.stop(),
                _ => {}
            }
        }
        if self.main_window.is_none() && self.queue_window.is_none() {
            // Nobody is left to watch the copies: the one that runs stops where it
            // is, tidily, and the app ends when it has.
            self.queue.cancel_all();
        }
        self.exit_when_left()
    }

    /// With the window of the panes closed, the queue's window keeps the app up until
    /// the copies are through, and after that for as long as it has a failed copy to
    /// show: closing it is then how the user says they have seen it.
    fn exit_when_left(&self) -> Task<Message> {
        let to_show = self.queue_window.is_some() && self.queue.has_failed();
        if self.main_window.is_none() && !self.queue.is_busy() && !to_show {
            iced::exit()
        } else {
            Task::none()
        }
    }

    /// F8 and Delete put what is marked into the trash, where the location has one. With
    /// Shift, and where there is no trash, it is deleted for good.
    fn ask_delete(&mut self, for_good: bool) -> Task<Message> {
        let pane = self.panes[self.active.index()].current();
        let entries = pane.marked();
        if entries.is_empty() {
            return Task::none();
        }
        let trash = !for_good && pane.location().backend.has_trash();
        let what = described(&entries);
        let dialog = if trash {
            let lines = vec![format!("Move {what} to the trash?")];
            let buttons = ["Move to trash", "Move to trash in the background (F2)"];
            Dialog::confirm("Delete", lines, &buttons, 0)
        } else {
            let lines = vec![
                format!("Delete {what} for good?"),
                "This cannot be undone.".to_owned(),
            ];
            // Enter is on Cancel.
            let buttons = ["Delete", "Delete in the background (F2)"];
            Dialog::confirm("Delete", lines, &buttons, 2)
        };
        let job = Job::Delete {
            from: pane.location().clone(),
            entries,
            trash,
        };
        let pending = Pending::JobsOrQueue(vec![job.clone()], Background::Job(what, job));
        self.ask(dialog.with_shortcut(Named::F2, 1), pending)
    }

    fn ask_new_folder(&mut self) -> Task<Message> {
        let dialog = Dialog::input("New folder", "Name of the folder", String::new(), "Create");
        self.ask(dialog, Pending::NewFolder(self.active))
    }

    /// Ctrl+S: how the active pane's folder stands against the other pane's, to bring
    /// that one up to date. The answer comes when both are read through.
    fn compare(&mut self) -> Task<Message> {
        let side = self.active;
        let from = self.panes[side.index()].current().location().clone();
        let to = self.panes[side.other().index()]
            .current()
            .location()
            .clone();
        let nothing = Transfer {
            from: from.clone(),
            entries: Vec::new(),
            to: to.clone(),
            existing: Existing::Outdated,
            resume: false,
        };
        let pane = self.panes[side.index()].current_mut();
        if let Some(why) = nothing.refusal() {
            pane.notify(why.to_owned());
            return Task::none();
        }
        pane.inform("Comparing with the other pane".to_owned());
        let compared = [from.clone(), to.clone()];
        Task::perform(
            fs::off_thread(move || ops::compare(&from, &to)),
            move |found| Message::Compared(side, compared.clone(), found),
        )
    }

    fn compared(
        &mut self,
        side: Side,
        [from, to]: [Location; 2],
        found: Result<(ops::Comparison, Vec<Entry>), String>,
    ) -> Task<Message> {
        let shows = |tabs: &Tabs, location: &Location| {
            tabs.current().location().title() == location.title()
        };
        // The answer is to what the panes showed. Where they show something else by
        // now, or something else is asked, it is no longer wanted.
        let wanted = shows(&self.panes[side.index()], &from)
            && shows(&self.panes[side.other().index()], &to)
            && self.modal.is_none();
        if !wanted {
            return Task::none();
        }
        let pane = self.panes[side.index()].current_mut();
        let (found, entries) = match found {
            Ok(found) => found,
            Err(err) => {
                pane.notify(err);
                return Task::none();
            }
        };
        pane.clear_notice();
        let count = |count: u64, what: &str| format!("{}: {}", what, pane::grouped(count));
        let mut lines = vec![
            format!("{}  against", from.title()),
            to.title(),
            count(found.new, "Not there yet"),
            count(found.outdated, "Older or cut short there"),
            count(found.same, "The same"),
        ];
        if found.newer_there > 0 {
            lines.push(count(found.newer_there, "Newer there, left alone"));
        }
        if found.only_there > 0 {
            lines.push(count(found.only_there, "Only there, left alone"));
        }
        let transfer = Transfer {
            from,
            entries,
            to,
            existing: Existing::Outdated,
            resume: false,
        };
        if found.to_send() == 0 {
            lines.push("Nothing to bring over.".to_owned());
            return self.ask(
                Dialog::confirm("Compare", lines, &[], 0),
                Pending::Jobs(vec![]),
            );
        }
        lines.push(format!(
            "To copy: {}, {} bytes",
            pane::grouped(found.to_send()),
            pane::grouped(found.bytes)
        ));
        let buttons = ["Synchronise", "Synchronise in the background (F2)"];
        let dialog = Dialog::confirm("Compare", lines, &buttons, 0).with_shortcut(Named::F2, 1);
        let what = format!("{} items", pane::grouped(found.to_send()));
        let job = Job::Copy(transfer);
        let pending = Pending::JobsOrQueue(vec![job.clone()], Background::Job(what, job));
        self.ask(dialog, pending)
    }

    /// Shift+F4: the name of a file to make and open in the editor.
    fn ask_new_file(&mut self) -> Task<Message> {
        let dialog = Dialog::input("New file", "Name of the file", String::new(), "Create");
        self.ask(dialog, Pending::NewFile(self.active))
    }

    /// Ctrl+P: the permission bits of what is marked, as octal digits.
    fn ask_mode(&mut self) -> Task<Message> {
        let entries = self.panes[self.active.index()].current().marked();
        let Some(first) = entries.first() else {
            return Task::none();
        };
        let now = match (first.mode, entries.len()) {
            (Some(mode), 1) => format!("now {}, {:03o}", fs::mode_text(mode), mode),
            (Some(mode), _) => format!("the first has {}, {:03o}", fs::mode_text(mode), mode),
            (None, _) => "what they are now is not known".to_owned(),
        };
        let line = format!(
            "Permissions of {} as digits, 644 or 755: {now}. Not for what is inside a folder.",
            described(&entries)
        );
        let typed = first
            .mode
            .map(|mode| format!("{mode:03o}"))
            .unwrap_or_default();
        let dialog = Dialog::input("Permissions", &line, typed, "Set");
        self.ask(dialog, Pending::Mode(self.active, entries))
    }

    fn ask_rename(&mut self) -> Task<Message> {
        let Some(entry) = self.panes[self.active.index()].current().cursor_entry() else {
            return Task::none();
        };
        let name = entry.name.clone();
        let dialog = Dialog::input(
            "Rename",
            "New name",
            name.to_string_lossy().into_owned(),
            "Rename",
        );
        self.ask(dialog, Pending::Rename(self.active, name))
    }

    /// Ctrl+F: which server the active pane is to show.
    fn ask_connect(&mut self) -> Task<Message> {
        let netrc = self.netrc.as_deref().map(Netrc::read).unwrap_or_default();
        let dialog = Dialog::input(
            "Connect to a server",
            "FTP as ftp.example.org or user@ftp.example.org:2121, SSH as sftp://user@host",
            String::new(),
            "Connect",
        )
        .with_choices(netrc.logins().map(server_choice).collect());
        self.ask(dialog, Pending::Connect(self.active, netrc))
    }

    fn connect_to(&mut self, side: Side, typed: &str, netrc: &Netrc) -> Task<Message> {
        let me = std::env::var("USER").ok();
        let plan = match connect::plan(typed, netrc, me.as_deref()) {
            Ok(plan) => plan,
            Err(why) => {
                self.panes[side.index()]
                    .current_mut()
                    .notify(why.to_owned());
                return Task::none();
            }
        };
        if !plan.needs_password {
            return self.connect_encrypted(side, plan);
        }
        self.ask_password(side, plan)
    }

    fn ask_password(&mut self, side: Side, plan: Plan) -> Task<Message> {
        let line = format!("Password of {} at {}", plan.account.user, plan.account.host);
        let dialog = Dialog::secret("Connect to a server", &line, "Connect");
        self.ask(dialog, Pending::Password(side, plan))
    }

    /// Where what the user accepted for the servers of that kind is kept.
    fn trust_for(&self, protocol: Protocol) -> &Trust {
        match protocol {
            Protocol::Ftp => &self.trust,
            Protocol::Sftp => &self.host_keys,
        }
    }

    /// With the certificates, or the host keys, the user trusts for the server, should
    /// its own fail the check.
    fn connect_encrypted(&mut self, side: Side, plan: Plan) -> Task<Message> {
        let account = &plan.account;
        let trusted = self
            .trust_for(plan.protocol)
            .trusted(&account.host, account.port);
        self.connect(side, plan, Security::Tls(trusted))
    }

    fn connect(&mut self, side: Side, plan: Plan, security: Security) -> Task<Message> {
        self.connect_attempts += 1;
        let attempt = self.connect_attempts;
        self.modal = Some(Modal::Connecting(Connecting {
            attempt,
            side,
            plan: plan.clone(),
            security: security.clone(),
        }));
        Task::perform(
            connect::open(plan, security, self.ssh.clone()),
            move |opened| Message::Connected(attempt, opened),
        )
    }

    fn connected(&mut self, attempt: u64, opened: Result<Location, Failure>) -> Task<Message> {
        let waited_for = matches!(
            &self.modal,
            Some(Modal::Connecting(connecting)) if connecting.attempt == attempt
        );
        let Some(Modal::Connecting(connecting)) = self.modal.take_if(|_| waited_for) else {
            return Task::none();
        };
        let side = connecting.side;
        match opened {
            Ok(server) => self.panes[side.index()]
                .connect(server)
                .map(move |message| Message::Pane(side, message)),
            // Encrypted, though with nobody vouching for the other end: better than not
            // encrypted, and the user's to decide.
            Err(Failure::Untrusted { why, fingerprint }) => {
                let account = &connecting.plan.account;
                let host = &account.host;
                let mut lines = vec![format!(
                    "The certificate of {host} failed the check: {why}."
                )];
                if !self.trust.trusted(host, account.port).is_empty() {
                    lines.push(
                        "This is not the certificate you trusted for this server before."
                            .to_owned(),
                    );
                }
                lines.push(format!("Its SHA-256 fingerprint is {fingerprint}"));
                lines.push(format!(
                    "Trust this certificate for {host}? The connection is then encrypted, \
                     and the app asks again should the server show another certificate."
                ));
                // Enter is on Cancel.
                let dialog =
                    Dialog::confirm("Certificate not trusted", lines, &["Trust and connect"], 1);
                self.ask(dialog, Pending::Trust(side, connecting.plan, fingerprint))
            }
            Err(Failure::UnknownHost {
                fingerprint,
                differs,
            }) => {
                let account = &connecting.plan.account;
                let host = &account.host;
                let accepted_another = !self.host_keys.trusted(host, account.port).is_empty();
                let mut lines = Vec::new();
                if differs {
                    lines.push(format!(
                        "Your known_hosts lists {host} with another key than the one it \
                         shows now. That is what an attack looks like; it also happens \
                         when a server was set up anew or shows a key of another kind."
                    ));
                } else if accepted_another {
                    lines.push(format!(
                        "{host} shows another key than the one you accepted for it \
                         before. That is what an attack looks like; it also happens when \
                         a server was set up anew."
                    ));
                } else {
                    lines.push(format!("The key of {host} is not known yet."));
                }
                lines.push(format!(
                    "Its fingerprint is {}",
                    sftp::key_text(fingerprint)
                ));
                lines.push(format!(
                    "Accept this key for {host}? Nothing was sent to the server so far, \
                     and the app asks again should it show another key."
                ));
                // Enter is on Cancel.
                let dialog = Dialog::confirm("Server not known", lines, &["Accept and connect"], 1);
                self.ask(dialog, Pending::Trust(side, connecting.plan, fingerprint))
            }
            Err(Failure::NeedsPassword) => self.ask_password(side, connecting.plan),
            // Never without asking: the password would go over the network as it is.
            Err(Failure::Unsecured(why)) if matches!(connecting.security, Security::Tls(_)) => {
                let host = &connecting.plan.account.host;
                let lines = vec![
                    format!("The connection to {host} could not be encrypted:"),
                    why,
                    "Connect without encryption? The password and the files can then be \
                     read on the network."
                        .to_owned(),
                ];
                // Enter is on Cancel.
                let dialog = Dialog::confirm("No encryption", lines, &["Connect unencrypted"], 1);
                self.ask(dialog, Pending::Unencrypted(side, connecting.plan))
            }
            Err(failure) => {
                let pane = self.panes[side.index()].current_mut();
                pane.notify(failure.to_string());
                Task::none()
            }
        }
    }

    fn answer(&mut self, outcome: dialog::Outcome) -> Task<Message> {
        let (button, input) = match outcome {
            dialog::Outcome::Open => return Task::none(),
            dialog::Outcome::Cancelled => {
                self.modal = None;
                return Task::none();
            }
            dialog::Outcome::Chosen { button, input } => (button, input),
        };
        let Some(Modal::Ask(_, pending)) = self.modal.take() else {
            return Task::none();
        };
        match pending {
            Pending::Jobs(jobs) => match jobs.into_iter().nth(button) {
                Some(job) => self.start(job),
                None => Task::none(),
            },
            Pending::JobsOrQueue(jobs, background) => {
                match (jobs.into_iter().nth(button), background) {
                    (Some(job), _) => self.start(job),
                    (None, Background::Job(what, job)) => self.enqueue(what, job),
                    (None, Background::Ask(carry, from, entries, target)) => {
                        self.ask_carry(carry, true, from, entries, target)
                    }
                }
            }
            Pending::Queue(what, jobs) => match jobs.into_iter().nth(button) {
                Some(job) => self.enqueue(what, job),
                None => Task::none(),
            },
            Pending::NewFolder(side) => self.make_folder(side, input.unwrap_or_default()),
            Pending::NewFile(side) => self.make_file(side, input.unwrap_or_default()),
            Pending::Mode(side, entries) => {
                self.set_mode(side, entries, &input.unwrap_or_default())
            }
            Pending::Rename(side, from) => self.rename(side, from, input.unwrap_or_default()),
            Pending::Connect(side, netrc) => {
                self.connect_to(side, &input.unwrap_or_default(), &netrc)
            }
            Pending::Password(side, mut plan) => {
                plan.account.password = input.unwrap_or_default();
                self.connect_encrypted(side, plan)
            }
            Pending::Trust(side, plan, fingerprint) => {
                // Not kept, as on a disk that is full, it is trusted for this login and
                // asked about at the next.
                let account = &plan.account;
                let trust = self.trust_for(plan.protocol);
                let _ = trust.trust(&account.host, account.port, fingerprint);
                self.connect(side, plan, Security::Tls(vec![fingerprint]))
            }
            Pending::Unencrypted(side, plan) => self.connect(side, plan, Security::Plain),
        }
    }

    fn start(&mut self, job: Job) -> Task<Message> {
        let tracker = Arc::new(Tracker::default());
        self.modal = Some(Modal::Working(Working {
            verb: job.verb(),
            tracker: Arc::clone(&tracker),
            fetch: None,
            for_rest: false,
            job: Some(job.clone()),
        }));
        Task::perform(
            fs::off_thread(move || ops::run(&job, &tracker)),
            Message::JobDone,
        )
    }

    /// Both panes read their folders again, as a job may have changed either, and the
    /// active one says how it went.
    fn job_done(&mut self, done: Result<(), String>) -> Task<Message> {
        let mut report = None;
        let mut again = None;
        if let Some(Modal::Working(working)) = self.modal.take() {
            let state = working.tracker.state();
            let mut counted = format!("{}: {}", working.verb, state.done);
            if state.skipped > 0 {
                counted.push_str(&format!(", skipped: {}", state.skipped));
            }
            report = Some(counted);
            again = working
                .job
                .filter(|job| matches!(job, Job::Copy(_) | Job::Move(_)));
        }
        // A copy or a move that failed half way, which the user did not stop, can go
        // on from there.
        let retry = match (&done, again) {
            (Err(err), Some(job)) if err != ops::CANCELLED => {
                let lines = vec![
                    err.clone(),
                    "Try again? What went over already is not sent again.".to_owned(),
                ];
                Some((Dialog::confirm("It stopped", lines, &["Retry"], 0), job))
            }
            _ => None,
        };
        for tabs in &mut self.panes {
            tabs.current_mut().clear_selection();
        }
        let tasks = Task::batch([
            self.refresh(Side::Left, None),
            self.refresh(Side::Right, None),
        ]);
        let pane = self.panes[self.active.index()].current_mut();
        match (done, report) {
            (Ok(()), Some(counted)) => pane.inform(counted),
            (Ok(()), None) => {}
            (Err(err), Some(counted)) => pane.notify(format!("{err}. {counted}")),
            (Err(err), None) => pane.notify(err),
        }
        match retry {
            Some((dialog, job)) => {
                let asked = self.ask(dialog, Pending::Jobs(vec![job.resumed()]));
                Task::batch([tasks, asked])
            }
            None => tasks,
        }
    }

    fn make_folder(&mut self, side: Side, name: String) -> Task<Message> {
        let pane = self.panes[side.index()].current_mut();
        let name = match entry_name(&name) {
            Ok(name) => name,
            Err(why) => {
                pane.notify(why.to_owned());
                return Task::none();
            }
        };
        let location = pane.location().clone();
        Task::perform(
            fs::off_thread(move || {
                location.backend.make_dir(&location.dir.join(&name))?;
                Ok(name)
            }),
            move |made| Message::Changed(side, made),
        )
    }

    fn set_mode(&mut self, side: Side, entries: Vec<Entry>, typed: &str) -> Task<Message> {
        let pane = self.panes[side.index()].current_mut();
        let Some(mode) = fs::typed_mode(typed) else {
            pane.notify("Permissions are three or four digits from 0 to 7, as 644".to_owned());
            return Task::none();
        };
        let location = pane.location().clone();
        Task::perform(
            fs::off_thread(move || {
                for entry in &entries {
                    location
                        .backend
                        .set_mode(&location.dir.join(&entry.name), mode)?;
                }
                Ok(entries
                    .first()
                    .map(|entry| entry.name.clone())
                    .unwrap_or_default())
            }),
            move |set| Message::Changed(side, set),
        )
    }

    fn make_file(&mut self, side: Side, name: String) -> Task<Message> {
        let pane = self.panes[side.index()].current_mut();
        let name = match entry_name(&name) {
            Ok(name) => name,
            Err(why) => {
                pane.notify(why.to_owned());
                return Task::none();
            }
        };
        let location = pane.location().clone();
        let made_in = location.clone();
        Task::perform(
            fs::off_thread(move || {
                location.make_file(&name)?;
                Ok(name)
            }),
            move |made| Message::Made(side, made_in.clone(), made),
        )
    }

    /// Opens the file that was just made in the editor, unless the pane has gone to
    /// another folder or something else is asked or done in the meantime: the user
    /// has moved on.
    fn edit_made(&mut self, side: Side, made_in: &Location, name: &OsStr) -> Task<Message> {
        let shown = self.panes[side.index()].current().location();
        // Nor over a dialog or a copy that came up since: a download takes their place.
        if shown.title() != made_in.title() || self.modal.is_some() {
            return Task::none();
        }
        let path = made_in.dir.join(name);
        match made_in.backend.local_path(&path) {
            Some(local) => edit_file(side, local),
            None => self.fetch(side, path, Then::Edit),
        }
    }

    fn rename(&mut self, side: Side, from: OsString, to: String) -> Task<Message> {
        let pane = self.panes[side.index()].current_mut();
        let to = match entry_name(&to) {
            Ok(to) if to == from => return Task::none(),
            // A rename onto a file that is there would replace it without a word.
            Ok(to) if pane.holds(&to) => {
                pane.notify(format!("{} is there already", to.display()));
                return Task::none();
            }
            Ok(to) => to,
            Err(why) => {
                pane.notify(why.to_owned());
                return Task::none();
            }
        };
        let location = pane.location().clone();
        Task::perform(
            fs::off_thread(move || {
                let dir = &location.dir;
                location.backend.rename(&dir.join(&from), &dir.join(&to))?;
                Ok(to)
            }),
            move |renamed| Message::Changed(side, renamed),
        )
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl App {
    pub fn view_of(&self, window: window::Id) -> Element<'_, Message> {
        if self.queue_window == Some(window) {
            self.queue_view()
        } else {
            self.view()
        }
    }

    /// What the queue's window shows.
    pub fn queue_view(&self) -> Element<'_, Message> {
        self.queue.view().map(Message::Queue)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let pane = |side: Side| {
            self.panes[side.index()]
                .view(self.active == side)
                .map(move |message| Message::Pane(side, message))
        };
        let panes = row![pane(Side::Left), pane(Side::Right)]
            .spacing(MARGIN)
            .height(Length::Fill);
        // The tabs and the bar bring the room above and under the sides themselves.
        let window = container(column![panes, bar()])
            .padding([0.0, MARGIN])
            .style(theme::window);
        let over = match &self.modal {
            None => None,
            Some(Modal::Ask(dialog, _)) => Some(dialog.view().map(Message::Dialog)),
            Some(Modal::Working(working)) => Some(working.view()),
            Some(Modal::Connecting(connecting)) => Some(connecting.view()),
            Some(Modal::Viewing(_)) => None,
            Some(Modal::Finding(_, finder)) => Some(finder.view().map(Message::Find)),
            Some(Modal::Menu(..)) => None,
        };
        let content: Element<'_, Message> = match (&self.modal, over) {
            (Some(Modal::Viewing(viewer)), _) => viewer.view().map(Message::Viewer),
            (Some(Modal::Menu(menu, _)), _) => {
                let size = Size::new(self.window_width, self.window_height);
                stack![window, opaque(menu.view(size).map(Message::Menu))].into()
            }
            (_, Some(over)) => stack![window, opaque(center(over).style(theme::dim))].into(),
            (_, None) => window.into(),
        };
        #[cfg(feature = "tasket")]
        let content = self.probe.wrap(content, Message::Probe);
        content
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Working {
    fn view(&self) -> Element<'_, Message> {
        let state = self.tracker.state();
        if let Some(clash) = &state.asking {
            return self.question(clash);
        }
        dialog::card(
            column![
                text("Working").size(18),
                plain(state.current),
                text(format!(
                    "{}: {}, {} bytes",
                    self.verb,
                    state.done,
                    pane::grouped(state.bytes)
                )),
                button(text("Cancel"))
                    .padding([7.0, 14.0])
                    .style(theme::other_button)
                    .on_press(Message::CancelJob),
            ]
            .spacing(12)
            .into(),
        )
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Working {
    /// What to do with a file that is at the target already, asked in the middle of
    /// the job.
    fn question(&self, clash: &ops::Clash) -> Element<'_, Message> {
        let described = |what: &str, (size, modified): (u64, Option<SystemTime>)| {
            let when = modified.map(pane::stamp).unwrap_or_default();
            plain(format!("{what}: {} bytes  {when}", pane::grouped(size)))
        };
        let answer = |label: &'static str, existing: Existing| {
            here(
                button(text(label))
                    .padding([7.0, 14.0])
                    .style(theme::picked_button(existing == Existing::Skip))
                    .on_press(Message::Clash(existing)),
            )
        };
        let buttons = row![
            answer("Overwrite", Existing::Overwrite),
            answer("Overwrite if older", Existing::Older),
            answer("Keep both", Existing::Rename),
            answer("Skip", Existing::Skip),
            here(
                button(text("Cancel"))
                    .padding([7.0, 14.0])
                    .style(theme::picked_button(false))
                    .on_press(Message::CancelJob)
            ),
        ]
        .spacing(8)
        .wrap();
        dialog::card(
            column![
                text("It is there already").size(18),
                plain(clash.target.clone()),
                column![
                    described("Coming", clash.coming),
                    described("There", clash.there)
                ]
                .spacing(4),
                here(
                    toggler(self.for_rest)
                        .label("The same for all that follow")
                        .size(16)
                        .text_size(13)
                        .spacing(8)
                        .style(theme::switch)
                        .on_toggle(Message::ClashForRest)
                ),
                buttons,
            ]
            .spacing(14)
            .into(),
        )
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Connecting {
    fn view(&self) -> Element<'_, Message> {
        let account = &self.plan.account;
        dialog::card(
            column![
                text("Connecting").size(18),
                plain(format!("{} at {}", account.user, account.host)),
                button(text("Cancel"))
                    .padding([7.0, 14.0])
                    .style(theme::other_button)
                    .on_press(Message::CancelConnect),
            ]
            .spacing(12)
            .into(),
        )
    }
}

/// What the menu takes the entry for.
fn kind_of(location: &Location, entry: &Entry) -> menu::Kind {
    let local = location.backend.local_path(&location.dir.join(&entry.name));
    if entry.is_dir {
        menu::Kind::Dir
    } else if archive::is_one(&entry.name, entry.kind.as_deref()) {
        menu::Kind::Archive {
            local: local.is_some(),
        }
    } else if entry.executable && local.is_some_and(|local| launcher::is_program(&local)) {
        menu::Kind::Program
    } else {
        menu::Kind::File
    }
}

fn open_file(side: Side, local: PathBuf) -> Task<Message> {
    Task::perform(
        fs::off_thread(move || launcher::open(&local)),
        move |launched| Message::Launched(side, launched),
    )
}

fn edit_file(side: Side, local: PathBuf) -> Task<Message> {
    Task::perform(
        fs::off_thread(move || editor::open(&local)),
        move |started| Message::Launched(side, started),
    )
}

fn upload(upload: Upload) -> Task<Message> {
    let name = upload.name();
    Task::perform(fs::off_thread(move || upload.send()), move |uploaded| {
        Message::Uploaded(name.clone(), uploaded)
    })
}

fn bar<'a>() -> Element<'a, Message> {
    let function_keys = BAR
        .iter()
        .map(|(name, does, key)| (*name, *does, Key::Named(*key), Modifiers::empty()));
    let with_ctrl = BAR_CTRL.iter().map(|(name, does, key)| {
        let key = Key::Character((*key).into());
        (*name, *does, key, Modifiers::CTRL)
    });
    let buttons = row(function_keys
        .chain(with_ctrl)
        .map(|(name, does, key, modifiers)| {
            let keycap = container(text(name).size(11))
                .padding([1.0, 5.0])
                .style(theme::keycap);
            // In one line: a name broken in two would push the bar out of its height.
            let label = row![keycap, plain(does).size(13)]
                .spacing(5)
                .align_y(Vertical::Center);
            here(
                button(label)
                    .style(theme::quiet_button)
                    .padding([5.0, 6.0])
                    .on_press(Message::Bar(key, modifiers)),
            )
        }))
    .spacing(2);
    container(buttons)
        .height(BAR_HEIGHT)
        .width(Length::Fill)
        .align_y(Vertical::Center)
        .clip(true)
        .into()
}

/// `"notes.txt"` for one entry, `3 items` for more.
/// A login of `.netrc` as a choice of the connect dialog: picking it gives the address
/// that names its user, so that the machine's other logins are not taken for it.
fn server_choice((machine, user): (&str, Option<&str>)) -> dialog::Choice {
    dialog::Choice {
        input: match user {
            Some(user) => format!("{user}@{machine}"),
            None => machine.to_owned(),
        },
        name: machine.to_owned(),
        detail: user.unwrap_or_default().to_owned(),
    }
}

fn described(entries: &[Entry]) -> String {
    match entries {
        [entry] => format!("\"{}\"", entry.name.display()),
        _ => format!("{} items", entries.len()),
    }
}

/// What the user typed as the name of one entry. A slash would make it a path, and one
/// that starts with a slash would leave the pane's folder altogether.
fn entry_name(typed: &str) -> Result<OsString, &'static str> {
    let name = typed.trim();
    if name.is_empty() {
        Err("A name is needed")
    } else if name.contains('/') || name == "." || name == ".." {
        Err("That cannot be the name of a file or folder")
    } else {
        Ok(name.into())
    }
}

/// A held key repeats only where that moves the cursor: Enter held a moment too long
/// must not open a file a dozen times. Keys a widget took for itself, as a field does
/// with what is typed into it, are not the panes'. Escape is the exception: a field
/// takes it to let go of the keys, and the dialog around it must close all the same.
fn window_settings(size: Size) -> window::Settings {
    window::Settings {
        size,
        platform_specific: window::settings::PlatformSpecific {
            application_id: crate::APP_ID.to_owned(),
            ..Default::default()
        },
        ..window::Settings::default()
    }
}

/// The modifier keys as they are held, and none once the window has lost the keyboard,
/// where a key let go is not told of.
fn modifiers_held(event: Event, _: event::Status, _: window::Id) -> Option<Message> {
    match event {
        Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => {
            Some(Message::Held(modifiers))
        }
        Event::Window(window::Event::Unfocused) => Some(Message::Held(Modifiers::empty())),
        _ => None,
    }
}

fn key_pressed(event: Event, status: event::Status, window: window::Id) -> Option<Message> {
    let Event::Keyboard(keyboard::Event::KeyPressed {
        key,
        physical_key,
        modifiers,
        repeat,
        text,
        ..
    }) = event
    else {
        return None;
    };
    // The number row types letters on some layouts, the Czech one among them: the keys
    // the viewer's modes are on are told by where they are.
    let key = match physical_key {
        Physical::Code(Code::Digit1) => Key::Character("1".into()),
        Physical::Code(Code::Digit2) => Key::Character("2".into()),
        Physical::Code(Code::Digit3) => Key::Character("3".into()),
        _ => key,
    };
    let escape = matches!(key, Key::Named(Named::Escape));
    if status == event::Status::Captured && !escape {
        return None;
    }
    let moves = matches!(
        key,
        Key::Named(
            Named::ArrowUp | Named::ArrowDown | Named::PageUp | Named::PageDown | Named::Insert
        )
    );
    let typed = text.map(|text| text.to_string());
    (!repeat || moves).then_some(Message::Key(window, key, modifiers, typed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_name_is_one_entry_of_the_folder() {
        assert_eq!(entry_name("  photos "), Ok("photos".into()));
        assert!(entry_name("   ").is_err());
        assert!(entry_name("a/b").is_err());
        assert!(entry_name("/etc").is_err());
        assert!(entry_name("..").is_err());
    }
}
