//! The look of the app: one small set of colours, light and dark, and what each part
//! of the window makes of them.
//!
//! The views name parts (`side`, `row`, `keycap`), never colours, so that the look can
//! change here alone.

use std::sync::LazyLock;

use iced::theme::Palette;
use iced::widget::{button, container, text_input};
use iced::{Border, Color, Theme, color};

struct Colors {
    /// What the sides, the tabs and the bar lie on.
    window: Color,
    /// A side, a dialog.
    surface: Color,
    /// The side the keys go to. In the dark a shadow hardly shows, and what is nearer
    /// is told by being lighter.
    lifted: Color,
    line: Color,
    text: Color,
    muted: Color,
    accent: Color,
    on_accent: Color,
    /// The cursor's row on the side the keys go to.
    tint: Color,
    /// The cursor's row on the other side, and what the pointer is over.
    idle: Color,
    folder: Color,
    /// The names that are selected.
    marked: Color,
    danger: Color,
}

const LIGHT: Colors = Colors {
    window: color!(0xF1F2F5),
    surface: color!(0xFFFFFF),
    lifted: color!(0xFFFFFF),
    line: color!(0xE2E4E9),
    text: color!(0x1F2328),
    muted: color!(0x6B7280),
    accent: color!(0x3D6DE0),
    on_accent: color!(0xFFFFFF),
    tint: color!(0xDDE7FC),
    idle: color!(0xEBEDF1),
    folder: color!(0x234FB8),
    marked: color!(0xC2410C),
    danger: color!(0xC62828),
};

const DARK: Colors = Colors {
    window: color!(0x15171C),
    surface: color!(0x1E2128),
    lifted: color!(0x272B36),
    line: color!(0x30343E),
    text: color!(0xE4E6EB),
    muted: color!(0x949BA7),
    accent: color!(0x78A0FF),
    on_accent: color!(0x10131A),
    tint: color!(0x2B3B68),
    idle: color!(0x2A2E38),
    folder: color!(0xA9C1FF),
    marked: color!(0xFF9466),
    danger: color!(0xFF6B6B),
};

static LIGHT_THEME: LazyLock<Theme> = LazyLock::new(|| theme("General Commander", &LIGHT));
static DARK_THEME: LazyLock<Theme> = LazyLock::new(|| theme("General Commander Dark", &DARK));

pub fn light() -> Theme {
    LIGHT_THEME.clone()
}

pub fn dark() -> Theme {
    DARK_THEME.clone()
}

/// For Iced's own widgets, which know nothing of the parts below.
fn theme(name: &'static str, colors: &Colors) -> Theme {
    Theme::custom(
        name,
        Palette {
            background: colors.surface,
            text: colors.text,
            primary: colors.accent,
            success: colors.accent,
            warning: colors.marked,
            danger: colors.danger,
        },
    )
}

fn colors(theme: &Theme) -> &'static Colors {
    if theme.extended_palette().is_dark {
        &DARK
    } else {
        &LIGHT
    }
}

fn filled(background: Color, text: Color) -> container::Style {
    container::Style {
        background: Some(background.into()),
        text_color: Some(text),
        ..container::Style::default()
    }
}

fn rounded(radius: f32) -> Border {
    Border {
        radius: radius.into(),
        ..Border::default()
    }
}

/// What everything lies on. The viewer's title and keys stand on it too.
pub fn window(theme: &Theme) -> container::Style {
    let colors = colors(theme);
    filled(colors.window, colors.text)
}

/// A side of the window, or the page of the viewer. The side the keys go to is raised
/// off the window (see [`halo`]); a frame in the accent would read as a field being
/// typed into.
pub fn side(theme: &Theme, active: bool) -> container::Style {
    let colors = colors(theme);
    container::Style {
        border: Border {
            color: colors.line,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..filled(
            if active {
                colors.lifted
            } else {
                colors.surface
            },
            colors.text,
        )
    }
}

/// One layer of the shadow around what is raised: a faint sheet, a little larger than
/// the one inside it, so that the layers add up towards the middle.
///
/// Not a `Shadow`: Iced's software renderer draws that outside the bounds it redraws,
/// where it is neither cleared nor clipped, and so it grows darker with every redraw.
pub fn halo(theme: &Theme, on: bool, radius: f32) -> container::Style {
    if !on {
        return container::Style::default();
    }
    // A dark window needs more of it to show.
    let alpha = if theme.extended_palette().is_dark {
        0.07
    } else {
        0.022
    };
    container::Style {
        background: Some(
            Color {
                a: alpha,
                ..Color::BLACK
            }
            .into(),
        ),
        border: rounded(radius),
        ..container::Style::default()
    }
}

/// A line between the parts of a side.
pub fn divider(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(colors(theme).line.into()),
        ..container::Style::default()
    }
}

/// A row of the list. The cursor is tinted on the side the keys go to and grey on the
/// other, so that it is clear which side that is.
pub fn row(theme: &Theme, cursor: bool, active: bool) -> container::Style {
    let colors = colors(theme);
    let background = match (cursor, active) {
        (false, _) => return container::Style::default(),
        (true, true) => colors.tint,
        (true, false) => colors.idle,
    };
    container::Style {
        background: Some(background.into()),
        border: rounded(6.0),
        ..container::Style::default()
    }
}

/// A tab. The one shown is a piece of the side under it.
pub fn tab(theme: &Theme, status: button::Status, shown: bool, active: bool) -> button::Style {
    let colors = colors(theme);
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let (background, text, line) = match (shown, hovered) {
        (true, _) if active => (Some(colors.lifted), colors.text, colors.line),
        (true, _) => (Some(colors.surface), colors.text, colors.line),
        (false, true) => (Some(colors.idle), colors.text, Color::TRANSPARENT),
        (false, false) => (None, colors.muted, Color::TRANSPARENT),
    };
    button::Style {
        background: background.map(Into::into),
        text_color: text,
        border: Border {
            color: line,
            width: 1.0,
            radius: 8.0.into(),
        },
        ..button::Style::default()
    }
}

/// A button that is only its label until the pointer is on it.
pub fn quiet_button(theme: &Theme, status: button::Status) -> button::Style {
    let colors = colors(theme);
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: hovered.then(|| colors.idle.into()),
        text_color: if hovered { colors.text } else { colors.muted },
        border: rounded(6.0),
        ..button::Style::default()
    }
}

/// The button Enter stands for.
pub fn main_button(theme: &Theme, status: button::Status) -> button::Style {
    let colors = colors(theme);
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let background = if hovered {
        mix(colors.accent, colors.text, 0.15)
    } else {
        colors.accent
    };
    button::Style {
        background: Some(background.into()),
        text_color: colors.on_accent,
        border: rounded(8.0),
        ..button::Style::default()
    }
}

pub fn other_button(theme: &Theme, status: button::Status) -> button::Style {
    let colors = colors(theme);
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(if hovered { colors.line } else { colors.idle }.into()),
        text_color: colors.text,
        border: rounded(8.0),
        ..button::Style::default()
    }
}

/// `main_button` for the one of a group that is picked, `other_button` for the rest.
pub fn picked_button(picked: bool) -> fn(&Theme, button::Status) -> button::Style {
    if picked { main_button } else { other_button }
}

/// A line of a list to pick from.
pub fn choice(theme: &Theme, status: button::Status, picked: bool) -> button::Style {
    let colors = colors(theme);
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let background = match (picked, hovered) {
        (true, _) => Some(colors.tint),
        (false, true) => Some(colors.idle),
        (false, false) => None,
    };
    button::Style {
        background: background.map(Into::into),
        text_color: colors.text,
        border: rounded(6.0),
        ..button::Style::default()
    }
}

/// The name of a key, next to what the key does.
pub fn keycap(theme: &Theme) -> container::Style {
    let colors = colors(theme);
    container::Style {
        border: Border {
            color: colors.line,
            width: 1.0,
            radius: 5.0.into(),
        },
        ..filled(colors.surface, colors.muted)
    }
}

pub fn field(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let mut style = text_input::default(theme, status);
    style.border.radius = 8.0.into();
    style
}

/// The box of a dialog.
pub fn card(theme: &Theme) -> container::Style {
    let colors = colors(theme);
    container::Style {
        border: Border {
            color: colors.line,
            width: 1.0,
            radius: 12.0.into(),
        },
        ..filled(colors.surface, colors.text)
    }
}

/// What lies over the window while a dialog is up.
pub fn dim(theme: &Theme) -> container::Style {
    let alpha = if theme.extended_palette().is_dark {
        0.5
    } else {
        0.3
    };
    container::Style {
        background: Some(
            Color {
                a: alpha,
                ..Color::BLACK
            }
            .into(),
        ),
        ..container::Style::default()
    }
}

/// Text that says less than what is next to it: sizes, dates, titles of columns.
pub fn muted(theme: &Theme) -> Color {
    colors(theme).muted
}

pub fn folder(theme: &Theme) -> Color {
    colors(theme).folder
}

/// The text of a selected row.
pub fn selected(theme: &Theme) -> Color {
    colors(theme).marked
}

/// The text of a notice that something failed, or that something is not as safe as
/// it could be.
pub fn failure(theme: &Theme) -> Color {
    colors(theme).danger
}

fn mix(from: Color, to: Color, share: f32) -> Color {
    let blend = |from: f32, to: f32| from + (to - from) * share;
    Color {
        r: blend(from.r, to.r),
        g: blend(from.g, to.g),
        b: blend(from.b, to.b),
        a: from.a,
    }
}
