//! The pictures on buttons, drawn from rectangles: the app has no icon font, and one
//! picture does not earn an SVG renderer.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::{Tree, Widget};
use iced::{Border, Color, Element, Length, Rectangle, Size, Theme, mouse};

const SIZE: f32 = 14.0;
const SHEET: Size = Size::new(9.0, 11.0);
/// How far the sheet behind stands up and to the right of the one in front.
const SHIFT: f32 = 3.0;

/// Two sheets, one behind the other: copy. In the colour of the text around it.
pub fn copy<'a, Message: 'a, Renderer>() -> Element<'a, Message, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer + 'a,
{
    Element::new(Copy)
}

struct Copy;

impl<Message, Renderer> Widget<Message, Theme, Renderer> for Copy
where
    Renderer: iced::advanced::Renderer,
{
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(SIZE), Length::Fixed(SIZE))
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, _: &layout::Limits) -> layout::Node {
        layout::Node::new(Size::new(SIZE, SIZE))
    }

    fn draw(
        &self,
        _: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let sheet = |x: f32, y: f32| Quad {
            bounds: Rectangle::new(iced::Point::new(bounds.x + x, bounds.y + y), SHEET),
            border: Border {
                color: style.text_color,
                width: 1.0,
                radius: 2.0.into(),
            },
            ..Quad::default()
        };
        let front = sheet(1.0, SHIFT);
        let behind = sheet(1.0 + SHIFT, 0.0);
        // Of the sheet behind, only what the one in front does not cover: the strip
        // above it and the strip to its right.
        let above = Rectangle {
            height: SHIFT,
            ..behind.bounds
        };
        let beside = Rectangle {
            x: front.bounds.x + SHEET.width,
            y: front.bounds.y,
            width: SHIFT,
            height: SHEET.height - SHIFT,
        };
        for strip in [above, beside] {
            renderer.with_layer(strip, |renderer| {
                renderer.fill_quad(behind, Color::TRANSPARENT);
            });
        }
        renderer.fill_quad(front, Color::TRANSPARENT);
    }
}
