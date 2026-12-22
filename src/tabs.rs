//! The tabs of one side of the window: each a pane of its own, one of them shown.
//!
//! A tab that is not shown is not kept up to date; it reads its folder again when it
//! comes back into view.

use std::ffi::OsString;
use std::path::PathBuf;

use iced::alignment::Vertical;
use iced::widget::{button, column, container, mouse_area, row, space, text, toggler};
use iced::{Element, Length, Size, Task};

use crate::fs::Location;
use crate::pane::{self, Pane};
use crate::session;
use crate::theme;
use crate::ui::{here, plain};

const BAR_HEIGHT: f32 = 36.0;
/// The widest and the narrowest a tab gets; between them the tabs share the side.
const TAB_WIDTH: f32 = 180.0;
const TAB_WIDTH_LEAST: f32 = 44.0;
const TAB_GAP: f32 = 4.0;
/// The room the button for a new tab takes.
const ADD_WIDTH: f32 = 30.0;
/// The frame around the pane.
const FRAME: f32 = 1.0;
/// The room the switch for hidden entries takes at the end of a bar.
const SWITCH_WIDTH: f32 = 96.0;

#[derive(Debug, Clone)]
pub enum Message {
    /// For the pane of the tab with that id, which may be closed by now.
    Pane(u64, pane::Message),
    Chosen(usize),
    Closed(usize),
    Added,
    /// The pointer came over the tab at that place, or left it.
    Hovered(usize),
    Unhovered(usize),
    /// The switch for hidden entries was set.
    Hidden(bool),
}

impl Message {
    /// A click on this side of the window, which the keys then go to.
    pub fn is_click(&self) -> bool {
        match self {
            Self::Pane(_, message) => matches!(
                message,
                pane::Message::Pressed(_)
                    | pane::Message::PressedBeside
                    | pane::Message::Opened(_)
                    | pane::Message::EditPath
                    | pane::Message::CopyPath
                    | pane::Message::Sorted(_)
            ),
            Self::Chosen(_) | Self::Closed(_) | Self::Added => true,
            Self::Hovered(_) | Self::Unhovered(_) | Self::Hidden(_) => false,
        }
    }
}

/// What the app does after the tabs took a message.
pub enum Action {
    None,
    Run(Task<Message>),
    /// Enter on a file, with its path in the location of the tab shown.
    Activate(PathBuf),
    /// Hidden entries are to be shown, or not, in every tab of the window.
    ShowHidden(bool),
    /// A right click in the tab shown: see [`pane::Action::Menu`].
    Menu {
        on_entry: bool,
        long: bool,
    },
}

pub struct Tabs {
    tabs: Vec<Tab>,
    shown: usize,
    ids: u64,
    size: Size,
    /// The place of the tab under the pointer, which shows its cross. A place and not
    /// a tab: Iced tells of the pointer by place too, so a tab that comes to be under
    /// the pointer as tabs open and close is known to be there without a word.
    hovered: Option<usize>,
    show_hidden: bool,
    /// This side's bar ends with the switch for hidden entries.
    has_switch: bool,
}

struct Tab {
    /// Tells the tab from the others for as long as the app runs: an answer that was
    /// on its way while tabs were closed or reordered still finds its own.
    id: u64,
    pane: Pane,
    /// Where the tab was on the local disk before it went to a server.
    local_before: Option<Location>,
}

impl Tabs {
    pub fn new(location: Location) -> (Self, Task<Message>) {
        let mut tabs = Self {
            tabs: Vec::new(),
            shown: 0,
            ids: 0,
            size: Size::ZERO,
            hovered: None,
            show_hidden: true,
            has_switch: false,
        };
        let task = tabs.insert(0, location, None);
        (tabs, task)
    }

    /// The tabs of the last run. Without any, one on the home folder.
    pub fn restored(last: &session::Tabs) -> (Self, Task<Message>) {
        let mut dirs = last.dirs.iter().cloned();
        let first = dirs.next().unwrap_or_else(home);
        let (mut tabs, first_listed) = Self::new(Location::local(first));
        let mut listed = vec![first_listed];
        for dir in dirs {
            let at = tabs.tabs.len();
            listed.push(tabs.insert(at, Location::local(dir), None));
        }
        tabs.shown = last.shown.min(tabs.tabs.len() - 1);
        (tabs, Task::batch(listed))
    }

    /// What to show again in the next run: a tab on a server as the local folder it
    /// came from.
    pub fn session(&self) -> session::Tabs {
        let local = |tab: &Tab| {
            let location = tab.pane.location();
            if location.is_local() {
                location.dir.clone()
            } else {
                tab.local_before
                    .as_ref()
                    .map_or_else(home, |before| before.dir.clone())
            }
        };
        session::Tabs {
            dirs: self.tabs.iter().map(local).collect(),
            shown: self.shown,
        }
    }

    pub fn current(&self) -> &Pane {
        &self.tabs[self.shown].pane
    }

    pub fn current_mut(&mut self) -> &mut Pane {
        &mut self.tabs[self.shown].pane
    }

    /// `message` as one for the tab shown.
    pub fn to_current(&self, message: pane::Message) -> Message {
        Message::Pane(self.tabs[self.shown].id, message)
    }

    pub fn update(&mut self, message: Message) -> Action {
        match message {
            Message::Pane(id, message) => {
                let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
                    return Action::None;
                };
                match tab.pane.update(message) {
                    pane::Action::None => Action::None,
                    pane::Action::Run(task) => Action::Run(from_pane(id, task)),
                    pane::Action::Activate(path) => Action::Activate(path),
                    pane::Action::Menu { on_entry, long } => Action::Menu { on_entry, long },
                }
            }
            Message::Chosen(index) => Action::Run(self.show(index)),
            Message::Closed(index) => Action::Run(self.close(index)),
            Message::Added => Action::Run(self.add()),
            Message::Hidden(show) => Action::ShowHidden(show),
            Message::Hovered(index) => {
                self.hovered = Some(index);
                Action::None
            }
            Message::Unhovered(index) => {
                if self.hovered == Some(index) {
                    self.hovered = None;
                }
                Action::None
            }
        }
    }

    /// A new tab next to the one shown, on the same folder.
    pub fn add(&mut self) -> Task<Message> {
        let tab = &mut self.tabs[self.shown];
        tab.pane.drop_path_edit();
        let location = tab.pane.location().clone();
        let local_before = tab.local_before.clone();
        self.shown += 1;
        self.insert(self.shown, location, local_before)
    }

    pub fn close_current(&mut self) -> Task<Message> {
        self.close(self.shown)
    }

    /// The tab after the one shown, or before it, around the ends.
    pub fn step(&mut self, forward: bool) -> Task<Message> {
        let count = self.tabs.len();
        let by = if forward { 1 } else { count - 1 };
        self.show((self.shown + by) % count)
    }

    /// Reads the folder of the tab shown again, with the cursor on `focus`, or left
    /// where it is.
    pub fn refresh(&mut self, focus: Option<OsString>) -> Task<Message> {
        let tab = &mut self.tabs[self.shown];
        from_pane(tab.id, tab.pane.refresh(focus))
    }

    /// See [`Pane::reread`].
    /// Shows that folder in the tab that is shown, with the cursor on that name.
    pub fn open_at(&mut self, location: Location, name: OsString) -> Task<Message> {
        let tab = &mut self.tabs[self.shown];
        from_pane(tab.id, tab.pane.open_at(location, name))
    }

    pub fn reread(&mut self) -> Task<Message> {
        let tab = &mut self.tabs[self.shown];
        from_pane(tab.id, tab.pane.reread())
    }

    /// The tab shown goes to the server, or into the archive, and remembers where it
    /// was on the local disk.
    pub fn connect(&mut self, server: Location) -> Task<Message> {
        let tab = &mut self.tabs[self.shown];
        if tab.pane.location().is_local() {
            tab.local_before = Some(tab.pane.location().clone());
        }
        from_pane(tab.id, tab.pane.open(server))
    }

    /// The tab shown leaves the server for where it was on the local disk.
    pub fn disconnect(&mut self) -> Task<Message> {
        let tab = &mut self.tabs[self.shown];
        if tab.pane.location().is_local() {
            return Task::none();
        }
        let back = tab
            .local_before
            .take()
            .unwrap_or_else(|| Location::local(home()));
        from_pane(tab.id, tab.pane.open(back))
    }

    /// The room the side has to draw in.
    /// The bar of this side ends with the switch for hidden entries. It is one switch
    /// for the window, so one side has it.
    pub fn with_hidden_switch(mut self) -> Self {
        self.has_switch = true;
        self
    }

    pub fn shows_hidden(&self) -> bool {
        self.show_hidden
    }

    /// In every tab, and in the ones opened from now on.
    pub fn show_hidden(&mut self, show: bool) {
        self.show_hidden = show;
        for tab in &mut self.tabs {
            tab.pane.show_hidden(show);
        }
    }

    pub fn set_size(&mut self, size: Size) {
        self.size = size;
        for tab in &mut self.tabs {
            tab.pane.set_height(size.height - BAR_HEIGHT - 2.0 * FRAME);
        }
    }

    /// A tab that fills its share of a row cannot be told how wide to be at most, so
    /// the width is worked out here.
    fn tab_width(&self) -> f32 {
        let switch = if self.has_switch { SWITCH_WIDTH } else { 0.0 };
        let share = (self.size.width - ADD_WIDTH - switch) / self.tabs.len() as f32 - TAB_GAP;
        share.clamp(TAB_WIDTH_LEAST, TAB_WIDTH)
    }

    fn insert(
        &mut self,
        index: usize,
        location: Location,
        local_before: Option<Location>,
    ) -> Task<Message> {
        self.ids += 1;
        let id = self.ids;
        let (mut pane, task) = Pane::new(location);
        pane.set_height(self.size.height - BAR_HEIGHT - 2.0 * FRAME);
        pane.show_hidden(self.show_hidden);
        self.tabs.insert(
            index,
            Tab {
                id,
                pane,
                local_before,
            },
        );
        from_pane(id, task)
    }

    fn show(&mut self, index: usize) -> Task<Message> {
        if index >= self.tabs.len() || index == self.shown {
            return Task::none();
        }
        self.tabs[self.shown].pane.drop_path_edit();
        self.shown = index;
        self.refresh(None)
    }

    /// The last tab stays: a side always shows something.
    fn close(&mut self, index: usize) -> Task<Message> {
        if index >= self.tabs.len() || self.tabs.len() == 1 {
            return Task::none();
        }
        self.tabs.remove(index);
        if index < self.shown {
            self.shown -= 1;
            return Task::none();
        }
        if index > self.shown {
            return Task::none();
        }
        self.shown = self.shown.min(self.tabs.len() - 1);
        self.refresh(None)
    }
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

fn from_pane(id: u64, task: Task<pane::Message>) -> Task<Message> {
    task.map(move |message| Message::Pane(id, message))
}

/// The folder's name, as there is no room for the path.
fn caption(location: &Location) -> String {
    if let Some(name) = location.dir.file_name() {
        return name.to_string_lossy().into_owned();
    }
    match location.backend.outside() {
        Some((_, name)) => name.to_string_lossy().into_owned(),
        None if location.is_local() => "/".to_owned(),
        None => location.backend.label(),
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Tabs {
    pub fn view(&self, active: bool) -> Element<'_, Message> {
        let tabs = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| self.tab(index, tab, active));
        let add = here(
            button(text("+").size(16))
                .padding([2.0, 9.0])
                .style(theme::quiet_button)
                .on_press(Message::Added),
        );
        let mut bar = row(tabs)
            .push(add)
            .spacing(TAB_GAP)
            .align_y(Vertical::Center);
        if self.has_switch {
            let switch = toggler(self.show_hidden)
                .label("Hidden")
                .size(16)
                .text_size(13)
                .spacing(6)
                .style(theme::switch)
                .on_toggle(Message::Hidden);
            bar = bar.push(space::horizontal()).push(here(
                container(switch)
                    .width(SWITCH_WIDTH)
                    .align_x(iced::alignment::Horizontal::Right),
            ));
        }
        let bar = container(bar)
            .height(BAR_HEIGHT)
            .width(Length::Fill)
            .align_y(Vertical::Center)
            .clip(true);
        let tab = &self.tabs[self.shown];
        let id = tab.id;
        let pane = tab
            .pane
            .view(active)
            .map(move |message| Message::Pane(id, message));
        let framed = container(pane)
            .padding(FRAME)
            .style(move |theme| theme::side(theme, active));
        column![bar, framed].into()
    }

    fn tab(&self, index: usize, tab: &Tab, active: bool) -> Element<'_, Message> {
        let shown = index == self.shown;
        let name = plain(caption(tab.pane.location())).size(13);
        // The same height with the cross and without it.
        let name = container(name).height(18).align_y(Vertical::Center);
        let mut label = row![container(name).width(Length::Fill).clip(true)]
            .spacing(6)
            .align_y(Vertical::Center);
        if self.tabs.len() > 1 {
            // Only on the tab under the pointer; its room is kept on the others, so
            // that the names do not move as the pointer goes over the tabs.
            let cross = button(text("\u{d7}").size(14)).padding([0.0, 5.0]);
            label = label.push(if self.hovered == Some(index) {
                here(
                    cross
                        .style(theme::quiet_button)
                        .on_press(Message::Closed(index)),
                )
            } else {
                cross.style(theme::unseen_button).into()
            });
        }
        let tab = button(label)
            .width(Length::Fill)
            .padding([4.0, 10.0])
            .style(move |theme, status| theme::tab(theme, status, shown, active))
            .on_press(Message::Chosen(index));
        let tab = mouse_area(here(tab))
            .on_enter(Message::Hovered(index))
            .on_exit(Message::Unhovered(index));
        container(tab).width(self.tab_width()).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    fn tabs(dir: &TestDir) -> Tabs {
        Tabs::new(Location::local(dir.path().to_owned())).0
    }

    fn shown_dir(tabs: &Tabs) -> PathBuf {
        tabs.current().location().dir.clone()
    }

    #[test]
    fn a_new_tab_opens_next_to_the_one_shown_on_the_same_folder() {
        let dir = TestDir::new();
        let mut tabs = tabs(&dir);
        let _ = tabs.add();
        assert_eq!((tabs.tabs.len(), tabs.shown), (2, 1));
        assert_eq!(shown_dir(&tabs), dir.path());

        let _ = tabs.step(true);
        assert_eq!(tabs.shown, 0);
        let _ = tabs.add();
        let ids: Vec<u64> = tabs.tabs.iter().map(|tab| tab.id).collect();
        assert_eq!((ids, tabs.shown), (vec![1, 3, 2], 1));
        let _ = tabs.step(false);
        let _ = tabs.step(false);
        assert_eq!(tabs.shown, 2);
    }

    #[test]
    fn closing_keeps_the_tab_shown_in_view_and_the_last_tab_open() {
        let dir = TestDir::new();
        let mut tabs = tabs(&dir);
        let _ = tabs.add();
        let _ = tabs.add();
        let shown = tabs.tabs[2].id;

        let _ = tabs.update(Message::Closed(0));
        assert_eq!(tabs.tabs[tabs.shown].id, shown);
        let _ = tabs.close_current();
        assert_eq!((tabs.tabs.len(), tabs.shown), (1, 0));
        let _ = tabs.close_current();
        assert_eq!(tabs.tabs.len(), 1);
    }

    #[test]
    fn a_listing_reaches_its_own_tab_and_none_once_that_is_closed() {
        let dir = TestDir::new();
        std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
        let mut tabs = tabs(&dir);
        let _ = tabs.add();
        let listed = || pane::Message::Listed {
            generation: 1,
            listing: crate::fs::Backend::list(&crate::fs::local::Local, dir.path())
                .map_err(|err| err.to_string()),
        };

        let _ = tabs.update(Message::Pane(1, listed()));
        assert!(!tabs.current().holds("a.txt".as_ref()), "tab 2 is shown");
        let _ = tabs.step(true);
        assert!(tabs.current().holds("a.txt".as_ref()));

        let _ = tabs.update(Message::Closed(1));
        assert!(matches!(
            tabs.update(Message::Pane(2, listed())),
            Action::None
        ));
    }

    #[test]
    fn the_cross_is_on_the_tab_under_the_pointer() {
        let dir = TestDir::new();
        let mut tabs = tabs(&dir);
        let _ = tabs.add();
        let _ = tabs.add();
        let _ = tabs.update(Message::Hovered(1));
        let _ = tabs.update(Message::Unhovered(0));
        assert_eq!(tabs.hovered, Some(1), "leaving another tab changes nothing");

        // The tab that takes the closed one's place is under the pointer now.
        let _ = tabs.update(Message::Closed(1));
        assert_eq!(tabs.hovered, Some(1));
        let _ = tabs.update(Message::Unhovered(1));
        assert_eq!(tabs.hovered, None);
    }

    #[test]
    fn the_tabs_of_a_run_are_the_tabs_of_the_next() {
        let dir = TestDir::new();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let (mut tabs, _) = Tabs::restored(&session::Tabs {
            dirs: vec![dir.path().to_owned(), sub.clone()],
            shown: 1,
        });
        assert_eq!(shown_dir(&tabs), sub);
        assert_eq!(tabs.tabs.len(), 2);

        // A tab on a server is kept as the folder it left.
        let server = crate::fs::ftp::fake::FakeServer::start();
        let _ = tabs.connect(Location {
            backend: std::sync::Arc::new(server.connect()),
            dir: PathBuf::from("/"),
        });
        let _ = tabs.update(Message::Pane(
            2,
            pane::Message::Listed {
                generation: 2,
                listing: Ok(Vec::new()),
            },
        ));
        assert!(!tabs.current().location().is_local());
        assert_eq!(
            tabs.session(),
            session::Tabs {
                dirs: vec![dir.path().to_owned(), sub],
                shown: 1,
            }
        );
    }

    #[test]
    fn a_tab_comes_back_from_a_server_to_where_it_was() {
        let dir = TestDir::new();
        let server = crate::fs::ftp::fake::FakeServer::start();
        let mut tabs = tabs(&dir);
        let remote = Location {
            backend: std::sync::Arc::new(server.connect()),
            dir: PathBuf::from("/"),
        };
        let _ = tabs.connect(remote.clone());
        let _ = tabs.update(Message::Pane(
            1,
            pane::Message::Listed {
                generation: 2,
                listing: Ok(Vec::new()),
            },
        ));
        assert!(!tabs.current().location().is_local());
        assert_eq!(caption(tabs.current().location()), remote.backend.label());

        let _ = tabs.disconnect();
        let _ = tabs.update(Message::Pane(
            1,
            pane::Message::Listed {
                generation: 3,
                listing: Ok(Vec::new()),
            },
        ));
        assert_eq!(shown_dir(&tabs), dir.path());
    }
}
