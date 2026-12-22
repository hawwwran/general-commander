//! A question over the window: some lines, perhaps a field to type in, and buttons. The
//! last button always cancels. What an answer means is the app's to know; the dialog only
//! tells which button was chosen.
//!
//! A field can come with choices: the ones that hold what is typed are listed under it,
//! a card each, and Up and Down pick one in place of the typed text.

use iced::alignment::Vertical;
use iced::keyboard::{Key, key::Named};
use iced::widget::{button, column, container, row, text, text_input};
use iced::{Element, Length, Task, Theme};

use crate::theme;
use crate::ui::{here, plain};

const INPUT: &str = "dialog-input";
const WIDTH: f32 = 460.0;
/// How many choices are listed at once.
const CHOICES: usize = 8;

#[derive(Debug, Clone)]
pub enum Message {
    Typed(String),
    Pressed(usize),
    Submitted,
    /// A click on one of the listed choices.
    Picked(usize),
}

/// What a field can be filled with in one go.
#[derive(Debug, Clone)]
pub struct Choice {
    /// What the field is taken to hold when the choice is picked.
    pub input: String,
    pub name: String,
    /// What tells the choice from others of the same name, shown beside it.
    pub detail: String,
}

pub enum Outcome {
    Open,
    Cancelled,
    Chosen {
        button: usize,
        /// What the field holds, for a dialog that has one.
        input: Option<String>,
    },
}

pub struct Dialog {
    title: String,
    lines: Vec<String>,
    input: Option<String>,
    /// The field shows dots for what is typed.
    secret: bool,
    choices: Vec<Choice>,
    /// The listed choice that Up and Down are on.
    picked: Option<usize>,
    buttons: Vec<&'static str>,
    focus: usize,
    /// A key that presses a button wherever the focus is.
    shortcut: Option<(Named, usize)>,
}

impl Dialog {
    /// `buttons` without the cancelling one; `focus` is the button Enter presses, and
    /// may be `buttons.len()` for Cancel.
    pub fn confirm(
        title: &str,
        lines: Vec<String>,
        buttons: &[&'static str],
        focus: usize,
    ) -> Self {
        let mut buttons = buttons.to_vec();
        buttons.push("Cancel");
        Self {
            title: title.to_owned(),
            lines,
            input: None,
            secret: false,
            choices: Vec::new(),
            picked: None,
            focus: focus.min(buttons.len() - 1),
            buttons,
            shortcut: None,
        }
    }

    pub fn input(title: &str, line: &str, value: String, button: &'static str) -> Self {
        Self {
            title: title.to_owned(),
            lines: vec![line.to_owned()],
            input: Some(value),
            secret: false,
            choices: Vec::new(),
            picked: None,
            buttons: vec![button, "Cancel"],
            focus: 0,
            shortcut: None,
        }
    }

    /// A field for a password.
    pub fn secret(title: &str, line: &str, button: &'static str) -> Self {
        Self {
            secret: true,
            ..Self::input(title, line, String::new(), button)
        }
    }

    /// The key presses that button, whichever one Enter is on. The button's label
    /// is where the user learns of the key.
    pub fn with_shortcut(mut self, key: Named, button: usize) -> Self {
        self.shortcut = Some((key, button));
        self
    }

    pub fn with_choices(mut self, choices: Vec<Choice>) -> Self {
        self.choices = choices;
        self
    }

    /// The choices that hold what is typed, whatever its case.
    fn listed(&self) -> Vec<&Choice> {
        let typed = self.input.as_deref().unwrap_or_default().to_lowercase();
        let holds = |text: &str| text.to_lowercase().contains(typed.trim());
        self.choices
            .iter()
            .filter(|choice| holds(&choice.name) || holds(&choice.detail))
            .take(CHOICES)
            .collect()
    }

    /// What to run when the dialog comes up: the field, if there is one, takes the keys
    /// with its text selected, so that typing replaces it.
    pub fn opened<T: Send + 'static>(&self) -> Task<T> {
        if self.input.is_some() {
            Task::batch([
                iced::widget::operation::focus(INPUT),
                iced::widget::operation::select_all(INPUT),
            ])
        } else {
            Task::none()
        }
    }

    pub fn update(&mut self, message: Message) -> Outcome {
        match message {
            Message::Typed(value) => {
                self.input = Some(value);
                self.picked = None;
                Outcome::Open
            }
            Message::Pressed(button) => self.choose(button),
            Message::Submitted => self.choose(0),
            Message::Picked(choice) => {
                self.picked = Some(choice);
                self.choose(0)
            }
        }
    }

    pub fn key(&mut self, key: &Key) -> Outcome {
        let last = self.buttons.len() - 1;
        if let (Key::Named(named), Some((shortcut, button))) = (key, self.shortcut)
            && *named == shortcut
        {
            return self.choose(button);
        }
        match key.as_ref() {
            Key::Named(Named::Escape) => return Outcome::Cancelled,
            Key::Named(Named::Enter) => return self.choose(self.focus),
            Key::Named(Named::ArrowLeft) => self.focus = self.focus.saturating_sub(1),
            Key::Named(Named::ArrowRight) => self.focus = (self.focus + 1).min(last),
            Key::Named(Named::Tab) => self.focus = (self.focus + 1) % self.buttons.len(),
            Key::Named(Named::ArrowDown) => {
                let next = self.picked.map_or(0, |picked| picked + 1);
                if next < self.listed().len() {
                    self.picked = Some(next);
                }
            }
            // Up from the first choice is back to what is typed.
            Key::Named(Named::ArrowUp) => {
                self.picked = self.picked.and_then(|at| at.checked_sub(1))
            }
            _ => {}
        }
        Outcome::Open
    }

    fn choose(&self, button: usize) -> Outcome {
        if button + 1 >= self.buttons.len() {
            Outcome::Cancelled
        } else {
            let picked = self.picked.and_then(|at| self.listed().get(at).copied());
            Outcome::Chosen {
                button,
                input: picked
                    .map(|choice| choice.input.clone())
                    .or_else(|| self.input.clone()),
            }
        }
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Dialog {
    pub fn view(&self) -> Element<'_, Message> {
        let mut body = column![text(self.title.as_str()).size(18)].spacing(12);
        for line in &self.lines {
            body = body.push(here(text(line.as_str())));
        }
        if let Some(value) = &self.input {
            body = body.push(here(
                text_input("", value)
                    .id(INPUT)
                    .secure(self.secret)
                    .padding(8)
                    .style(theme::field)
                    .on_input(Message::Typed)
                    .on_submit(Message::Submitted),
            ));
        }
        let listed = self.listed();
        if !listed.is_empty() {
            let choices = listed.into_iter().enumerate().map(|(index, choice)| {
                let picked = self.picked == Some(index);
                let name = container(plain(choice.name.as_str()))
                    .width(Length::Fill)
                    .clip(true);
                let detail = plain(choice.detail.as_str())
                    .size(12)
                    .style(|theme: &Theme| text::Style {
                        color: Some(theme::muted(theme)),
                    });
                here(
                    button(row![name, detail].spacing(12).align_y(Vertical::Center))
                        .width(Length::Fill)
                        .padding([5.0, 10.0])
                        .style(move |theme, status| theme::choice(theme, status, picked))
                        .on_press(Message::Picked(index)),
                )
            });
            body = body.push(column(choices).spacing(4));
        }
        let buttons = row(self.buttons.iter().enumerate().map(|(index, label)| {
            here(
                button(text(*label))
                    .padding([7.0, 14.0])
                    .style(theme::picked_button(index == self.focus))
                    .on_press(Message::Pressed(index)),
            )
        }))
        .spacing(8)
        .wrap();
        card(column![body, buttons].spacing(20).into())
    }
}

/// The box of a dialog, for whatever the app shows over the window.
pub fn card<'a, Message: 'a>(content: Element<'a, Message>) -> Element<'a, Message> {
    container(content)
        .width(Length::Fixed(WIDTH))
        .padding(24)
        .style(theme::card)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(dialog: &mut Dialog, named: Named) -> Outcome {
        dialog.key(&Key::Named(named))
    }

    #[test]
    fn enter_presses_the_focused_button() {
        let mut dialog = Dialog::confirm("Copy", vec![], &["Overwrite", "Skip existing"], 1);
        let Outcome::Chosen { button, input } = key(&mut dialog, Named::Enter) else {
            panic!("Enter chooses");
        };
        assert_eq!((button, input), (1, None));

        key(&mut dialog, Named::ArrowLeft);
        key(&mut dialog, Named::ArrowLeft);
        assert!(matches!(
            key(&mut dialog, Named::Enter),
            Outcome::Chosen { button: 0, .. }
        ));
    }

    #[test]
    fn a_shortcut_presses_its_button_wherever_the_focus_is() {
        let buttons = ["Copy", "Copy in the background (F2)"];
        let mut dialog = Dialog::confirm("Copy", vec![], &buttons, 0).with_shortcut(Named::F2, 1);
        assert!(matches!(
            key(&mut dialog, Named::F2),
            Outcome::Chosen { button: 1, .. }
        ));
        assert!(matches!(key(&mut dialog, Named::F3), Outcome::Open));
        assert!(matches!(
            key(&mut dialog, Named::Enter),
            Outcome::Chosen { button: 0, .. }
        ));
    }

    #[test]
    fn the_last_button_and_escape_cancel() {
        let mut dialog = Dialog::confirm("Delete", vec![], &["Delete"], 5);
        assert!(matches!(key(&mut dialog, Named::Enter), Outcome::Cancelled));
        assert!(matches!(
            key(&mut dialog, Named::Escape),
            Outcome::Cancelled
        ));
        assert!(matches!(
            dialog.update(Message::Pressed(1)),
            Outcome::Cancelled
        ));
        key(&mut dialog, Named::Tab);
        assert!(matches!(
            key(&mut dialog, Named::Enter),
            Outcome::Chosen { button: 0, .. }
        ));
    }

    #[test]
    fn a_choice_is_picked_with_the_arrows_and_typing_narrows_the_list() {
        let choice = |name: &str, user: &str| Choice {
            input: format!("{user}@{name}"),
            name: name.to_owned(),
            detail: user.to_owned(),
        };
        let choices = vec![
            choice("ftp.example.org", "alice"),
            choice("files.example.org", "bob"),
        ];
        let mut dialog =
            Dialog::input("Connect", "Server", String::new(), "Connect").with_choices(choices);
        key(&mut dialog, Named::ArrowDown);
        key(&mut dialog, Named::ArrowDown);
        key(&mut dialog, Named::ArrowDown);
        let Outcome::Chosen { input, .. } = dialog.update(Message::Submitted) else {
            panic!("Enter chooses");
        };
        assert_eq!(input.as_deref(), Some("bob@files.example.org"));

        let names = |dialog: &Dialog| -> Vec<String> {
            let listed = dialog.listed();
            listed.iter().map(|choice| choice.name.clone()).collect()
        };
        dialog.update(Message::Typed("BOB".into()));
        assert_eq!(names(&dialog), ["files.example.org"], "by its user");
        dialog.update(Message::Typed("FTP".into()));
        assert_eq!(names(&dialog), ["ftp.example.org"]);
        let Outcome::Chosen { input, .. } = dialog.update(Message::Submitted) else {
            panic!("Enter chooses");
        };
        assert_eq!(
            input.as_deref(),
            Some("FTP"),
            "nothing is picked after typing"
        );

        key(&mut dialog, Named::ArrowDown);
        key(&mut dialog, Named::ArrowUp);
        assert!(dialog.picked.is_none());
        let Outcome::Chosen { input, .. } = dialog.update(Message::Picked(0)) else {
            panic!("a click chooses");
        };
        assert_eq!(input.as_deref(), Some("alice@ftp.example.org"));
    }

    #[test]
    fn a_field_gives_what_was_typed() {
        let mut dialog = Dialog::input("New folder", "Name", String::new(), "Create");
        dialog.update(Message::Typed("photos".into()));
        let Outcome::Chosen { button, input } = dialog.update(Message::Submitted) else {
            panic!("Enter in the field chooses");
        };
        assert_eq!((button, input.as_deref()), (0, Some("photos")));
    }
}
