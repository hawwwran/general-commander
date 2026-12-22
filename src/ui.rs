//! What the views share.

use iced::widget::{container, text};
use iced::{Element, Padding};

use crate::theme;

#[cfg(feature = "tasket")]
pub use tasket_probe::here;

/// Marks a widget with the place it is written at, for Tasket's picker; without the
/// feature it is the widget as it is. For widgets built outside `column!` and `row!`,
/// which `tasket_probe_macros::locate` marks by itself.
#[cfg(not(feature = "tasket"))]
pub fn here<'a, Message: 'a>(
    content: impl Into<iced::Element<'a, Message>>,
) -> iced::Element<'a, Message> {
    content.into()
}

/// One line of text that is cut where its cell ends.
pub fn plain<'a>(content: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(content).wrapping(text::Wrapping::None)
}

/// The room [`raised`] takes around what it raises: more under it than above, as the
/// light comes from the top.
pub const HALO: Padding = Padding {
    top: 3.0,
    right: 6.0,
    bottom: 8.0,
    left: 6.0,
};

/// What each layer of the shadow adds above and under the one inside it, from the
/// outermost in. Each adds 1 at the sides. Together they are [`HALO`].
const HALO_LAYERS: [(f32, f32); 6] = [
    (0.0, 2.0),
    (0.0, 2.0),
    (1.0, 1.0),
    (0.0, 1.0),
    (1.0, 1.0),
    (1.0, 1.0),
];

/// `content`, whose corners have `radius`, with a soft shadow around it when `on`, and
/// the same room left free when not, so that nothing moves when the shadow comes.
pub fn raised<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    radius: f32,
    on: bool,
) -> Element<'a, Message> {
    let mut raised = content.into();
    for (depth, (above, under)) in HALO_LAYERS.iter().rev().enumerate() {
        let radius = radius + 1.0 + depth as f32;
        let room = Padding {
            top: *above,
            right: 1.0,
            bottom: *under,
            left: 1.0,
        };
        raised = container(raised)
            .padding(room)
            .style(move |theme| theme::halo(theme, on, radius))
            .into();
    }
    raised
}
