//! A question over the window: some lines, perhaps a field to type in, and buttons. The
//! last button always cancels. What an answer means is the app's to know; the dialog only
//! tells which button was chosen.
//!
//! A field can come with choices: the ones that hold what is typed are listed under it,
//! and Up and Down pick one in place of the typed text.

use iced::keyboard::{Key, key::Named};
use iced::widget::{button, column, container, row, text, text_input};
use iced::{Element, Length, Task};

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
    choices: Vec<String>,
    /// The listed choice that Up and Down are on.
    picked: Option<usize>,
    buttons: Vec<&'static str>,
    focus: usize,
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
        }
    }

    /// A field for a password.
    pub fn secret(title: &str, line: &str, button: &'static str) -> Self {
        Self {
            secret: true,
            ..Self::input(title, line, String::new(), button)
        }
    }

    pub fn with_choices(mut self, choices: Vec<String>) -> Self {
        self.choices = choices;
        self
    }

    /// The choices that hold what is typed, whatever its case.
    fn listed(&self) -> Vec<&str> {
        let typed = self.input.as_deref().unwrap_or_default().to_lowercase();
        self.choices
            .iter()
            .filter(|choice| choice.to_lowercase().contains(typed.trim()))
            .take(CHOICES)
            .map(String::as_str)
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
                input: picked.map(str::to_owned).or_else(|| self.input.clone()),
            }
        }
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Dialog {
    pub fn view(&self) -> Element<'_, Message> {
        let mut body = column![text(self.title.as_str()).size(18)].spacing(10);
        for line in &self.lines {
            body = body.push(here(text(line.as_str())));
        }
        if let Some(value) = &self.input {
            body = body.push(here(
                text_input("", value)
                    .id(INPUT)
                    .secure(self.secret)
                    .on_input(Message::Typed)
                    .on_submit(Message::Submitted),
            ));
        }
        let listed = self.listed();
        if !listed.is_empty() {
            let choices = listed.into_iter().enumerate().map(|(index, choice)| {
                let style = if self.picked == Some(index) {
                    button::primary
                } else {
                    button::text
                };
                here(
                    button(plain(choice))
                        .width(Length::Fill)
                        .padding([3.0, 8.0])
                        .style(style)
                        .on_press(Message::Picked(index)),
                )
            });
            body = body.push(column(choices));
        }
        let buttons = row(self.buttons.iter().enumerate().map(|(index, label)| {
            let style = if index == self.focus {
                button::primary
            } else {
                button::secondary
            };
            here(
                button(text(*label))
                    .style(style)
                    .on_press(Message::Pressed(index)),
            )
        }))
        .spacing(8);
        card(column![body, buttons].spacing(18).into())
    }
}

/// The box of a dialog, for whatever the app shows over the window.
pub fn card<'a, Message: 'a>(content: Element<'a, Message>) -> Element<'a, Message> {
    container(content)
        .width(Length::Fixed(WIDTH))
        .padding(20)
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
        let choices = vec!["ftp.example.org".to_owned(), "files.example.org".to_owned()];
        let mut dialog =
            Dialog::input("Connect", "Server", String::new(), "Connect").with_choices(choices);
        key(&mut dialog, Named::ArrowDown);
        key(&mut dialog, Named::ArrowDown);
        key(&mut dialog, Named::ArrowDown);
        let Outcome::Chosen { input, .. } = dialog.update(Message::Submitted) else {
            panic!("Enter chooses");
        };
        assert_eq!(input.as_deref(), Some("files.example.org"));

        dialog.update(Message::Typed("FTP".into()));
        assert_eq!(dialog.listed(), ["ftp.example.org"]);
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
        assert_eq!(input.as_deref(), Some("ftp.example.org"));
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
