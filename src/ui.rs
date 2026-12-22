//! What the views share.

use iced::widget::text;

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
