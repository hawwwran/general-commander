//! `general-commander`: a two-pane file manager with FTP.

mod app;
mod config;
mod connect;
mod dialog;
mod editor;
mod edits;
mod fs;
mod icon;
mod launcher;
mod netrc;
mod ops;
mod pane;
mod scratch;
mod scrollbar;
mod session;
mod spawn;
mod tabs;
#[cfg(test)]
mod testdir;
mod theme;
mod trust;
mod ui;
#[cfg(test)]
mod view_tests;
mod viewer;

use iced::window;

use crate::app::App;

const APP_ID: &str = "com.hawwwran.generalcommander";

fn main() -> iced::Result {
    let run = run();
    scratch::clean();
    run
}

/// What the app asks of Iced, the same in the tests that draw it.
fn settings() -> iced::Settings {
    iced::Settings {
        default_text_size: 14.0.into(),
        ..iced::Settings::default()
    }
}

fn run() -> iced::Result {
    iced::application(App::boot, App::update, App::view)
        .title("General Commander")
        .settings(settings())
        .theme(App::theme)
        .subscription(App::subscription)
        .window(window::Settings {
            size: iced::Size::new(1100.0, 700.0),
            platform_specific: window::settings::PlatformSpecific {
                application_id: APP_ID.to_owned(),
                ..Default::default()
            },
            ..window::Settings::default()
        })
        .run()
}
