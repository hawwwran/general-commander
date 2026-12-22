//! The scrollbar of a pane's list. The list is not a scrollable (see `pane`), so its
//! bar is drawn and dragged here: a thumb over the right edge of the list, there only
//! when the list has more rows than fit.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell};
use iced::{Element, Event, Length, Point, Rectangle, Size, Theme, mouse, window};

use crate::theme;

const THUMB_WIDTH: f32 = 6.0;
const THUMB_LEAST: f32 = 24.0;
/// Between the thumb and the edges of the list.
const INSET: f32 = 2.0;
/// How wide the strip is that takes a press, the thumb in its middle.
const GRIP_WIDTH: f32 = THUMB_WIDTH + 2.0 * INSET;

/// Laid over the list, as large as it: `top` is the first of the `visible` rows in view
/// out of `total`, and `on_scroll` is told the row to have at the top.
pub fn scrollbar<'a, Message: 'a, Renderer>(
    top: usize,
    visible: usize,
    total: usize,
    on_scroll: impl Fn(usize) -> Message + 'a,
) -> Element<'a, Message, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer + 'a,
{
    Element::new(Scrollbar {
        top,
        hidden: total.saturating_sub(visible),
        total,
        on_scroll: Box::new(on_scroll),
    })
}

struct Scrollbar<'a, Message> {
    top: usize,
    /// The rows out of view: how far the list can be scrolled.
    hidden: usize,
    total: usize,
    on_scroll: Box<dyn Fn(usize) -> Message + 'a>,
}

#[derive(Default)]
struct State {
    /// While the thumb is dragged: how far under its top it was taken.
    grab: Option<f32>,
    /// As it was drawn last: lit up under the pointer or not.
    drawn_lit: bool,
}

impl<Message> Scrollbar<'_, Message> {
    /// Where the thumb may be, and how high it is.
    fn track(&self, bounds: Rectangle) -> Option<(Rectangle, f32)> {
        if self.hidden == 0 {
            return None;
        }
        let track = Rectangle {
            x: bounds.x + bounds.width - INSET - THUMB_WIDTH,
            y: bounds.y + INSET,
            width: THUMB_WIDTH,
            height: bounds.height - 2.0 * INSET,
        };
        let share = (self.total - self.hidden) as f32 / self.total as f32;
        let thumb = (track.height * share).max(THUMB_LEAST);
        (thumb < track.height).then_some((track, thumb))
    }

    fn thumb(&self, bounds: Rectangle) -> Option<Rectangle> {
        let (track, height) = self.track(bounds)?;
        let scrolled = self.top.min(self.hidden) as f32 / self.hidden as f32;
        Some(Rectangle {
            y: track.y + (track.height - height) * scrolled,
            height,
            ..track
        })
    }

    /// The row at the top when the thumb's top is at `y`.
    fn top_at(&self, bounds: Rectangle, y: f32) -> Option<usize> {
        let (track, height) = self.track(bounds)?;
        let scrolled = ((y - track.y) / (track.height - height)).clamp(0.0, 1.0);
        Some((scrolled * self.hidden as f32).round() as usize)
    }

    fn grip(&self, bounds: Rectangle) -> Option<Rectangle> {
        let (track, _) = self.track(bounds)?;
        Some(Rectangle {
            x: bounds.x + bounds.width - GRIP_WIDTH,
            width: GRIP_WIDTH,
            ..track
        })
    }

    fn is_lit(&self, state: &State, bounds: Rectangle, cursor: mouse::Cursor) -> bool {
        state.grab.is_some() || self.grip(bounds).is_some_and(|grip| cursor.is_over(grip))
    }
}

impl<Message, Renderer> Widget<Message, Theme, Renderer> for Scrollbar<'_, Message>
where
    Renderer: iced::advanced::Renderer,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let bounds = layout.bounds();
        let drag_to = |state: &State, at: Point, shell: &mut Shell<'_, Message>| {
            let Some(grab) = state.grab else { return };
            if let Some(top) = self.top_at(bounds, at.y - grab)
                && top != self.top
            {
                shell.publish((self.on_scroll)(top));
            }
        };
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let pressed = self
                    .grip(bounds)
                    .and_then(|grip| cursor.position_over(grip));
                if let (Some(at), Some(thumb)) = (pressed, self.thumb(bounds)) {
                    // A press beside the thumb brings its middle there.
                    state.grab = Some(if thumb.contains(at) {
                        at.y - thumb.y
                    } else {
                        thumb.height / 2.0
                    });
                    drag_to(state, at, shell);
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) if state.grab.is_some() => {
                drag_to(state, *position, shell);
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                state.grab = None;
            }
            _ => {}
        }
        let lit = self.is_lit(state, bounds, cursor);
        if let Event::Window(window::Event::RedrawRequested(_)) = event {
            state.drawn_lit = lit;
        } else if state.drawn_lit != lit {
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<State>();
        if self.is_lit(state, layout.bounds(), cursor) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
    ) {
        let Some(thumb) = self.thumb(layout.bounds()) else {
            return;
        };
        let state = tree.state.downcast_ref::<State>();
        let lit = self.is_lit(state, layout.bounds(), cursor);
        renderer.fill_quad(
            Quad {
                bounds: thumb,
                border: iced::border::rounded(THUMB_WIDTH / 2.0),
                ..Quad::default()
            },
            theme::scrollbar(theme, lit),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: Rectangle = Rectangle {
        x: 0.0,
        y: 100.0,
        width: 300.0,
        height: 204.0,
    };

    fn bar(top: usize, visible: usize, total: usize) -> Scrollbar<'static, usize> {
        Scrollbar {
            top,
            hidden: total.saturating_sub(visible),
            total,
            on_scroll: Box::new(|top| top),
        }
    }

    #[test]
    fn a_list_that_fits_has_no_thumb() {
        assert!(bar(0, 10, 10).thumb(LIST).is_none());
        assert!(bar(0, 10, 3).thumb(LIST).is_none());
        assert!(bar(0, 10, 0).thumb(LIST).is_none());
    }

    #[test]
    fn the_thumb_is_the_share_in_view_and_goes_from_end_to_end() {
        let at_top = bar(0, 10, 40).thumb(LIST).unwrap();
        assert_eq!((at_top.y, at_top.height), (102.0, 50.0));
        let at_end = bar(30, 10, 40).thumb(LIST).unwrap();
        assert_eq!(at_end.y + at_end.height, 302.0);
        let long_list = bar(0, 10, 10_000).thumb(LIST).unwrap();
        assert_eq!(long_list.height, THUMB_LEAST);
    }

    #[test]
    fn where_the_thumb_is_dragged_to_gives_the_row_at_the_top() {
        let bar = bar(0, 10, 40);
        assert_eq!(bar.top_at(LIST, 0.0), Some(0));
        assert_eq!(bar.top_at(LIST, 102.0 + 75.0), Some(15));
        assert_eq!(bar.top_at(LIST, 9_000.0), Some(30));
    }
}
