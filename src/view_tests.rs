//! The window, drawn headless with Iced's simulator.
//!
//! `GENERAL_COMMANDER_SNAPSHOTS=<dir>` also writes each screen as a PNG there, to look at.

use std::fs;

use iced::keyboard::{Key, Modifiers, key::Named};
use iced::{Size, Theme};
use iced_test::Simulator;

use crate::app::{App, Message, Side};
use crate::fs::{Backend, Location, local::Local};
use crate::pane;
use crate::testdir::TestDir;

const WINDOW: Size = Size::new(900.0, 400.0);

/// An app whose panes have read `left` and `right`, as they have once the window is up.
fn app(left: &TestDir, right: &TestDir) -> App {
    let mut app = App::showing(
        Location::local(left.path().to_owned()),
        Location::local(right.path().to_owned()),
    );
    for (side, dir) in [(Side::Left, left), (Side::Right, right)] {
        let listed = pane::Message::Listed {
            generation: 1,
            listing: Local.list(dir.path()).map_err(|err| err.to_string()),
        };
        let _ = app.update(Message::Pane(side, listed));
    }
    let _ = app.update(Message::Resized(WINDOW));
    app
}

fn key(app: &mut App, named: Named) {
    let _ = app.update(Message::Key(Key::Named(named), Modifiers::empty()));
}

fn screen(app: &App) -> Simulator<'_, Message> {
    Simulator::with_size(iced::Settings::default(), WINDOW, app.view())
}

/// Writes the screen as `<name>.png` into `$GENERAL_COMMANDER_SNAPSHOTS`, when that is set.
fn keep(app: &App, name: &str) {
    if let Some(dir) = std::env::var_os("GENERAL_COMMANDER_SNAPSHOTS") {
        let path = std::path::Path::new(&dir).join(name);
        let _ = fs::remove_file(path.with_extension("png"));
        screen(app)
            .snapshot(&Theme::Light)
            .unwrap()
            .matches_image(path)
            .unwrap();
    }
}

#[test]
fn both_panes_list_their_directories() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::create_dir(left.path().join("projects")).unwrap();
    fs::write(left.path().join("notes.txt"), vec![b'x'; 1234]).unwrap();
    fs::write(right.path().join("report.pdf"), b"pdf").unwrap();

    let app = app(&left, &right);
    keep(&app, "two-panes");
    let mut ui = screen(&app);
    for text in ["projects", "notes.txt", "1 234", "report.pdf", "<DIR>"] {
        assert!(ui.find(text).is_ok(), "{text} is not on the window");
    }
    assert!(ui.find("Files: 1, folders: 1").is_ok());
    assert!(ui.find("Files: 1, folders: 0").is_ok());
}

#[test]
fn keys_go_to_the_active_pane() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("left.txt"), b"12345").unwrap();
    fs::write(right.path().join("right.txt"), b"123").unwrap();

    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::Space);
    assert!(screen(&app).find("Selected: 1, 5 bytes").is_ok());

    key(&mut app, Named::Tab);
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::Insert);
    keep(&app, "selection");
    let mut ui = screen(&app);
    assert!(ui.find("Selected: 1, 5 bytes").is_ok());
    assert!(ui.find("Selected: 1, 3 bytes").is_ok());
}
