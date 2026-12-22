//! The colours of the panes, taken from Iced's theme so that they follow the desktop's
//! light or dark setting.

use iced::widget::container;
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
