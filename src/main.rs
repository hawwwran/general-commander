//! `general-commander`: a two-pane file manager with FTP.

mod app;
mod clipboard;
mod config;
mod connect;
mod dialog;
mod editor;
mod edits;
mod filetype;
mod find;
mod fs;
mod host;
mod icon;
mod icontheme;
mod launcher;
mod menu;
mod mime;
mod netrc;
mod ops;
mod pane;
mod queue;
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
    // A daemon, as Iced calls an app of more than one window: the copies in the
    // background have a window of their own. The app opens its windows itself, and
    // ends itself when the last one is closed.
    iced::daemon(App::boot, App::update, App::view_of)
        .title(App::title)
        .settings(settings())
        .theme(App::theme_of)
        .subscription(App::subscription)
        .run()
}
