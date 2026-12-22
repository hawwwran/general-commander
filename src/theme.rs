//! The colours of the panes, taken from Iced's theme so that they follow the desktop's
//! light or dark setting.

use iced::widget::{button, container};
use iced::{Border, Color, Theme};

/// The path above a pane; the active pane's stands out.
pub fn header(theme: &Theme, active: bool) -> container::Style {
    let palette = theme.extended_palette();
    let pair = if active {
        palette.primary.base
    } else {
        palette.background.strong
    };
    container::Style {
        background: Some(pair.color.into()),
        text_color: Some(pair.text),
        ..container::Style::default()
    }
}

/// The column titles and the line under the list.
pub fn strip(theme: &Theme) -> container::Style {
    let pair = theme.extended_palette().background.weak;
    container::Style {
        background: Some(pair.color.into()),
        text_color: Some(pair.text),
        ..container::Style::default()
    }
}

/// A row of the list. The cursor is filled in the active pane and only framed in the
/// other, so that it is clear which pane the keys go to.
pub fn row(theme: &Theme, cursor: bool, active: bool) -> container::Style {
    let palette = theme.extended_palette();
    match (cursor, active) {
        (false, _) => container::Style::default(),
        (true, true) => container::Style {
            background: Some(palette.primary.weak.color.into()),
            text_color: Some(palette.primary.weak.text),
            ..container::Style::default()
        },
        (true, false) => container::Style {
            border: Border {
                color: palette.background.strong.color,
                width: 1.0,
                ..Border::default()
            },
            ..container::Style::default()
        },
    }
}

/// The box of a dialog.
pub fn card(theme: &Theme) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        background: Some(palette.background.base.color.into()),
        text_color: Some(palette.background.base.text),
        border: Border {
            color: palette.background.strong.color,
            width: 1.0,
            radius: 8.0.into(),
        },
        ..container::Style::default()
    }
}

/// What lies over the window while a dialog is up.
pub fn dim(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(
            Color {
                a: 0.35,
                ..Color::BLACK
            }
            .into(),
        ),
        ..container::Style::default()
    }
}

/// The text of a selected row.
pub fn selected(theme: &Theme) -> Color {
    theme.extended_palette().danger.base.color
}

/// The text of a notice that something failed.
pub fn failure(theme: &Theme) -> Color {
    theme.extended_palette().danger.strong.color
}

/// The strip the tabs of a side stand on.
pub fn tab_bar(theme: &Theme) -> container::Style {
    let pair = theme.extended_palette().background.weak;
    container::Style {
        background: Some(pair.color.into()),
        text_color: Some(pair.text),
        ..container::Style::default()
    }
}

/// A tab. The one shown joins the pane under it, and is tinted on the side the keys
/// go to.
pub fn tab(theme: &Theme, status: button::Status, shown: bool, active: bool) -> button::Style {
    let palette = theme.extended_palette();
    let pair = match (shown, active, status) {
        (true, true, _) => palette.primary.base,
        (true, false, _) => palette.background.strong,
        (false, _, button::Status::Hovered | button::Status::Pressed) => palette.background.strong,
        (false, ..) => palette.background.weak,
    };
    button::Style {
        background: Some(pair.color.into()),
        text_color: pair.text,
        border: Border {
            radius: iced::border::top(6.0),
            ..Border::default()
        },
        ..button::Style::default()
    }
}

/// A button that is only its sign until the pointer is on it.
pub fn quiet_button(theme: &Theme, status: button::Status) -> button::Style {
    let palette = theme.extended_palette();
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: hovered.then(|| palette.background.strongest.color.into()),
        text_color: if hovered {
            palette.background.strongest.text
        } else {
            palette.background.weak.text
        },
        border: Border {
            radius: 4.0.into(),
            ..Border::default()
        },
        ..button::Style::default()
    }
}
