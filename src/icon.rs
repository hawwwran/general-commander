//! The app's small pictures, drawn from rectangles: it has no icon font, and a few
//! pictures do not earn an SVG renderer. Each is in the colour of the text around it.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::{Tree, Widget};
use iced::border::Radius;
use iced::{Border, Color, Element, Length, Point, Rectangle, Size, Theme, mouse};

/// Two sheets, one behind the other: copy.
pub fn copy<'a, Message: 'a, Renderer>() -> Element<'a, Message, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer + 'a,
{
    Element::new(Icon::Copy)
}

/// For a row of a folder.
pub fn folder<'a, Message: 'a, Renderer>() -> Element<'a, Message, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer + 'a,
{
    Element::new(Icon::Folder)
}

/// For a row of a file: a sheet with lines of writing.
pub fn file<'a, Message: 'a, Renderer>() -> Element<'a, Message, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer + 'a,
{
    Element::new(Icon::File)
}

/// The side of the picture in a row of the list.
pub const ROW_SIDE: f32 = 16.0;

#[derive(Clone, Copy)]
enum Icon {
    Copy,
    Folder,
    File,
}

/// The sheets of the copy picture.
const SHEET: Size = Size::new(9.0, 11.0);
/// How far the sheet behind stands up and to the right of the one in front.
const SHIFT: f32 = 3.0;
/// A folder is a filled shape and would outweigh the name beside it at full strength.
const FOLDER_STRENGTH: f32 = 0.6;
const OUTLINE_STRENGTH: f32 = 0.75;

impl Icon {
    fn side(self) -> f32 {
        match self {
            Self::Copy => 14.0,
            Self::Folder | Self::File => ROW_SIDE,
        }
    }

    fn draw<Renderer: iced::advanced::Renderer>(
        self,
        renderer: &mut Renderer,
        bounds: Rectangle,
        color: Color,
    ) {
        let at = |x: f32, y: f32, width: f32, height: f32| {
            Rectangle::new(
                Point::new(bounds.x + x, bounds.y + y),
                Size::new(width, height),
            )
        };
        let outline = |bounds: Rectangle, color: Color| Quad {
            bounds,
            border: Border {
                color,
                width: 1.0,
                radius: 2.0.into(),
            },
            ..Quad::default()
        };
        match self {
            Self::Copy => {
                let front = outline(at(1.0, SHIFT, SHEET.width, SHEET.height), color);
                let behind = outline(at(1.0 + SHIFT, 0.0, SHEET.width, SHEET.height), color);
                // Of the sheet behind, only what the one in front does not cover: the
                // strip above it and the strip to its right.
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
            Self::Folder => {
                let color = color.scale_alpha(FOLDER_STRENGTH);
                let shape = |bounds: Rectangle, radius: Radius| Quad {
                    bounds,
                    border: Border {
                        radius,
                        ..Border::default()
                    },
                    ..Quad::default()
                };
                // The tab ends where the body begins: drawn over each other, the two
                // would show darker where they meet.
                let tab = shape(at(1.0, 2.0, 6.0, 3.0), Radius::default().top(1.5));
                let body = shape(at(1.0, 5.0, 14.0, 9.0), Radius::new(2.0).top_left(0.0));
                renderer.fill_quad(tab, color);
                renderer.fill_quad(body, color);
            }
            Self::File => {
                let color = color.scale_alpha(OUTLINE_STRENGTH);
                renderer.fill_quad(outline(at(3.0, 1.0, 10.0, 14.0), color), Color::TRANSPARENT);
                for (y, width) in [(5.0, 5.0), (7.5, 5.0), (10.0, 3.0)] {
                    renderer.fill_quad(
                        Quad {
                            bounds: at(5.5, y, width, 1.0),
                            ..Quad::default()
                        },
                        color,
                    );
                }
            }
        }
    }
}

impl<Message, Renderer> Widget<Message, Theme, Renderer> for Icon
where
    Renderer: iced::advanced::Renderer,
{
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.side()), Length::Fixed(self.side()))
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, _: &layout::Limits) -> layout::Node {
        layout::Node::new(Size::new(self.side(), self.side()))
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
        Icon::draw(*self, renderer, layout.bounds(), style.text_color);
    }
}
