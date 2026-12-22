//! The window: two sides, each with its tabs of panes, one side active, the keys that
//! drive them and what is asked or shown over them.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use iced::alignment::Vertical;
use iced::event::{self, Event};
use iced::keyboard::{
    self, Key, Modifiers,
    key::{Code, Named, Physical},
};
use iced::widget::{button, center, column, container, opaque, row, stack, text};
use iced::{Element, Length, Size, Subscription, Task, window};

use crate::connect::{self, Plan};
use crate::dialog::{self, Dialog};
use crate::editor;
use crate::edits::{Edits, Upload};
use crate::fs::ftp::{Failure, Fingerprint, Security};
use crate::fs::{self, Entry, Location};
use crate::launcher;
use crate::netrc::Netrc;
use crate::ops::{self, Existing, Job, Tracker, Transfer};
use crate::pane::{self, Motion};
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
    ("Ctrl+F", "FTP", "f"),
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
    Key(Key, Modifiers),
    /// A click on the bar, which stands for the key.
    Bar(Key, Modifiers),
    WindowOpened(window::Id),
    Resized(Size),
    Launched(Side, Result<(), String>),
    Dialog(dialog::Message),
    Viewer(viewer::Message),
    /// A folder was made or an entry renamed in the pane; the name is what it is now.
    Changed(Side, Result<OsString, String>),
    JobDone(Result<(), String>),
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
}

/// What the answer to a dialog sets off.
enum Pending {
    /// A job for each button that does not cancel.
    Jobs(Vec<Job>),
    NewFolder(Side),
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
}

pub struct App {
    /// The tabs of the left and of the right side; of each, one is shown.
    panes: [Tabs; 2],
    active: Side,
    modal: Option<Modal>,
    window_height: f32,
    dark: bool,
    connect_attempts: u64,
    /// The `.netrc` the logins are read from, each time a connection is asked for.
    netrc: Option<PathBuf>,
    trust: Trust,
    session: session::Store,
    edits: Edits,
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
        (app, tasks)
    }

    /// Without the user's `.netrc` and trusted certificates.
    pub fn starting(session: session::Store) -> (Self, Task<Message>) {
        let ((left, list_left), (right, list_right), active) = match session.last() {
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

    fn with(left: Tabs, right: Tabs) -> Self {
        Self {
            panes: [left, right],
            active: Side::Left,
            modal: None,
            window_height: 0.0,
            dark: false,
            connect_attempts: 0,
            netrc: None,
            trust: Trust::nowhere(),
            session: session::Store::nowhere(),
            edits: Edits::default(),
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

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = vec![
            event::listen_with(key_pressed),
            iced::system::theme_changes().map(Message::Mode),
            // The size at boot can be asked for before the window exists, and not every
            // desktop sends a resize when it opens.
            window::open_events().map(Message::WindowOpened),
            window::resize_events().map(|(_, size)| Message::Resized(size)),
        ];
        if matches!(self.modal, Some(Modal::Working(_))) {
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
                }
                self.tabs(side, message)
            }
            Message::Key(key, modifiers) => self.key(&key, modifiers),
            Message::Bar(key, modifiers) => {
                self.drop_path_edits();
                self.key(&key, modifiers)
            }
            Message::WindowOpened(id) => window::size(id).map(Message::Resized),
            Message::Resized(size) => {
                self.window_height = size.height;
                let side = Size::new((size.width - 3.0 * MARGIN) / 2.0, size.height - BAR_HEIGHT);
                for tabs in &mut self.panes {
                    tabs.set_size(side);
                }
                if let Some(Modal::Viewing(viewer)) = &mut self.modal {
                    viewer.set_height(size.height);
                }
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
            Message::Changed(side, Err(err)) => {
                self.panes[side.index()].current_mut().notify(err);
                Task::none()
            }
            Message::JobDone(done) => self.job_done(done),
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

    fn key(&mut self, key: &Key, modifiers: Modifiers) -> Task<Message> {
        match &mut self.modal {
            Some(Modal::Ask(dialog, _)) => {
                let outcome = dialog.key(key);
                return self.answer(outcome);
            }
            Some(Modal::Working(working)) => {
                if matches!(key, Key::Named(Named::Escape)) {
                    working.tracker.cancel();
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
            Key::Named(Named::F3) => return self.view_file(),
            Key::Named(Named::F4) => return self.edit_file(),
            Key::Named(Named::F5) => return self.ask_transfer(false),
            Key::Named(Named::F6) if modifiers.shift() => return self.ask_rename(),
            Key::Named(Named::F6) => return self.ask_transfer(true),
            Key::Named(Named::F7) => return self.ask_new_folder(),
            Key::Named(Named::F8 | Named::Delete) => return self.ask_delete(modifiers.shift()),
            Key::Named(Named::ArrowUp) => pane::Message::Move(Motion::Up),
            Key::Named(Named::ArrowDown) => pane::Message::Move(Motion::Down),
            Key::Named(Named::PageUp) => pane::Message::Move(Motion::PageUp),
            Key::Named(Named::PageDown) => pane::Message::Move(Motion::PageDown),
            Key::Named(Named::Home) => pane::Message::Move(Motion::Home),
            Key::Named(Named::End) => pane::Message::Move(Motion::End),
            Key::Named(Named::Enter) => pane::Message::Enter,
            Key::Named(Named::Backspace) => pane::Message::Parent,
            Key::Named(Named::Insert) => pane::Message::Select { advance: true },
            Key::Named(Named::Space) => pane::Message::Select { advance: false },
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
        }
    }

    /// Does to the tabs of the active side what a key asks for.
    fn on_tabs(&mut self, change: impl FnOnce(&mut Tabs) -> Task<tabs::Message>) -> Task<Message> {
        let side = self.active;
        change(&mut self.panes[side.index()]).map(move |message| Message::Pane(side, message))
    }

    fn refresh(&mut self, side: Side, focus: Option<OsString>) -> Task<Message> {
        self.panes[side.index()]
            .refresh(focus)
            .map(move |message| Message::Pane(side, message))
    }

    fn launch(&mut self, side: Side, path: PathBuf) -> Task<Message> {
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
    fn ask_transfer(&mut self, moving: bool) -> Task<Message> {
        let from = self.panes[self.active.index()].current();
        let to = self.panes[self.active.other().index()].current();
        let entries = from.marked();
        if entries.is_empty() {
            return Task::none();
        }
        let verb = if moving { "Move" } else { "Copy" };
        let clashes = to.count_held(&entries);
        let mut lines = vec![
            format!("{verb} {} to", described(&entries)),
            to.location().title(),
        ];
        let transfer = |existing| Transfer {
            from: from.location().clone(),
            entries: entries.clone(),
            to: to.location().clone(),
            existing,
        };
        let job = |existing| {
            if moving {
                Job::Move(transfer(existing))
            } else {
                Job::Copy(transfer(existing))
            }
        };
        if let Some(why) = transfer(Existing::Skip).refusal() {
            self.panes[self.active.index()]
                .current_mut()
                .notify(why.to_owned());
            return Task::none();
        }
        let (dialog, jobs) = if clashes == 0 {
            // Nothing of that name is there now. Should something turn up before the
            // job gets to it, it is left alone.
            let dialog = Dialog::confirm(verb, lines, &[verb], 0);
            (dialog, vec![job(Existing::Skip)])
        } else {
            lines.push(match (entries.len(), clashes) {
                (1, _) => "It is there already.".to_owned(),
                (_, 1) => "1 of them is there already.".to_owned(),
                _ => format!("{clashes} of them are there already."),
            });
            // Enter is on the answer that loses nothing.
            let dialog = Dialog::confirm(verb, lines, &["Overwrite", "Skip existing"], 1);
            (dialog, vec![job(Existing::Overwrite), job(Existing::Skip)])
        };
        self.ask(dialog, Pending::Jobs(jobs))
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
            Dialog::confirm("Delete", lines, &["Move to trash"], 0)
        } else {
            let lines = vec![
                format!("Delete {what} for good?"),
                "This cannot be undone.".to_owned(),
            ];
            // Enter is on Cancel.
            Dialog::confirm("Delete", lines, &["Delete"], 1)
        };
        let job = Job::Delete {
            from: pane.location().clone(),
            entries,
            trash,
        };
        self.ask(dialog, Pending::Jobs(vec![job]))
    }

    fn ask_new_folder(&mut self) -> Task<Message> {
        let dialog = Dialog::input("New folder", "Name of the folder", String::new(), "Create");
        self.ask(dialog, Pending::NewFolder(self.active))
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
            "Connect to FTP",
            "Server, as ftp.example.org or user@ftp.example.org:2121",
            String::new(),
            "Connect",
        )
        .with_choices(netrc.logins().map(server_choice).collect());
        self.ask(dialog, Pending::Connect(self.active, netrc))
    }

    fn connect_to(&mut self, side: Side, typed: &str, netrc: &Netrc) -> Task<Message> {
        let plan = match connect::plan(typed, netrc) {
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
        let line = format!("Password of {} at {}", plan.account.user, plan.account.host);
        let dialog = Dialog::secret("Connect to FTP", &line, "Connect");
        self.ask(dialog, Pending::Password(side, plan))
    }

    /// With the certificates the user trusts for the server, should its own fail the
    /// check.
    fn connect_encrypted(&mut self, side: Side, plan: Plan) -> Task<Message> {
        let trusted = self.trust.trusted(&plan.account.host, plan.account.port);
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
        Task::perform(connect::open(plan, security), move |opened| {
            Message::Connected(attempt, opened)
        })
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
            Pending::NewFolder(side) => self.make_folder(side, input.unwrap_or_default()),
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
                let _ = self.trust.trust(&account.host, account.port, fingerprint);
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
        if let Some(Modal::Working(working)) = self.modal.take() {
            let state = working.tracker.state();
            let mut counted = format!("{}: {}", working.verb, state.done);
            if state.skipped > 0 {
                counted.push_str(&format!(", skipped: {}", state.skipped));
            }
            report = Some(counted);
        }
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
        tasks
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
        };
        let content: Element<'_, Message> = match (&self.modal, over) {
            (Some(Modal::Viewing(viewer)), _) => viewer.view().map(Message::Viewer),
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
            let label = row![keycap, text(does).size(13)]
                .spacing(6)
                .align_y(Vertical::Center);
            here(
                button(label)
                    .style(theme::quiet_button)
                    .padding([5.0, 8.0])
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
fn key_pressed(event: Event, status: event::Status, _window: window::Id) -> Option<Message> {
    let Event::Keyboard(keyboard::Event::KeyPressed {
        key,
        physical_key,
        modifiers,
        repeat,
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
    (!repeat || moves).then_some(Message::Key(key, modifiers))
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
