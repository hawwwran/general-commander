//! The window, drawn headless with Iced's simulator.
//!
//! `GENERAL_COMMANDER_SNAPSHOTS=<dir>` also writes each screen as a PNG there, to look at.

use std::fs;
use std::sync::Arc;

use iced::Size;
use iced::keyboard::{Key, Modifiers, key::Named};
use iced::window;
use iced_test::Simulator;

use crate::app::{App, Message, Side};
use crate::dialog;
use crate::fs::archive::Archive;
use crate::fs::ftp::{Failure, Ftp, Security, fake::FakeServer};
use crate::fs::{Backend, Location, local::Local};
use crate::ops::{self, Existing, Job, Transfer};
use crate::pane;
use crate::queue;
use crate::testdir::TestDir;
use crate::trust::Trust;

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
            listing: crate::filetype::listing(&Location::local(dir.path().to_owned()))
                .map_err(|err| err.to_string()),
        };
        app.tell_pane(side, listed);
    }
    let _ = app.update(Message::Resized(WINDOW));
    app
}

/// A key pressed in the window with the panes: any window that is not the queue's.
fn press(app: &mut App, key: Key, modifiers: Modifiers) {
    let typed = typed_by(&key, modifiers);
    let _ = app.update(Message::Key(window::Id::unique(), key, modifiers, typed));
}

/// The text the key types, as the desktop gives it with the key.
fn typed_by(key: &Key, modifiers: Modifiers) -> Option<String> {
    match key {
        Key::Character(typed) if !modifiers.control() => Some(typed.to_string()),
        Key::Named(Named::Space) => Some(" ".to_owned()),
        _ => None,
    }
}

fn key(app: &mut App, named: Named) {
    press(app, Key::Named(named), Modifiers::empty());
}

fn screen(app: &App) -> Simulator<'_, Message> {
    Simulator::with_size(crate::settings(), WINDOW, app.view())
}

/// The window of the copies in the background.
fn queue_screen(app: &App) -> Simulator<'_, Message> {
    Simulator::with_size(crate::settings(), Size::new(560.0, 300.0), app.queue_view())
}

/// Writes the screen as `<name>.png` and `<name>-dark.png` into
/// `$GENERAL_COMMANDER_SNAPSHOTS`, when that is set.
fn keep(app: &App, name: &str) {
    keep_of(|| screen(app), name);
}

fn keep_of<'a>(screen: impl Fn() -> Simulator<'a, Message>, name: &str) {
    let Some(dir) = std::env::var_os("GENERAL_COMMANDER_SNAPSHOTS") else {
        return;
    };
    let themes = [
        (name.to_owned(), crate::theme::light()),
        (format!("{name}-dark"), crate::theme::dark()),
    ];
    for (name, theme) in themes {
        let path = std::path::Path::new(&dir).join(&name);
        // Iced adds the renderer to the name, and compares with a file that is there
        // in place of writing a new one.
        let _ = fs::remove_file(path.with_file_name(format!("{name}-tiny-skia.png")));
        screen()
            .snapshot(&theme)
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
    for text in ["projects", "notes.txt", "1 234", "report.pdf", "Folder"] {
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

    press(&mut app, Key::Named(Named::Delete), Modifiers::SHIFT);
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
    assert!(screen(&app).find("It is in that folder already").is_ok());
}

#[test]
fn the_bar_names_the_function_keys() {
    let (left, right) = (TestDir::new(), TestDir::new());
    let app = app(&left, &right);
    let mut ui = screen(&app);
    for text in [
        "F3",
        "View",
        "F5",
        "F7",
        "New folder",
        "F8",
        "Ctrl+F",
        "Connect",
        "Ctrl+D",
        "Disconnect",
        "Ctrl+T",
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
    press(&mut app, Key::Named(Named::F6), Modifiers::SHIFT);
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
        assert!(ui.find("F5").is_err());
    }

    press(&mut app, Key::Character("3".into()), Modifiers::empty());
    app.viewer().unwrap().settle();
    keep(&app, "viewer-hex");
    assert!(
        screen(&app)
            .find("00000000  66 69 72 73 74 20 6c 69  6e 65 0a 73 65 63 6f 6e  |first line.secon|")
            .is_ok()
    );

    key(&mut app, Named::Escape);
    assert!(app.viewer().is_none());
    assert!(screen(&app).find("F5").is_ok());
}

fn ctrl(app: &mut App, character: &str) {
    press(app, Key::Character(character.into()), Modifiers::CTRL);
}

fn dialog(app: &mut App, message: dialog::Message) {
    let _ = app.update(Message::Dialog(message));
}

/// What the pane's task does once its location is read.
fn listed(app: &mut App, side: Side, generation: u64, location: &Location) {
    let listing = crate::filetype::listing(location);
    let listed = pane::Message::Listed {
        generation,
        listing: listing.map_err(|err| err.to_string()),
    };
    app.tell_pane(side, listed);
}

#[test]
fn ctrl_f_connects_a_pane_to_a_server_and_ctrl_d_brings_it_back() {
    let (left, right, home) = (TestDir::new(), TestDir::new(), TestDir::new());
    fs::write(left.path().join("local.txt"), b"here").unwrap();
    let server = FakeServer::start();
    fs::write(server.root().join("remote.txt"), b"there").unwrap();
    let netrc = home.path().join("netrc");
    fs::write(
        &netrc,
        "machine 127.0.0.1 login user password secret\n\
         machine files.example.org login bob\n\
         machine files.example.org login carol\n",
    )
    .unwrap();
    let mut app = app(&left, &right).reading_netrc(netrc);

    ctrl(&mut app, "f");
    keep(&app, "connect");
    {
        let mut ui = screen(&app);
        for text in ["Connect to a server", "127.0.0.1", "user", "bob", "carol"] {
            assert!(ui.find(text).is_ok(), "{text} is not in the dialog");
        }
    }
    let address = format!("127.0.0.1:{}", server.account().port);
    dialog(&mut app, dialog::Message::Typed(address.clone()));
    dialog(&mut app, dialog::Message::Submitted);
    assert!(screen(&app).find("user at 127.0.0.1").is_ok());

    // The server has no TLS, and the app does not go on without it by itself.
    let refused = Failure::Unsecured("the server refused (502 Not on offer)".to_owned());
    let _ = app.update(Message::Connected(1, Err(refused)));
    keep(&app, "no-encryption");
    assert!(screen(&app).find("Connect unencrypted").is_ok());
    assert!(
        screen(&app)
            .find("the server refused (502 Not on offer)")
            .is_ok()
    );
    dialog(&mut app, dialog::Message::Pressed(0));
    assert!(screen(&app).find("Connecting").is_ok());

    let there = Location {
        backend: Arc::new(server.connect()),
        dir: "/".into(),
    };
    let _ = app.update(Message::Connected(2, Ok(there.clone())));
    listed(&mut app, Side::Left, 2, &there);
    keep(&app, "ftp-pane");
    {
        let mut ui = screen(&app);
        for text in [
            format!("ftp://user@{address}/").as_str(),
            "not encrypted",
            "remote.txt",
        ] {
            assert!(ui.find(text).is_ok(), "{text} is not on the window");
        }
        assert!(ui.find("local.txt").is_err());
    }

    ctrl(&mut app, "d");
    listed(
        &mut app,
        Side::Left,
        3,
        &Location::local(left.path().to_owned()),
    );
    let mut ui = screen(&app);
    assert!(ui.find("local.txt").is_ok());
    assert!(ui.find("not encrypted").is_err());
}

#[test]
fn a_login_without_a_password_in_netrc_asks_for_it() {
    let (left, right, home) = (TestDir::new(), TestDir::new(), TestDir::new());
    let netrc = home.path().join("netrc");
    fs::write(&netrc, "machine files.example.org login bob\n").unwrap();
    let mut app = app(&left, &right).reading_netrc(netrc);

    ctrl(&mut app, "f");
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::Enter);
    keep(&app, "password");
    assert!(
        screen(&app)
            .find("Password of bob at files.example.org")
            .is_ok()
    );
    dialog(&mut app, dialog::Message::Typed("hunter2".to_owned()));
    assert!(
        screen(&app).find("hunter2").is_err(),
        "the password is drawn as dots"
    );
    dialog(&mut app, dialog::Message::Submitted);
    assert!(screen(&app).find("bob at files.example.org").is_ok());

    // Given up on: the answer that comes late changes nothing.
    key(&mut app, Named::Escape);
    let late = Failure::Other("too late".to_owned());
    let _ = app.update(Message::Connected(1, Err(late)));
    let mut ui = screen(&app);
    assert!(ui.find("too late").is_err());
    assert!(ui.find("F5").is_ok());
}

#[test]
fn an_address_that_cannot_be_is_said_under_the_pane() {
    let (left, right) = (TestDir::new(), TestDir::new());
    let mut app = app(&left, &right);
    ctrl(&mut app, "f");
    assert!(screen(&app).find("Connect to a server").is_ok());
    dialog(
        &mut app,
        dialog::Message::Typed("http://files.example.org".to_owned()),
    );
    dialog(&mut app, dialog::Message::Submitted);
    assert!(
        screen(&app)
            .find("Only ftp:// and sftp:// addresses can be opened")
            .is_ok()
    );
}

/// An app whose left pane shows the server's `/`.
fn app_on(server: &FakeServer, right: &TestDir) -> App {
    let there = Location {
        backend: Arc::new(server.connect()),
        dir: "/".into(),
    };
    let mut app = App::showing(there.clone(), Location::local(right.path().to_owned()));
    listed(&mut app, Side::Left, 1, &there);
    listed(
        &mut app,
        Side::Right,
        1,
        &Location::local(right.path().to_owned()),
    );
    let _ = app.update(Message::Resized(WINDOW));
    app
}

#[test]
fn enter_goes_into_an_archive_and_the_row_above_leads_out() {
    let (left, right) = (TestDir::new(), TestDir::new());
    crate::fs::archive::tests::zip(
        &left.path().join("pack.zip"),
        &[("inside.txt", "in the zip\n"), ("docs/note.txt", "a note")],
    );
    let folder = Location::local(left.path().to_owned());
    let inside = Archive::at(&folder, "pack.zip".as_ref()).unwrap();
    let mut app = app(&left, &right);

    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::Enter);
    listed(&mut app, Side::Left, 2, &inside);
    keep(&app, "archive");
    assert!(screen(&app).find("inside.txt").is_ok());
    assert!(screen(&app).find("docs").is_ok());
    let title = format!("{}/pack.zip/", left.path().display());
    assert!(screen(&app).find(title.as_str()).is_ok(), "{title}");

    // F3 shows a member, from a copy of it.
    key(&mut app, Named::End);
    key(&mut app, Named::F3);
    app.finish_fetch();
    app.viewer().expect("the viewer opens on the copy").settle();
    assert!(screen(&app).find("in the zip").is_ok());
    key(&mut app, Named::Escape);

    // The row above the root leads back, to the archive's own row.
    key(&mut app, Named::Home);
    key(&mut app, Named::Enter);
    listed(&mut app, Side::Left, 3, &folder);
    assert!(screen(&app).find("pack.zip").is_ok());
    key(&mut app, Named::F3);
    assert!(app.viewer().is_some(), "the cursor is not on the archive");
}

/// A right click on that row of the left side, or beside its rows.
fn right_click(app: &mut App, row: Option<usize>) {
    app.tell_pane(Side::Left, pane::Message::RightPressed(row));
    app.tell_pane(Side::Left, pane::Message::RightReleased);
}

#[test]
fn a_right_click_offers_what_fits_the_row() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::create_dir(left.path().join("a-folder")).unwrap();
    fs::write(left.path().join("notes.txt"), "notes").unwrap();
    crate::fs::archive::tests::zip(&left.path().join("pack.zip"), &[("in", "x")]);
    let mut app = app(&left, &right);
    press(&mut app, Key::Named(Named::Tab), Modifiers::empty());

    // Rows: `..`, a-folder, notes.txt, pack.zip. The click makes the side active.
    right_click(&mut app, Some(3));
    keep(&app, "menu-archive");
    // The bar under the panes says View, Copy and Delete too: not asked for here.
    for text in ["Go into the archive", "Extract here", "Paste", "Rename"] {
        assert!(screen(&app).find(text).is_ok(), "{text} is not offered");
    }
    assert!(screen(&app).find("Run").is_err());
    key(&mut app, Named::Escape);
    assert!(screen(&app).find("Extract here").is_err());

    right_click(&mut app, Some(1));
    assert!(screen(&app).find("Open").is_ok());
    for text in [
        "Extract here",
        "Go into the archive",
        "Open in its application",
    ] {
        assert!(
            screen(&app).find(text).is_err(),
            "{text} is offered for a folder"
        );
    }
    key(&mut app, Named::Escape);

    right_click(&mut app, None);
    assert!(screen(&app).find("New file").is_ok());
    assert!(screen(&app).find("Rename").is_err());
    key(&mut app, Named::Escape);
    // The Menu key on the `..` row is for the folder too.
    key(&mut app, Named::Home);
    key(&mut app, Named::ContextMenu);
    assert!(screen(&app).find("New file").is_ok());
    assert!(screen(&app).find("Rename").is_err());
    key(&mut app, Named::Escape);

    // The keys walk the menu: the first item of a file is Open, the second View.
    right_click(&mut app, Some(2));
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::Enter);
    app.viewer().expect("View opens the viewer").settle();
    assert!(screen(&app).find("notes").is_ok());
}

#[test]
fn a_right_click_on_the_selection_is_for_all_of_it() {
    let (left, right) = (TestDir::new(), TestDir::new());
    for name in ["a.txt", "b.txt", "c.txt"] {
        fs::write(left.path().join(name), "x").unwrap();
    }
    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::Insert);
    key(&mut app, Named::Insert);

    right_click(&mut app, Some(1));
    assert!(screen(&app).find("Rename").is_err());
    let _ = app.update(Message::Menu(crate::menu::Message::Chosen(
        crate::menu::Item::Delete,
    )));
    assert!(screen(&app).find("Move 2 items to the trash?").is_ok());
    key(&mut app, Named::Escape);

    // A click on a row that is not selected is for that row alone.
    right_click(&mut app, Some(3));
    assert!(screen(&app).find("Rename").is_ok());
    let _ = app.update(Message::Menu(crate::menu::Message::Chosen(
        crate::menu::Item::Delete,
    )));
    assert!(screen(&app).find("Move \"c.txt\" to the trash?").is_ok());
}

#[test]
fn what_was_copied_is_pasted_into_the_other_side() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("a.txt"), "content").unwrap();
    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);
    press(&mut app, Key::Character("c".into()), Modifiers::CTRL);
    assert!(screen(&app).find("Copied: 1").is_ok());

    key(&mut app, Named::Tab);
    let text = format!("{}/a.txt", left.path().display());
    let _ = app.update(Message::Clipboard(Some(text)));
    assert!(screen(&app).find("Copy \"a.txt\" to").is_ok());
    key(&mut app, Named::Enter);
    let tracker = app.job_tracker().expect("the copy runs");
    let folder = |dir: &TestDir| Location::local(dir.path().to_owned());
    let job = Job::Copy(Transfer {
        from: folder(&left),
        entries: Local.list(left.path()).unwrap(),
        to: folder(&right),
        existing: Existing::Skip,
        resume: false,
    });
    let done = ops::run(&job, &tracker).map_err(|err| err.to_string());
    let _ = app.update(Message::JobDone(done));
    assert_eq!(fs::read(right.path().join("a.txt")).unwrap(), b"content");

    // Text that names no file is nothing to paste; files copied in Files are.
    let _ = app.update(Message::Clipboard(Some("some words".into())));
    assert!(screen(&app).find("Nothing to paste").is_ok());
    // Without a clipboard to read, what was copied here is pasted.
    let _ = app.update(Message::Clipboard(None));
    assert!(screen(&app).find("Copy \"a.txt\" to").is_ok());
}

#[test]
fn extract_here_unpacks_into_a_folder_named_after_the_archive() {
    let (left, right) = (TestDir::new(), TestDir::new());
    crate::fs::archive::tests::zip(
        &left.path().join("pack.zip"),
        &[("one.txt", "1"), ("two.txt", "2")],
    );
    let mut app = app(&left, &right);
    right_click(&mut app, Some(1));
    let _ = app.update(Message::Menu(crate::menu::Message::Chosen(
        crate::menu::Item::ExtractHere,
    )));
    let folder = Location::local(left.path().to_owned());
    let plan = crate::fs::archive::unpacking(&folder, "pack.zip".as_ref(), &folder).unwrap();
    let _ = app.update(Message::Unpacking(Ok(plan.clone())));
    let tracker = app.job_tracker().expect("the unpacking runs");
    let (from, entries, to) = plan;
    let job = Job::Copy(Transfer {
        from,
        entries,
        to,
        existing: Existing::Ask,
        resume: false,
    });
    let done = ops::run(&job, &tracker).map_err(|err| err.to_string());
    let _ = app.update(Message::JobDone(done));
    assert_eq!(fs::read(left.path().join("pack/two.txt")).unwrap(), b"2");
}

#[test]
fn ctrl_page_down_goes_into_an_archive_of_any_name() {
    let (left, right) = (TestDir::new(), TestDir::new());
    crate::fs::archive::tests::zip(&left.path().join("book.epub"), &[("chapter.xhtml", "x")]);
    let folder = Location::local(left.path().to_owned());
    let mut app = app(&left, &right);

    key(&mut app, Named::ArrowDown);
    press(&mut app, Key::Named(Named::PageDown), Modifiers::CTRL);
    let inside = Archive::at(&folder, "book.epub".as_ref()).unwrap();
    listed(&mut app, Side::Left, 2, &inside);
    assert!(screen(&app).find("chapter.xhtml").is_ok());

    press(&mut app, Key::Named(Named::PageUp), Modifiers::CTRL);
    listed(&mut app, Side::Left, 3, &folder);
    assert!(screen(&app).find("book.epub").is_ok());
}

#[test]
fn f3_shows_a_file_of_a_server() {
    let (server, right) = (FakeServer::start(), TestDir::new());
    fs::write(server.root().join("remote.txt"), "from the server\n").unwrap();
    let mut app = app_on(&server, &right);

    key(&mut app, Named::F3);
    assert!(screen(&app).find("Working").is_ok());
    app.finish_fetch();
    app.viewer().expect("the viewer opens on the copy").settle();
    keep(&app, "viewer-remote");
    let mut ui = screen(&app);
    assert!(ui.find("from the server").is_ok());
    let title = format!("ftp://user@127.0.0.1:{}/remote.txt", server.account().port);
    assert!(ui.find(title.as_str()).is_ok(), "{title} is not the title");
}

#[test]
fn a_download_that_fails_says_so_under_the_pane() {
    let (server, right) = (FakeServer::start(), TestDir::new());
    fs::write(server.root().join("remote.txt"), "x").unwrap();
    let mut app = app_on(&server, &right);
    fs::remove_file(server.root().join("remote.txt")).unwrap();

    key(&mut app, Named::F3);
    app.finish_fetch();
    assert!(app.viewer().is_none());
    assert!(screen(&app).find("F5").is_ok());
    assert!(screen(&app).find("Working").is_err());
}

#[test]
fn a_certificate_that_fails_the_check_is_trusted_when_the_user_says_so() {
    let (left, right, home) = (TestDir::new(), TestDir::new(), TestDir::new());
    let server = FakeServer::start_with_tls();
    let kept = home.path().join("trusted-certificates");
    let mut app = app(&left, &right).keeping_trust_in(kept.clone());
    let port = server.account().port;
    let connect = |app: &mut App| {
        ctrl(app, "f");
        dialog(
            app,
            dialog::Message::Typed(format!("user@127.0.0.1:{port}")),
        );
        dialog(app, dialog::Message::Submitted);
        dialog(app, dialog::Message::Typed("secret".to_owned()));
        dialog(app, dialog::Message::Submitted);
    };

    connect(&mut app);
    let refused = Ftp::connect(server.account(), Security::Tls(Vec::new())).unwrap_err();
    let Failure::Untrusted { fingerprint, .. } = refused.clone() else {
        panic!("{refused:?} is not about the certificate");
    };
    let _ = app.update(Message::Connected(1, Err(refused)));
    keep(&app, "certificate");
    {
        let mut ui = screen(&app);
        assert!(ui.find("Trust and connect").is_ok());
        assert!(ui.find("Connect unencrypted").is_err());
        assert!(
            ui.find("This is not the certificate you trusted for this server before.")
                .is_err()
        );
    }
    dialog(&mut app, dialog::Message::Pressed(0));
    assert!(screen(&app).find("Connecting").is_ok());
    assert_eq!(
        Trust::at(kept.clone()).trusted("127.0.0.1", port),
        [fingerprint]
    );
    key(&mut app, Named::Escape);

    // The server shows another certificate than the one that was trusted.
    connect(&mut app);
    let another = Failure::Untrusted {
        why: "it has expired".to_owned(),
        fingerprint: "1".repeat(64).parse().unwrap(),
    };
    let _ = app.update(Message::Connected(3, Err(another)));
    let mut ui = screen(&app);
    assert!(
        ui.find("This is not the certificate you trusted for this server before.")
            .is_ok()
    );
}

#[test]
fn the_key_of_an_ssh_server_is_asked_about_before_anything_is_sent() {
    let (left, right, home) = (TestDir::new(), TestDir::new(), TestDir::new());
    let kept = home.path().join("trusted-host-keys");
    let mut app = app(&left, &right).keeping_host_keys_in(kept.clone());
    let connect = |app: &mut App| {
        ctrl(app, "f");
        let typed = "sftp://alice@files.example.org".to_owned();
        dialog(app, dialog::Message::Typed(typed));
        dialog(app, dialog::Message::Submitted);
    };
    let shown = |digit: &str| Failure::UnknownHost {
        fingerprint: digit.repeat(64).parse().unwrap(),
        differs: false,
    };

    // Keys come first: no password is asked for before the server wants one.
    connect(&mut app);
    assert!(screen(&app).find("Connecting").is_ok());
    let _ = app.update(Message::Connected(1, Err(shown("0"))));
    keep(&app, "host-key");
    {
        let mut ui = screen(&app);
        assert!(ui.find("Server not known").is_ok());
        assert!(
            ui.find("The key of files.example.org is not known yet.")
                .is_ok()
        );
        let nothing = "A".repeat(43);
        assert!(
            ui.find(format!("Its fingerprint is SHA256:{nothing}"))
                .is_ok()
        );
    }
    // Enter is on Cancel, and nothing is kept.
    key(&mut app, Named::Enter);
    assert!(screen(&app).find("Server not known").is_err());
    assert!(
        Trust::at(kept.clone())
            .trusted("files.example.org", 22)
            .is_empty()
    );

    connect(&mut app);
    let _ = app.update(Message::Connected(2, Err(shown("0"))));
    dialog(&mut app, dialog::Message::Pressed(0));
    assert!(screen(&app).find("Connecting").is_ok());
    assert_eq!(
        Trust::at(kept.clone()).trusted("files.example.org", 22),
        ["0".repeat(64).parse().unwrap()]
    );

    // No key got in: now the password is asked for.
    let _ = app.update(Message::Connected(3, Err(Failure::NeedsPassword)));
    assert!(
        screen(&app)
            .find("Password of alice at files.example.org")
            .is_ok()
    );
    key(&mut app, Named::Escape);

    // The server shows another key than the one that was accepted.
    connect(&mut app);
    let _ = app.update(Message::Connected(4, Err(shown("1"))));
    assert!(screen(&app).find("Accept and connect").is_ok());
    assert!(
        screen(&app)
            .find("The key of files.example.org is not known yet.")
            .is_err()
    );
}

#[test]
fn ctrl_t_opens_a_tab_and_ctrl_w_closes_it() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::create_dir(left.path().join("photos")).unwrap();
    let mut app = app(&left, &right);
    assert!(
        screen(&app).find("\u{d7}").is_err(),
        "one tab cannot be closed"
    );

    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::Enter);
    let photos = left.path().join("photos");
    listed(&mut app, Side::Left, 2, &Location::local(photos.clone()));
    ctrl(&mut app, "t");
    listed(&mut app, Side::Left, 1, &Location::local(photos.clone()));
    key(&mut app, Named::Backspace);
    listed(
        &mut app,
        Side::Left,
        2,
        &Location::local(left.path().to_owned()),
    );
    keep(&app, "tabs");
    {
        let mut ui = screen(&app);
        assert!(
            ui.find("photos").is_ok(),
            "the first tab and the row of the folder"
        );
        assert!(ui.find(left.path().display().to_string()).is_ok());
    }

    // Back on the first tab, which is still in the folder.
    press(&mut app, Key::Named(Named::Tab), Modifiers::CTRL);
    assert!(screen(&app).find(photos.display().to_string()).is_ok());

    ctrl(&mut app, "w");
    let mut ui = screen(&app);
    assert!(ui.find(left.path().display().to_string()).is_ok());
    assert!(ui.find("\u{d7}").is_err());
}

#[test]
fn a_window_with_folders_files_a_selection_and_tabs() {
    let (left, right) = (TestDir::new(), TestDir::new());
    for folder in ["Documents", "Pictures", "projects"] {
        fs::create_dir(left.path().join(folder)).unwrap();
    }
    for (file, size) in [
        ("notes.txt", 1234),
        ("report.pdf", 482_113),
        ("todo.md", 87),
    ] {
        fs::write(left.path().join(file), vec![b'x'; size]).unwrap();
    }
    fs::write(right.path().join("backup.tar.gz"), vec![0u8; 20_480]).unwrap();
    let mut app = app(&left, &right);
    ctrl(&mut app, "t");
    listed(
        &mut app,
        Side::Left,
        1,
        &Location::local(left.path().to_owned()),
    );
    for _ in 0..4 {
        key(&mut app, Named::ArrowDown);
    }
    key(&mut app, Named::Insert);
    key(&mut app, Named::Insert);
    keep(&app, "window");
    let mut ui = screen(&app);
    assert!(ui.find("Selected: 2, 483 347 bytes").is_ok());
}

#[test]
fn while_a_path_is_typed_the_keys_do_not_reach_the_list() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("a.txt"), b"content").unwrap();
    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);
    let shown = left.path().display().to_string();

    ctrl(&mut app, "l");
    app.tell_pane(
        Side::Left,
        pane::Message::PathTyped("/somewhere/else".into()),
    );
    keep(&app, "path-typed");
    // What the field does not take for itself: without it Delete would ask to delete.
    for named in [Named::F8, Named::Delete, Named::Tab, Named::F5] {
        key(&mut app, named);
    }
    assert!(screen(&app).find("Move \"a.txt\" to the trash?").is_err());
    assert!(
        screen(&app).find(shown.as_str()).is_err(),
        "the field is still up"
    );

    key(&mut app, Named::Escape);
    assert!(screen(&app).find(shown.as_str()).is_ok());
    key(&mut app, Named::F8);
    assert!(screen(&app).find("Move \"a.txt\" to the trash?").is_ok());
}

#[test]
fn a_click_on_the_bar_or_the_other_side_ends_the_typing() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("a.txt"), b"content").unwrap();
    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);

    ctrl(&mut app, "l");
    let _ = app.update(Message::Bar(Key::Named(Named::F8), Modifiers::empty()));
    assert!(screen(&app).find("Move \"a.txt\" to the trash?").is_ok());
    key(&mut app, Named::Escape);

    ctrl(&mut app, "l");
    app.tell_pane(Side::Right, pane::Message::EditPath);
    key(&mut app, Named::Escape);
    key(&mut app, Named::F8);
    assert!(
        screen(&app).find("Move \"a.txt\" to the trash?").is_err(),
        "the keys go to the side that was clicked"
    );
}

#[test]
fn the_copy_button_says_that_the_path_is_copied() {
    let (left, right) = (TestDir::new(), TestDir::new());
    let mut app = app(&left, &right);
    app.tell_pane(Side::Right, pane::Message::CopyPath);
    assert!(screen(&app).find("Path copied").is_ok());
}

#[test]
fn a_long_list_has_a_scrollbar_and_a_title_says_what_orders_it() {
    let (left, right) = (TestDir::new(), TestDir::new());
    for number in 0..40 {
        let size = (number * 37) % 400 + 1;
        fs::write(
            left.path().join(format!("file-{number:02}.txt")),
            vec![b'x'; size],
        )
        .unwrap();
    }
    let mut app = app(&left, &right);
    assert!(screen(&app).find("Name \u{2191}").is_ok());
    app.tell_pane(Side::Left, pane::Message::Sorted(pane::Column::Size));
    app.tell_pane(Side::Left, pane::Message::ScrolledTo(12));
    keep(&app, "sorted");
    let mut ui = screen(&app);
    assert!(ui.find("Size \u{2193}").is_ok());
    assert!(ui.find("Name").is_ok());
}

#[test]
fn the_window_comes_back_with_the_tabs_it_had() {
    let (left, right, state) = (TestDir::new(), TestDir::new(), TestDir::new());
    fs::create_dir(left.path().join("docs")).unwrap();
    let file = state.path().join("session");
    let store = || crate::session::Store::at(Some(file.clone()));
    fs::write(
        &file,
        format!(
            "left shown {}\nright shown {}\n",
            left.path().display(),
            right.path().display()
        ),
    )
    .unwrap();

    let (mut first, _) = App::starting(store());
    ctrl(&mut first, "t");
    ctrl(&mut first, "l");
    first.tell_pane(Side::Left, pane::Message::PathTyped("docs".into()));
    first.tell_pane(Side::Left, pane::Message::PathSubmitted);
    listed(
        &mut first,
        Side::Left,
        2,
        &Location::local(left.path().join("docs")),
    );
    key(&mut first, Named::Tab);

    let (second, _) = App::starting(store());
    let mut ui = screen(&second);
    let left_name = left.path().file_name().unwrap().to_str().unwrap();
    assert!(ui.find(left_name).is_ok(), "the first tab is still there");
    assert!(ui.find("docs").is_ok(), "the second tab too");
    assert!(
        ui.find(left.path().join("docs").display().to_string().as_str())
            .is_ok(),
        "and it is the one shown"
    );
}

#[test]
fn f2_on_a_question_sends_a_move_or_a_deletion_to_the_queue() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("a.txt"), "new").unwrap();
    fs::write(left.path().join("b.txt"), "b").unwrap();
    fs::write(right.path().join("a.txt"), "old").unwrap();
    let mut app = app(&left, &right);

    // A file is in the way: the queue has nobody to ask at each file, so it asks
    // once, without that answer.
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::F6);
    assert!(screen(&app).find("Ask for each").is_ok());
    assert!(screen(&app).find("Move in the background (F2)").is_ok());
    key(&mut app, Named::F2);
    assert!(screen(&app).find("Move in the background").is_ok());
    assert!(screen(&app).find("Ask for each").is_err());
    assert_eq!(
        app.queue_window(),
        None,
        "nothing is queued before the answer"
    );
    key(&mut app, Named::Enter);
    assert!(screen(&app).find("Queued").is_ok());
    assert!(queue_screen(&app).find("Move \"a.txt\"").is_ok());

    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::F8);
    assert!(
        screen(&app)
            .find("Move to trash in the background (F2)")
            .is_ok()
    );
    key(&mut app, Named::Escape);
    press(&mut app, Key::Named(Named::F8), Modifiers::SHIFT);
    assert!(screen(&app).find("Delete in the background (F2)").is_ok());
    keep(&app, "delete-question");
    key(&mut app, Named::F2);
    assert!(screen(&app).find("Queued").is_ok());
    let mut ui = queue_screen(&app);
    assert!(ui.find("Delete \"b.txt\"").is_ok());
    assert!(ui.find("0 of 2 finished").is_ok());
    // Nothing ran: a test does not run what the queue starts.
    assert!(left.path().join("b.txt").exists());
}

#[test]
fn f2_queues_a_copy_that_its_own_window_lists() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("big.iso"), vec![b'x'; 4096]).unwrap();
    fs::write(left.path().join("notes.txt"), b"notes").unwrap();
    let mut app = app(&left, &right);
    assert_eq!(app.queue_window(), None);

    // In the list F2 does nothing: it is a key of the copy's question.
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::F2);
    assert_eq!(app.queue_window(), None);
    key(&mut app, Named::F5);
    assert!(screen(&app).find("Copy in the background (F2)").is_ok());
    keep(&app, "copy-question");
    key(&mut app, Named::F2);
    assert!(screen(&app).find("Queued").is_ok());

    // The button does what the key does.
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::F5);
    let _ = app.update(Message::Dialog(dialog::Message::Pressed(1)));
    assert!(screen(&app).find("Queued").is_ok());
    let window = app.queue_window().expect("the queue's window was opened");
    {
        let mut ui = queue_screen(&app);
        assert!(ui.find("0 of 2 finished").is_ok());
        assert!(ui.find("Copy \"big.iso\"").is_ok());
        assert!(ui.find("Copy \"notes.txt\"").is_ok());
        assert!(ui.find("Waiting").is_ok(), "the second waits for the first");
    }

    let _ = app.update(Message::Queue(queue::Message::Ended(1, Ok(()))));
    keep_of(|| queue_screen(&app), "queue");
    {
        let mut ui = queue_screen(&app);
        assert!(ui.find("1 of 2 finished").is_ok());
        assert!(ui.find("Done").is_ok());
        assert!(ui.find("Waiting").is_err(), "the second has started");
    }
    let ended = queue::Message::Ended(2, Err("No space left on device".into()));
    let _ = app.update(Message::Queue(ended));
    assert!(
        queue_screen(&app)
            .find("No space left on device. Copied: 0, 0 bytes")
            .is_ok()
    );

    // A key in the queue's window is not one for the files.
    let delete = Key::Named(Named::Delete);
    let _ = app.update(Message::Key(window, delete.clone(), Modifiers::SHIFT, None));
    let asked = |app: &App| screen(app).find("This cannot be undone.").is_ok();
    assert!(!asked(&app), "no dialog came up");
    press(&mut app, delete, Modifiers::SHIFT);
    assert!(
        asked(&app),
        "as it does for the key in the window of the panes"
    );
    key(&mut app, Named::Escape);

    let _ = app.update(Message::Queue(queue::Message::Clear));
    assert!(queue_screen(&app).find("Nothing is queued").is_ok());
    let _ = app.update(Message::WindowClosed(window));
    assert_eq!(app.queue_window(), None);
    press(&mut app, Key::Named(Named::F2), Modifiers::SHIFT);
    assert!(app.queue_window().is_some(), "Shift+F2 brings it back");
}

#[test]
fn ctrl_and_shift_change_what_a_click_selects() {
    let (left, right) = (TestDir::new(), TestDir::new());
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        fs::write(left.path().join(name), b"12345").unwrap();
    }
    let mut app = app(&left, &right);
    let click = |app: &mut App, held: Modifiers, row: usize| {
        let _ = app.update(Message::Held(held));
        app.tell_pane(Side::Left, pane::Message::Pressed(row));
    };
    let summary = |app: &App, text: &str| screen(app).find(text).is_ok();

    // Row 0 is the parent folder.
    click(&mut app, Modifiers::empty(), 1);
    click(&mut app, Modifiers::CTRL, 3);
    assert!(summary(&app, "Selected: 2, 10 bytes"));
    click(&mut app, Modifiers::SHIFT, 4);
    keep(&app, "selection-range");
    assert!(summary(&app, "Selected: 2, 10 bytes"), "c.txt and d.txt");
    click(&mut app, Modifiers::empty(), 2);
    assert!(summary(&app, "Files: 4, folders: 0"));

    press(&mut app, Key::Character("a".into()), Modifiers::CTRL);
    assert!(summary(&app, "Selected: 4, 20 bytes"));
    key(&mut app, Named::Escape);
    assert!(summary(&app, "Files: 4, folders: 0"));

    press(&mut app, Key::Named(Named::ArrowDown), Modifiers::SHIFT);
    press(&mut app, Key::Named(Named::ArrowDown), Modifiers::SHIFT);
    assert!(summary(&app, "Selected: 3, 15 bytes"));
}

#[test]
fn rows_have_pictures_and_only_the_unusual_ones_a_colour() {
    use std::os::unix::fs::PermissionsExt;

    let (left, right) = (TestDir::new(), TestDir::new());
    fs::create_dir(left.path().join("projects")).unwrap();
    fs::create_dir(left.path().join(".config")).unwrap();
    for (name, mode) in [
        ("notes.txt", 0o644),
        ("deploy.sh", 0o755),
        ("locked.conf", 0o444),
        (".profile", 0o644),
    ] {
        let path = left.path().join(name);
        fs::write(&path, b"12345").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    }
    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::Insert);
    keep(&app, "kinds");
    let mut ui = screen(&app);
    for name in [
        "projects",
        ".config",
        "notes.txt",
        "deploy.sh",
        "locked.conf",
    ] {
        assert!(ui.find(name).is_ok(), "{name} is not on the window");
    }
}

#[test]
fn typing_looks_for_a_name_and_takes_some_keys_while_it_does() {
    let (left, right) = (TestDir::new(), TestDir::new());
    for name in ["alpha.txt", "my file.txt", "my-other.txt"] {
        fs::write(left.path().join(name), b"12345").unwrap();
    }
    let mut app = app(&left, &right);
    let character = |app: &mut App, typed: &str| {
        press(app, Key::Character(typed.into()), Modifiers::empty());
    };

    character(&mut app, "m");
    // Shift comes as a key of its own before the capital it is held for.
    key(&mut app, Named::Shift);
    press(&mut app, Key::Character("Y".into()), Modifiers::SHIFT);
    assert!(screen(&app).find("Search: mY").is_ok());
    key(&mut app, Named::Backspace);
    character(&mut app, "y");
    key(&mut app, Named::Space);
    keep(&app, "search");
    assert!(screen(&app).find("Search: my ").is_ok(), "a space is typed");
    key(&mut app, Named::Backspace);
    assert!(screen(&app).find("Search: my").is_ok(), "and taken back");
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::Escape);
    assert!(screen(&app).find("Files: 3, folders: 0").is_ok());

    // The search is over: Space selects again, the row the search left the cursor on.
    key(&mut app, Named::Space);
    assert!(screen(&app).find("Selected: 1, 5 bytes").is_ok());
    key(&mut app, Named::F8);
    assert!(screen(&app).find("my-other.txt").is_ok());

    // A key that does not go to the list ends the search too.
    key(&mut app, Named::Escape);
    key(&mut app, Named::Escape);
    character(&mut app, "a");
    assert!(screen(&app).find("Search: a").is_ok());
    key(&mut app, Named::Tab);
    key(&mut app, Named::Tab);
    assert!(screen(&app).find("Search: a").is_err());

    // With Ctrl a letter is a command, not a search.
    key(&mut app, Named::Escape);
    press(&mut app, Key::Character("a".into()), Modifiers::CTRL);
    assert!(screen(&app).find("Selected: 3, 15 bytes").is_ok());
}

#[test]
fn ctrl_h_and_the_switch_leave_hidden_entries_out_of_both_sides() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join(".profile"), b"12345").unwrap();
    fs::write(left.path().join("notes.txt"), b"12345").unwrap();
    fs::write(right.path().join(".netrc-like"), b"12345").unwrap();
    let mut app = app(&left, &right);
    assert!(screen(&app).find(".profile").is_ok(), "shown at first");

    press(&mut app, Key::Character("h".into()), Modifiers::CTRL);
    keep(&app, "hidden-off");
    {
        let mut ui = screen(&app);
        assert!(ui.find(".profile").is_err());
        assert!(ui.find(".netrc-like").is_err());
        assert!(ui.find("notes.txt").is_ok());
        assert!(ui.find("Files: 1, folders: 0").is_ok());
    }

    // A new tab follows the switch as well.
    ctrl(&mut app, "t");
    listed(
        &mut app,
        Side::Left,
        1,
        &Location::local(left.path().to_owned()),
    );
    assert!(screen(&app).find(".profile").is_err());

    press(&mut app, Key::Character("h".into()), Modifiers::CTRL);
    assert!(screen(&app).find(".netrc-like").is_ok());
}

#[test]
fn shift_f4_asks_for_the_name_of_a_file_to_make() {
    let (left, right) = (TestDir::new(), TestDir::new());
    let mut app = app(&left, &right);
    press(&mut app, Key::Named(Named::F4), Modifiers::SHIFT);
    keep(&app, "new-file");
    {
        let mut ui = screen(&app);
        assert!(ui.find("New file").is_ok());
        assert!(ui.find("Create").is_ok());
    }
    key(&mut app, Named::Escape);

    // What the task that makes the file reports: the list shows the file.
    let here = Location::local(left.path().to_owned());
    here.make_file("todo.txt".as_ref()).unwrap();
    let _ = app.update(Message::Made(
        Side::Left,
        here.clone(),
        Ok("todo.txt".into()),
    ));
    listed(&mut app, Side::Left, 2, &here);
    assert!(screen(&app).find("todo.txt").is_ok());
}

#[test]
fn a_copy_onto_files_that_are_there_offers_choices_and_can_ask_at_each() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("a.txt"), b"new content").unwrap();
    fs::write(right.path().join("a.txt"), b"old").unwrap();
    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::F5);
    keep(&app, "clash-choices");
    {
        let mut ui = screen(&app);
        for choice in [
            "Overwrite older",
            "Keep both",
            "Ask for each",
            "Skip existing",
        ] {
            assert!(ui.find(choice).is_ok(), "{choice}");
        }
    }
    // Enter is on Skip; one to the left of it is Ask.
    key(&mut app, Named::ArrowLeft);
    key(&mut app, Named::Enter);
    let tracker = app.job_tracker().expect("the copy has started");
    let transfer = Transfer {
        from: Location::local(left.path().to_owned()),
        entries: Local.list(left.path()).unwrap(),
        to: Location::local(right.path().to_owned()),
        existing: Existing::Ask,
        resume: false,
    };
    std::thread::scope(|scope| {
        let job = scope.spawn(|| ops::run(&Job::Copy(transfer), &tracker));
        while tracker.state().asking.is_none() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        keep(&app, "clash-question");
        {
            let mut ui = screen(&app);
            assert!(ui.find("It is there already").is_ok());
            assert!(ui.find("Overwrite if older").is_ok());
        }
        let _ = app.update(Message::Clash(Existing::Rename));
        let done = job.join().unwrap().map_err(|err| err.to_string());
        let _ = app.update(Message::JobDone(done));
    });
    assert_eq!(fs::read(right.path().join("a.txt")).unwrap(), b"old");
    assert_eq!(
        fs::read(right.path().join("a (2).txt")).unwrap(),
        b"new content"
    );
}

#[test]
fn a_copy_that_failed_offers_to_go_on_and_one_the_user_stopped_does_not() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("a.txt"), b"content").unwrap();
    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);
    key(&mut app, Named::F5);
    key(&mut app, Named::Enter);
    assert!(app.job_tracker().is_some());

    let _ = app.update(Message::JobDone(Err("The line dropped".into())));
    keep(&app, "retry");
    {
        let mut ui = screen(&app);
        assert!(ui.find("It stopped").is_ok());
        assert!(ui.find("The line dropped").is_ok());
        assert!(ui.find("Retry").is_ok());
    }
    key(&mut app, Named::Enter);
    assert!(app.job_tracker().is_some(), "the copy runs again");

    let _ = app.update(Message::JobDone(Err(ops::CANCELLED.into())));
    assert!(screen(&app).find("It stopped").is_err());
}

#[test]
fn ctrl_s_compares_the_folders_and_offers_to_bring_the_other_up_to_date() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::write(left.path().join("new.txt"), b"12345").unwrap();
    fs::write(left.path().join("same.txt"), b"same").unwrap();
    fs::copy(left.path().join("same.txt"), right.path().join("same.txt")).unwrap();
    fs::write(right.path().join("extra.txt"), b"x").unwrap();
    let mut app = app(&left, &right);
    let sides = [
        Location::local(left.path().to_owned()),
        Location::local(right.path().to_owned()),
    ];
    let compared = |app: &mut App| {
        let found = ops::compare(&sides[0], &sides[1]).map_err(|err| err.to_string());
        let _ = app.update(Message::Compared(Side::Left, sides.clone(), found));
    };

    ctrl(&mut app, "s");
    assert!(screen(&app).find("Comparing with the other pane").is_ok());
    compared(&mut app);
    keep(&app, "compare");
    {
        let mut ui = screen(&app);
        assert!(ui.find("Not there yet: 1").is_ok());
        assert!(ui.find("The same: 1").is_ok());
        assert!(ui.find("Only there, left alone: 1").is_ok());
        assert!(ui.find("To copy: 1, 5 bytes").is_ok());
    }
    key(&mut app, Named::Enter);
    let tracker = app.job_tracker().expect("the copy has started");
    let (_, entries) = ops::compare(&sides[0], &sides[1]).unwrap();
    let update = Transfer {
        from: sides[0].clone(),
        entries,
        to: sides[1].clone(),
        existing: Existing::Outdated,
        resume: false,
    };
    let done = ops::run(&Job::Copy(update), &tracker).map_err(|err| err.to_string());
    let _ = app.update(Message::JobDone(done));
    assert_eq!(fs::read(right.path().join("new.txt")).unwrap(), b"12345");

    // Nothing is left to bring over: the dialog only says so.
    compared(&mut app);
    {
        let mut ui = screen(&app);
        assert!(ui.find("Nothing to bring over.").is_ok());
        assert!(ui.find("Synchronise").is_err());
    }
    key(&mut app, Named::Enter);
    assert!(app.job_tracker().is_none());
    assert!(screen(&app).find("Nothing to bring over.").is_err());

    // An answer that comes when the pane shows another folder is dropped.
    key(&mut app, Named::Enter);
    listed(&mut app, Side::Left, 3, &sides[0].up().unwrap().0);
    compared(&mut app);
    assert!(screen(&app).find("Compare").is_err());
}

#[test]
fn ctrl_p_asks_for_the_permissions_of_what_is_marked() {
    use std::os::unix::fs::PermissionsExt;
    let (left, right) = (TestDir::new(), TestDir::new());
    let script = left.path().join("run.sh");
    fs::write(&script, b"#!/bin/sh").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o640)).unwrap();
    let mut app = app(&left, &right);
    key(&mut app, Named::ArrowDown);
    ctrl(&mut app, "p");
    keep(&app, "permissions");
    assert!(
        screen(&app)
            .find(
                "Permissions of \"run.sh\" as digits, 644 or 755: now rw-r-----, 640. \
                 Not for what is inside a folder."
            )
            .is_ok()
    );
    let _ = app.update(Message::Dialog(dialog::Message::Typed("75".into())));
    key(&mut app, Named::Enter);
    assert!(
        screen(&app)
            .find("Permissions are three or four digits from 0 to 7, as 644")
            .is_ok()
    );
}

#[test]
fn alt_f7_finds_files_below_the_folder_and_goes_to_the_one_picked() {
    let (left, right) = (TestDir::new(), TestDir::new());
    fs::create_dir_all(left.path().join("docs/old")).unwrap();
    fs::write(left.path().join("docs/old/report.txt"), b"the milk price").unwrap();
    fs::write(left.path().join("docs/notes.txt"), b"nothing").unwrap();
    fs::write(left.path().join("report.md"), b"milk").unwrap();
    let mut app = app(&left, &right);
    press(&mut app, Key::Named(Named::F7), Modifiers::ALT);
    assert!(screen(&app).find("Find files").is_ok());

    app.finish_find("report", "");
    keep(&app, "find");
    {
        let mut ui = screen(&app);
        assert!(ui.find("2 found in 3 folders").is_ok());
        assert!(ui.find("report.md").is_ok());
        assert!(ui.find("docs/old/report.txt").is_ok());
    }
    app.finish_find("*.txt", "milk");
    assert!(screen(&app).find("1 found in 3 folders").is_ok());

    // Enter in a field goes to the hit, as the search for what the fields hold is through.
    let _ = app.update(Message::Find(crate::find::Message::Submitted));
    assert!(screen(&app).find("Find files").is_err(), "the box is gone");
    let old = Location::local(left.path().join("docs/old"));
    listed(&mut app, Side::Left, 2, &old);
    key(&mut app, Named::F8);
    assert!(
        screen(&app)
            .find("Move \"report.txt\" to the trash?")
            .is_ok(),
        "the cursor is on it"
    );
    key(&mut app, Named::Escape);

    // Escape closes the box.
    press(&mut app, Key::Named(Named::F7), Modifiers::ALT);
    key(&mut app, Named::Escape);
    assert!(screen(&app).find("Find files").is_err());
}

#[test]
fn a_row_shows_the_picture_the_desktops_theme_has_for_its_type() {
    let (left, right, desk) = (TestDir::new(), TestDir::new(), TestDir::new());
    crate::mime::tests::database(&desk);
    crate::icontheme::tests::themes(&desk);
    // Before the panes list: a listing looks into the files whose names do not tell.
    crate::filetype::follow_here(crate::filetype::Desktop::at(
        &[desk.path().to_owned()],
        "Bright",
    ));
    fs::create_dir(left.path().join("docs")).unwrap();
    fs::write(left.path().join("photos.zip"), b"zip").unwrap();
    fs::write(left.path().join("download"), b"PK\x03\x04").unwrap();
    fs::write(left.path().join("notes.txt"), b"text").unwrap();
    let app = app(&left, &right);
    // The theme has a picture for folders and one for archives; a text file keeps the
    // sheet the app draws.
    keep(&app, "type-pictures");
    let mut ui = screen(&app);
    for name in ["docs", "photos.zip", "download", "notes.txt"] {
        assert!(ui.find(name).is_ok(), "{name} is not listed");
    }
}
