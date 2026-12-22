//! The look of the app: one small set of colours, light and dark, and what each part
//! of the window makes of them.
//!
//! The views name parts (`side`, `row`, `keycap`), never colours, so that the look can
//! change here alone.

use std::sync::LazyLock;

use iced::theme::Palette;
use iced::widget::{button, container, progress_bar, text, text_input, toggler};
use iced::{Border, Color, Theme, border, color};

const SIDE_RADIUS: f32 = 10.0;
/// How far the band of a side's header goes from the side's colour towards the text's.
const HEADER_SHADE: f32 = 0.045;

struct Colors {
    /// What the sides, the tabs and the bar lie on.
    window: Color,
    /// The side the keys go to, a dialog.
    surface: Color,
    /// The side the keys do not go to: a step towards the window.
    resting: Color,
    line: Color,
    /// The frame of the side the keys go to: a line that stands out more.
    edge: Color,
    text: Color,
    muted: Color,
    accent: Color,
    on_accent: Color,
    /// The cursor's row on the side the keys go to.
    tint: Color,
    /// The cursor's row on the other side, and what the pointer is over.
    idle: Color,
    /// The names of files that can be run, and of what the user may not change.
    executable: Color,
    protected: Color,
    /// The names that are selected.
    marked: Color,
    danger: Color,
}

const LIGHT: Colors = Colors {
    window: color!(0xF1F2F5),
    surface: color!(0xFFFFFF),
    resting: color!(0xF7F8FA),
    line: color!(0xE2E4E9),
    edge: color!(0xBFC5CF),
    text: color!(0x1F2328),
    muted: color!(0x6B7280),
    accent: color!(0x3D6DE0),
    on_accent: color!(0xFFFFFF),
    tint: color!(0xDDE7FC),
    idle: color!(0xEBEDF1),
    executable: color!(0x15803D),
    protected: color!(0x7C3AED),
    marked: color!(0xC2410C),
    danger: color!(0xC62828),
};

const DARK: Colors = Colors {
    window: color!(0x15171C),
    surface: color!(0x252933),
    resting: color!(0x1B1E24),
    line: color!(0x30343E),
    edge: color!(0x535A6B),
    text: color!(0xE4E6EB),
    muted: color!(0x949BA7),
    accent: color!(0x78A0FF),
    on_accent: color!(0x10131A),
    tint: color!(0x2B3B68),
    idle: color!(0x2A2E38),
    executable: color!(0x6FD08C),
    protected: color!(0xC4A7FF),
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

/// A side of the window. The one the keys go to is white with a frame that shows; the
/// other steps back, greyer and with a fainter frame. Not a frame in the accent, which
/// reads as a field being typed into, and not a shadow, which Iced's software renderer
/// paints outside the bounds it redraws, darker with every redraw.
pub fn side(theme: &Theme, active: bool) -> container::Style {
    let colors = colors(theme);
    let (background, frame) = if active {
        (colors.surface, colors.edge)
    } else {
        (colors.resting, colors.line)
    };
    container::Style {
        border: Border {
            color: frame,
            width: 1.0,
            radius: SIDE_RADIUS.into(),
        },
        ..filled(background, colors.text)
    }
}

/// The band at the top of a side, with the path: a shade off the list under it, so that
/// the two read as apart. Its upper corners follow the side's frame from the inside.
pub fn header(theme: &Theme, active: bool) -> container::Style {
    let colors = colors(theme);
    let side = if active {
        colors.surface
    } else {
        colors.resting
    };
    container::Style {
        background: Some(mix(side, colors.text, HEADER_SHADE).into()),
        border: Border {
            radius: border::Radius::default().top(SIDE_RADIUS - 1.0),
            ..Border::default()
        },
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

/// The thumb of a list's scrollbar, stronger under the pointer and while dragged.
pub fn scrollbar(theme: &Theme, lit: bool) -> Color {
    Color {
        a: if lit { 0.6 } else { 0.35 },
        ..colors(theme).muted
    }
}

/// A tab. The one shown is a piece of the side under it.
pub fn tab(theme: &Theme, status: button::Status, shown: bool, active: bool) -> button::Style {
    let colors = colors(theme);
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let (background, text, line) = match (shown, hovered) {
        (true, _) if active => (Some(colors.surface), colors.text, colors.edge),
        (true, _) => (Some(colors.resting), colors.text, colors.line),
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

/// A line of a menu: plain, and lit under the pointer or where the keys are.
pub fn menu_item(picked: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let colors = colors(theme);
        let lit = picked || matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: lit.then(|| colors.tint.into()),
            text_color: colors.text,
            border: rounded(6.0),
            ..button::Style::default()
        }
    }
}

/// A button that is not to be seen, and keeps the room of one that is.
pub fn unseen_button(_: &Theme, _: button::Status) -> button::Style {
    button::Style {
        text_color: Color::TRANSPARENT,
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
        border: Border {
            color: if picked { colors.edge } else { colors.line },
            width: 1.0,
            radius: 8.0.into(),
        },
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
/// A line under the one that matters; in the colour of a failure when it tells of one.
pub fn detail(theme: &Theme, failed: bool) -> text::Style {
    let colors = colors(theme);
    text::Style {
        color: Some(if failed { colors.danger } else { colors.muted }),
    }
}

/// A switch: in the accent while it is on.
pub fn switch(theme: &Theme, status: toggler::Status) -> toggler::Style {
    let colors = colors(theme);
    let (toggler::Status::Active { is_toggled }
    | toggler::Status::Hovered { is_toggled }
    | toggler::Status::Disabled { is_toggled }) = status;
    toggler::Style {
        background: if is_toggled {
            colors.accent
        } else {
            colors.edge
        }
        .into(),
        background_border_width: 0.0,
        background_border_color: Color::TRANSPARENT,
        foreground: colors.surface.into(),
        foreground_border_width: 0.0,
        foreground_border_color: Color::TRANSPARENT,
        text_color: Some(colors.muted),
        border_radius: None,
        padding_ratio: 0.15,
    }
}

pub fn progress(theme: &Theme) -> progress_bar::Style {
    let colors = colors(theme);
    progress_bar::Style {
        background: colors.line.into(),
        bar: colors.accent.into(),
        border: rounded(3.0),
    }
}

pub fn muted(theme: &Theme) -> Color {
    colors(theme).muted
}

pub fn executable(theme: &Theme) -> Color {
    colors(theme).executable
}

pub fn protected(theme: &Theme) -> Color {
    colors(theme).protected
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
