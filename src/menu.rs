//! The menu a right click opens: what can be done with what the click was on, and only
//! what makes sense for it. The menu knows what to offer and how it looks; the app
//! does what is chosen.

use iced::alignment::Vertical;
use iced::keyboard::Key;
use iced::keyboard::key::Named;
use iced::widget::{Space, button, column, container, mouse_area, row, scrollable, text};
use iced::{Element, Length, Padding, Point, Size, Theme};

use crate::theme;
use crate::ui::plain;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Open,
    Run,
    /// Into an archive, as into a folder.
    Browse,
    /// An archive in the application the desktop has for it.
    OpenOutside,
    View,
    Edit,
    ExtractHere,
    ExtractOther,
    Copy,
    Paste,
    CopyOver,
    MoveOver,
    Rename,
    Delete,
    Permissions,
    CopyPath,
    ShowInFiles,
    NewFolder,
    NewFile,
    Reload,
}

impl Item {
    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Run => "Run",
            Self::Browse => "Go into the archive",
            Self::OpenOutside => "Open in its application",
            Self::View => "View",
            Self::Edit => "Edit",
            Self::ExtractHere => "Extract here",
            Self::ExtractOther => "Extract to the other pane",
            Self::Copy => "Copy",
            Self::Paste => "Paste",
            Self::CopyOver => "Copy to the other pane",
            Self::MoveOver => "Move to the other pane",
            Self::Rename => "Rename",
            Self::Delete => "Delete",
            Self::Permissions => "Permissions",
            Self::CopyPath => "Copy the path",
            Self::ShowInFiles => "Show in Files",
            Self::NewFolder => "New folder",
            Self::NewFile => "New file",
            Self::Reload => "Read the folder again",
        }
    }

    /// The key that does the same, where there is one.
    fn key(self) -> &'static str {
        match self {
            Self::Open | Self::Run => "Enter",
            Self::Browse => "Ctrl+PgDn",
            Self::View => "F3",
            Self::Edit => "F4",
            Self::Copy => "Ctrl+C",
            Self::Paste => "Ctrl+V",
            Self::CopyOver => "F5",
            Self::MoveOver => "F6",
            Self::Rename => "Shift+F6",
            Self::Delete => "F8",
            Self::Permissions => "Ctrl+P",
            Self::NewFolder => "F7",
            Self::NewFile => "Shift+F4",
            Self::Reload => "Ctrl+R",
            _ => "",
        }
    }
}

/// What the click was on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum On {
    /// No row of an entry: the folder itself.
    Folder,
    /// One entry.
    Entry(Kind),
    /// Several entries that are selected.
    Several,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Dir,
    /// With whether it is a file of the local disk, which can be unpacked beside
    /// itself.
    Archive {
        local: bool,
    },
    Program,
    File,
}

#[derive(Debug, Clone, Copy)]
pub struct Facts {
    pub on: On,
    /// The folder is on the local disk, where Files can show it.
    pub local: bool,
    /// The folder is in an archive, where there are no permissions to set.
    pub in_archive: bool,
}

/// The items in their groups, which the menu draws apart.
fn offered(facts: &Facts) -> Vec<Vec<Item>> {
    let paste = Some(Item::Paste);
    let files = facts.local.then_some(Item::ShowInFiles);
    let mut groups = match facts.on {
        On::Folder => vec![
            paste.into_iter().collect(),
            vec![Item::NewFolder, Item::NewFile],
            (Some(Item::Reload).into_iter())
                .chain(Some(Item::CopyPath))
                .chain(files)
                .collect(),
        ],
        On::Entry(kind) => {
            let open = match kind {
                Kind::Dir => vec![Item::Open],
                Kind::Archive { .. } => {
                    vec![Item::Browse, Item::OpenOutside, Item::View, Item::Edit]
                }
                Kind::Program => vec![Item::Run, Item::View, Item::Edit],
                Kind::File => vec![Item::Open, Item::View, Item::Edit],
            };
            let extract = match kind {
                Kind::Archive { local: true } => vec![Item::ExtractHere, Item::ExtractOther],
                _ => Vec::new(),
            };
            let permissions = (!facts.in_archive).then_some(Item::Permissions);
            vec![
                open,
                extract,
                Some(Item::Copy).into_iter().chain(paste).collect(),
                vec![Item::CopyOver, Item::MoveOver],
                [Some(Item::Rename), Some(Item::Delete), permissions]
                    .into_iter()
                    .flatten()
                    .collect(),
                Some(Item::CopyPath).into_iter().chain(files).collect(),
            ]
        }
        On::Several => vec![
            Some(Item::Copy).into_iter().chain(paste).collect(),
            vec![Item::CopyOver, Item::MoveOver],
            (Some(Item::Delete).into_iter())
                .chain((!facts.in_archive).then_some(Item::Permissions))
                .collect(),
        ],
    };
    groups.retain(|group| !group.is_empty());
    groups
}

#[derive(Debug, Clone)]
pub enum Message {
    Chosen(Item),
    Close,
}

/// What the app does after the menu took a key.
pub enum Outcome {
    None,
    Close,
    Do(Item),
}

const WIDTH: f32 = 290.0;
const ITEM_HEIGHT: f32 = 28.0;
const RULE_HEIGHT: f32 = 9.0;
const PADDING: f32 = 6.0;
/// Kept free between the menu and the edge of the window.
const EDGE: f32 = 6.0;

pub struct Menu {
    groups: Vec<Vec<Item>>,
    /// The item the keys are on, counted through the groups.
    picked: Option<usize>,
    /// Where the pointer was: the menu's top left corner, if it fits there.
    at: Point,
}

impl Menu {
    pub fn new(facts: &Facts, at: Point) -> Self {
        Self {
            groups: offered(facts),
            picked: None,
            at,
        }
    }

    fn items(&self) -> impl Iterator<Item = Item> + '_ {
        self.groups.iter().flatten().copied()
    }

    pub fn key(&mut self, key: &Key) -> Outcome {
        let count = self.items().count();
        match key.as_ref() {
            Key::Named(Named::Escape) => return Outcome::Close,
            Key::Named(Named::ArrowDown) => {
                self.picked = Some(self.picked.map_or(0, |picked| (picked + 1) % count.max(1)));
            }
            Key::Named(Named::ArrowUp) => {
                let last = count.saturating_sub(1);
                self.picked = Some(match self.picked {
                    Some(picked) if picked > 0 => picked - 1,
                    _ => last,
                });
            }
            Key::Named(Named::Home) => self.picked = Some(0),
            Key::Named(Named::End) => self.picked = Some(count.saturating_sub(1)),
            Key::Named(Named::Enter) => {
                return match self.picked.and_then(|picked| self.items().nth(picked)) {
                    Some(item) => Outcome::Do(item),
                    None => Outcome::None,
                };
            }
            _ => {}
        }
        Outcome::None
    }

    fn height(&self) -> f32 {
        let items = self.items().count() as f32;
        let rules = self.groups.len().saturating_sub(1) as f32;
        items * ITEM_HEIGHT + rules * RULE_HEIGHT + 2.0 * PADDING + 2.0
    }

    /// The menu over a window of that size: a layer that takes every click, and
    /// closes on one beside the menu.
    pub fn view(&self, window: Size) -> Element<'_, Message> {
        let mut lines = column![];
        let mut number = 0;
        for (place, group) in self.groups.iter().enumerate() {
            if place > 0 {
                let rule =
                    container(Space::new().width(Length::Fill).height(1.0)).style(theme::divider);
                lines = lines.push(container(rule).padding([RULE_HEIGHT / 2.0 - 0.5, 4.0]));
            }
            for item in group {
                let picked = self.picked == Some(number);
                number += 1;
                let key = text(item.key())
                    .size(12)
                    .style(|theme: &Theme| text::Style {
                        color: Some(theme::muted(theme)),
                    });
                let line = row![plain(item.label()).width(Length::Fill), key]
                    .spacing(12)
                    .height(Length::Fill)
                    .align_y(Vertical::Center);
                lines = lines.push(
                    button(line)
                        .width(Length::Fill)
                        .height(ITEM_HEIGHT)
                        .padding([0.0, 10.0])
                        .style(theme::menu_item(picked))
                        .on_press(Message::Chosen(*item)),
                );
            }
        }
        // In a window too low for it the menu is as high as the window, and scrolls.
        let height = self
            .height()
            .min(window.height - 2.0 * EDGE)
            .max(ITEM_HEIGHT);
        let menu = container(scrollable(lines).spacing(4))
            .width(WIDTH)
            .height(height)
            .padding(PADDING)
            .style(theme::card);
        let fit = |at: f32, size: f32, room: f32| at.min(room - size - EDGE).max(EDGE);
        let place = Padding {
            left: fit(self.at.x, WIDTH, window.width),
            top: fit(self.at.y, height, window.height),
            ..Padding::ZERO
        };
        mouse_area(
            container(menu)
                .padding(place)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_press(Message::Close)
        .on_right_press(Message::Close)
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(on: On) -> Facts {
        Facts {
            on,
            local: true,
            in_archive: false,
        }
    }

    fn all(facts: &Facts) -> Vec<Item> {
        offered(facts).into_iter().flatten().collect()
    }

    #[test]
    fn what_is_offered_fits_what_the_click_was_on() {
        let dir = all(&facts(On::Entry(Kind::Dir)));
        assert!(dir.contains(&Item::Open) && !dir.contains(&Item::View));
        assert!(!dir.contains(&Item::ExtractHere) && !dir.contains(&Item::Run));

        let archive = all(&facts(On::Entry(Kind::Archive { local: true })));
        for item in [Item::Browse, Item::ExtractHere, Item::ExtractOther] {
            assert!(archive.contains(&item), "{item:?}");
        }
        assert!(!archive.contains(&Item::Open));
        let remote = all(&facts(On::Entry(Kind::Archive { local: false })));
        assert!(remote.contains(&Item::Browse) && !remote.contains(&Item::ExtractHere));

        let program = all(&facts(On::Entry(Kind::Program)));
        assert!(program.contains(&Item::Run) && !program.contains(&Item::Open));

        let several = all(&facts(On::Several));
        assert!(several.contains(&Item::Delete) && several.contains(&Item::CopyOver));
        assert!(!several.contains(&Item::Rename) && !several.contains(&Item::View));

        let folder = all(&facts(On::Folder));
        assert!(folder.contains(&Item::NewFolder) && !folder.contains(&Item::Delete));
    }

    #[test]
    fn files_and_permissions_come_only_where_they_work() {
        let file = facts(On::Entry(Kind::File));
        assert!(all(&file).contains(&Item::ShowInFiles));
        assert!(all(&file).contains(&Item::Permissions));

        let in_archive = Facts {
            local: false,
            in_archive: true,
            ..file
        };
        let offered = all(&in_archive);
        assert!(offered.contains(&Item::Paste));
        assert!(!offered.contains(&Item::ShowInFiles));
        assert!(!offered.contains(&Item::Permissions));
    }

    #[test]
    fn the_keys_walk_the_items_and_enter_takes_one() {
        let mut menu = Menu::new(&facts(On::Entry(Kind::Dir)), Point::ORIGIN);
        let key = |named| Key::Named(named);
        assert!(matches!(menu.key(&key(Named::Enter)), Outcome::None));
        menu.key(&key(Named::ArrowDown));
        assert!(matches!(
            menu.key(&key(Named::Enter)),
            Outcome::Do(Item::Open)
        ));
        menu.key(&key(Named::ArrowUp));
        assert!(matches!(
            menu.key(&key(Named::Enter)),
            Outcome::Do(Item::ShowInFiles)
        ));
        menu.key(&key(Named::ArrowDown));
        assert!(matches!(
            menu.key(&key(Named::Enter)),
            Outcome::Do(Item::Open)
        ));
        assert!(matches!(menu.key(&key(Named::Escape)), Outcome::Close));
    }
}
