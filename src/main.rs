//! `general-commander`: a two-pane file manager with FTP.

use iced::Element;
use iced::widget::text;

fn main() -> iced::Result {
    iced::application(App::default, App::update, App::view)
        .title("General Commander")
        .run()
}

#[derive(Default)]
struct App;

#[derive(Debug, Clone)]
enum Message {}

impl App {
    fn update(&mut self, message: Message) {
        match message {}
    }

    fn view(&self) -> Element<'_, Message> {
        text("General Commander").into()
    }
}
