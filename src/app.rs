//! The window: two panes side by side, one of them active, and the keys that drive them.

use std::path::PathBuf;

use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::row;
use iced::{Element, Size, Subscription, Task, window};

use crate::fs::{self, Location};
use crate::launcher;
use crate::pane::{self, Motion, Pane};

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
    Pane(Side, pane::Message),
    Key(Key, Modifiers),
    WindowOpened(window::Id),
    Resized(Size),
    Launched(Side, Result<(), String>),
    #[cfg(feature = "tasket")]
    Probe(tasket_probe::Message),
}

pub struct App {
    panes: [Pane; 2],
    active: Side,
    #[cfg(feature = "tasket")]
    probe: tasket_probe::Probe,
}

impl App {
    /// The left pane starts where the app was started from, the right one at home.
    pub fn boot() -> (Self, Task<Message>) {
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let started_in = std::env::current_dir().unwrap_or_else(|_| home.clone());
        let (left, list_left) = Pane::new(Location::local(started_in));
        let (right, list_right) = Pane::new(Location::local(home));
        let app = Self {
            panes: [left, right],
            active: Side::Left,
            #[cfg(feature = "tasket")]
            probe: tasket_probe::Probe::new(),
        };
        let tasks = Task::batch([
            list_left.map(|message| Message::Pane(Side::Left, message)),
            list_right.map(|message| Message::Pane(Side::Right, message)),
            window::latest()
                .and_then(window::size)
                .map(Message::Resized),
        ]);
        (app, tasks)
    }

    #[cfg(test)]
    pub fn showing(left: Location, right: Location) -> Self {
        Self {
            panes: [Pane::new(left).0, Pane::new(right).0],
            active: Side::Left,
            #[cfg(feature = "tasket")]
            probe: tasket_probe::Probe::new(),
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            keyboard::listen().filter_map(pressed),
            // The size at boot can be asked for before the window exists, and not every
            // desktop sends a resize when it opens.
            window::open_events().map(Message::WindowOpened),
            window::resize_events().map(|(_, size)| Message::Resized(size)),
            #[cfg(feature = "tasket")]
            self.probe.subscription().map(Message::Probe),
        ])
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Pane(side, message) => {
                if matches!(
                    message,
                    pane::Message::Pressed(_) | pane::Message::Opened(_)
                ) {
                    self.active = side;
                }
                self.pane(side, message)
            }
            Message::Key(key, modifiers) => self.key(&key, modifiers),
            Message::WindowOpened(id) => window::size(id).map(Message::Resized),
            Message::Resized(size) => {
                for pane in &mut self.panes {
                    pane.set_height(size.height);
                }
                Task::none()
            }
            Message::Launched(side, launched) => {
                if let Err(err) = launched {
                    self.panes[side.index()].notify(err);
                }
                Task::none()
            }
            #[cfg(feature = "tasket")]
            Message::Probe(message) => self.probe.update(message).map(Message::Probe),
        }
    }

    fn key(&mut self, key: &Key, modifiers: Modifiers) -> Task<Message> {
        let message = match key.as_ref() {
            Key::Named(Named::Tab) => {
                self.active = self.active.other();
                return Task::none();
            }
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
            _ => return Task::none(),
        };
        self.pane(self.active, message)
    }

    fn pane(&mut self, side: Side, message: pane::Message) -> Task<Message> {
        match self.panes[side.index()].update(message) {
            pane::Action::None => Task::none(),
            pane::Action::Run(task) => task.map(move |message| Message::Pane(side, message)),
            pane::Action::Activate(path) => self.launch(side, path),
        }
    }

    fn launch(&mut self, side: Side, path: PathBuf) -> Task<Message> {
        let pane = &mut self.panes[side.index()];
        let Some(local) = pane.location().backend.local_path(&path) else {
            pane.notify("Files of this location cannot be opened".to_owned());
            return Task::none();
        };
        Task::perform(
            fs::off_thread(move || launcher::open(&local)),
            move |launched| Message::Launched(side, launched),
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
        let content: Element<'_, Message> =
            row![pane(Side::Left), pane(Side::Right)].spacing(1).into();
        #[cfg(feature = "tasket")]
        let content = self.probe.wrap(content, Message::Probe);
        content
    }
}

/// A held key repeats only where that moves the cursor: Enter held a moment too long
/// must not open a file a dozen times.
fn pressed(event: keyboard::Event) -> Option<Message> {
    let keyboard::Event::KeyPressed {
        key,
        modifiers,
        repeat,
        ..
    } = event
    else {
        return None;
    };
    let moves = matches!(
        key,
        Key::Named(
            Named::ArrowUp | Named::ArrowDown | Named::PageUp | Named::PageDown | Named::Insert
        )
    );
    (!repeat || moves).then_some(Message::Key(key, modifiers))
}
