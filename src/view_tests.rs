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

#[test]
fn copy_asks_first_and_says_what_is_in_the_way() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("a.txt"), b"new").unwrap();
    fs::write(left.path().join("b.txt"), b"new").unwrap();
    fs::write(right.path().join("b.txt"), b"old").unwrap();

    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::F5);
    assert!(screen(&app).find("Copy \"a.txt\" to").is_ok());
    assert!(screen(&app).find("Skip existing").is_err());
    key(&mut app, Named::Escape);
    assert!(screen(&app).find("Copy \"a.txt\" to").is_err());

    key(&mut app, Named::Insert);
    key(&mut app, Named::Insert);
    key(&mut app, Named::F6);
    keep(&app, "move-with-clash");
    let mut ui = screen(&app);
    for text in [
        "Move 2 items to",
        "1 of them is there already.",
        "Overwrite",
        "Skip existing",
        "Cancel",
    ] {
        assert!(ui.find(text).is_ok(), "{text} is not in the dialog");
    }
}

#[test]
fn delete_names_the_trash_or_warns_that_it_is_for_good() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("a.txt"), b"content").unwrap();

    let mut app = app(&left, &right);
    key(&mut app, Named::F8);
    assert!(
        screen(&app).find("Move \"a.txt\" to the trash?").is_err(),
        "the cursor is on the parent row, which nothing acts on"
    );
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::F8);
    assert!(screen(&app).find("Move \"a.txt\" to the trash?").is_ok());
    key(&mut app, Named::Escape);

    let _ = app.update(Message::Key(Key::Named(Named::Delete), Modifiers::SHIFT));
    keep(&app, "delete-for-good");
    assert!(screen(&app).find("Delete \"a.txt\" for good?").is_ok());
    assert!(screen(&app).find("This cannot be undone.").is_ok());
    // Enter is on Cancel: nothing is deleted.
    key(&mut app, Named::Enter);
    assert!(left.path().join("a.txt").exists());
    assert!(screen(&app).find("This cannot be undone.").is_err());
}

#[test]
fn a_transfer_between_panes_on_one_folder_is_refused() {
    let dir = TestDir::new();
    fs::write(dir.path().join("a.txt"), b"content").unwrap();
    let mut app = app(&dir, &dir);
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::F5);
    assert!(screen(&app).find("Both panes show the same folder").is_ok());
}

#[test]
fn the_bar_names_the_function_keys() {
    let (left, right) = (TestDir::new(), TestDir::new());
    let app = app(&left, &right);
    let mut ui = screen(&app);
    for text in [
        "F3 View",
        "F4 Edit",
        "F5 Copy",
        "F6 Move",
        "F7 New folder",
        "F8 Delete",
    ] {
        assert!(ui.find(text).is_ok(), "{text} is not on the bar");
    }
}

#[test]
fn rename_refuses_a_name_that_is_taken() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("a.txt"), b"a").unwrap();
    fs::write(left.path().join("b.txt"), b"b").unwrap();

    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);
    let _ = app.update(Message::Key(Key::Named(Named::F6), Modifiers::SHIFT));
    keep(&app, "rename");
    assert!(screen(&app).find("New name").is_ok());
    let _ = app.update(Message::Dialog(crate::dialog::Message::Typed(
        "b.txt".into(),
    )));
    let _ = app.update(Message::Dialog(crate::dialog::Message::Submitted));
    assert!(screen(&app).find("b.txt is there already").is_ok());
    assert_eq!(fs::read(left.path().join("b.txt")).unwrap(), b"b");
}

#[test]
fn f3_shows_the_file_and_escape_brings_the_panes_back() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("notes.txt"), "first line\nsecond line\n").unwrap();

    let mut app = app(&left, &right);
    key(&mut app, Named::F3);
    assert!(app.viewer().is_none(), "the parent row is no file to view");
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::F3);
    app.viewer()
        .expect("F3 on a file opens the viewer")
        .settle();
    keep(&app, "viewer-text");
    {
        let mut ui = screen(&app);
        for text in ["first line", "second line", "1 Text", "3 Hex", "Esc Close"] {
            assert!(ui.find(text).is_ok(), "{text} is not in the viewer");
        }
        assert!(ui.find("F5 Copy").is_err());
    }

    let _ = app.update(Message::Key(Key::Character("3".into()), Modifiers::empty()));
    app.viewer().unwrap().settle();
    keep(&app, "viewer-hex");
    assert!(
        screen(&app)
            .find("00000000  66 69 72 73 74 20 6c 69  6e 65 0a 73 65 63 6f 6e  |first line.secon|")
            .is_ok()
    );

    key(&mut app, Named::Escape);
    assert!(app.viewer().is_none());
    assert!(screen(&app).find("F5 Copy").is_ok());
}
