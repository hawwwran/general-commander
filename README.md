# General Commander

A two-pane file manager for Linux with FTP and SFTP, driven from the keyboard. Written in Rust
with [Iced](https://iced.rs).

Each side has tabs, and the app comes back with the tabs it was left with. A click on
a column's title orders the list by it, and again turns the order round. The window
follows the desktop's light or dark setting.

A row has the picture Files would show for it. The type of a file is told the way
GIO tells it, from the desktop's MIME database: by the name, and on the local disk by
the file's first bytes where the name says nothing (on a server by the name alone). The
picture comes from the icon theme GNOME is set to, where the theme has it as PNG; for
the rest the app draws a sheet or a folder of its own.

A folder's name is bold. A name has a colour only when there is something to say about
it: grey for a hidden one (it starts with a dot), violet for one you have no permission
to change, green for a file that can be run, and orange for what is selected.

## Keys

| Key | What it does |
| --- | --- |
| Tab | The other pane |
| Arrows, PgUp, PgDn, Home, End | Move the cursor |
| Enter | Go into a folder or an archive; run a program; open any other file in its application |
| Ctrl+PgDn | Go into the file as an archive, whatever its name: a `.jar` or an `.epub` is a zip |
| Ctrl+PgUp | The parent folder |
| Backspace | The parent folder |
| Letters, digits | Look for a name by typing it: the cursor goes to the first name that begins with what was typed, or has it. Down and Up go to the next and the one before, Backspace takes a character back, Escape or any other key ends it |
| Insert, Space | Select (Insert moves on) |
| Ctrl+click | Put the row into the selection, or take it out |
| Shift+click, Shift with a cursor key | Select the rows from the one clicked last, or the one the cursor was on, to this one |
| Ctrl+A | Select all |
| Escape, a click under the last row | Select nothing |
| Ctrl+P | Permissions of what is marked, typed as digits: 644, 755. On a server by `SITE CHMOD` |
| Ctrl+R | Read the folder again |
| Ctrl+S | Compare the folder with the other pane's and bring that one up to date |
| Ctrl+H, the Hidden switch at the top right | Leave hidden entries (a name that begins with a dot) out of the lists, or show them again |
| Ctrl+L, a click on the path | Type the path of the folder to show; Enter goes there, Escape leaves it |
| F3 | View the file: text, raw characters or hex (1, 2, 3 switch) |
| F4 | Edit the file in an editor outside the app |
| F2 | On the question before a copy, a move or a deletion: do it in the background |
| Shift+F2 | Show the window of what runs in the background |
| F5 | Copy to the other pane |
| F6 | Move to the other pane |
| Shift+F4 | New file: asks for a name, makes the file and opens it in the editor. A file of that name that is there is opened as it is |
| Shift+F6 | Rename |
| F7 | New folder |
| Alt+F7 | Find files below the folder shown |
| F8, Delete | Move to the trash; with Shift, delete for good |
| Ctrl+F | Connect the pane to an FTP or SFTP server |
| Ctrl+C | Copy what is marked: its paths go to the clipboard |
| Ctrl+V | Paste into the folder shown what Ctrl+C took, or the files copied in Files |
| Right click, Menu key | The menu of what can be done with the row, the selection or the folder |
| Long right click | Show the file in Files |
| Ctrl+D | Disconnect |
| Ctrl+T | A new tab on the same folder |
| Ctrl+W | Close the tab |
| Ctrl+Tab, Ctrl+Shift+Tab | The next tab, the one before |

The question that comes before a copy, a move, a deletion or a synchronising has a
button that does it in the background, and F2 presses it. The job joins a queue that a
window of its own lists: one job runs at a time, each with a bar for how far it is, and
Cancel stops one. The panes stay free meanwhile; a job on a server logs in once more
for itself. Closing the window of the panes while jobs run leaves the queue's window up
until they are through, and closing both stops them.

Where a copy or a move finds files of the same names at the target, it asks first what
to do with them: overwrite them, overwrite only those that are older than the file that
comes, keep both (the new one as `name (2).txt`), skip them, or ask at each file. Asked
at a file, the answer can be given for all that follow. Folders of the same name are
merged. In the background there is nobody to ask at each file, so F2 on that question
asks once more, with the other four answers.

A copy or a move that fails half way, as when a server drops the line, offers to try
again, and a copy that stopped in the queue has a Retry button. Either goes on from
where it stopped: a file that is at the target with the size of the one that comes, and
not older than it, went over the first time and is not sent again.

Ctrl+S compares the active pane's folder with the other pane's, all the way down, and
says how many files are not there yet, how many are older or cut short there, and how
many are the same. Synchronise then copies only the first two kinds. It goes one way,
from the active pane to the other, and takes nothing away: a file that is newer at the
target, or only there, is left alone. To bring both up to date, do it from each side.
Hidden files are compared and copied too, whatever the Hidden switch says.

Alt+F7 looks for files below the active pane's folder: by a part of the name, by a
pattern with `*` and `?`, and, on the local disk, by text inside, whatever its case.
The list fills while the search runs. Tab goes from one field to the other, Up and
Down pick a hit, and Enter or a click goes to its folder with the cursor on it. On a
server only names are looked for.

## FTP

Ctrl+F asks for a server: `ftp.example.org`, `user@ftp.example.org`, with `:port`, or a
whole `ftp://` address. The logins of `~/.netrc` (or the file `$NETRC` names) are
listed to pick from, a card for each with its machine and user, and the login the
address leaves out is taken from there. A password
that nothing gives is asked for. Without any login the app logs in as `anonymous`.

The connection is encrypted with explicit TLS and the server's certificate is checked
against the certificate authorities of the system. A certificate that fails the check,
because it is self-signed, expired or issued for another name, is shown with the reason
and its SHA-256 fingerprint: once you trust it, the app connects encrypted and keeps the
fingerprint in `~/.config/general-commander/trusted-certificates`. It asks again only when
the server shows another certificate. A server with no TLS at all is logged in to without
encryption only after you agree, and a pane on such a connection says "not encrypted" in
its header.

F3, F4 and Enter on a remote file work on a copy in `~/.cache/general-commander`, which
is removed when the app ends. A file opened with F4 is uploaded each time the editor
saves it.

## The menu

A right click opens a menu with what fits the row: a folder is opened, a program run, an
archive gone into or extracted (beside itself or into the other pane; into a folder of
its name, unless it has one thing at its top), a file viewed and edited. On several
selected rows it offers what works for all of them, and beside the rows what works for
the folder: paste, new folder, new file. Arrows and Enter work in it, Escape closes it.

Copy puts the paths on the clipboard as text, which is all this app's clipboard holds.
Files copied in Files can be pasted here; what is copied here cannot be pasted in
Files, which takes only its own format.

The menu of Files itself cannot be opened by another program. A long right click, or
"Show in Files", opens Files with the file marked, where its menu is one click away.

## Archives

Enter on an archive goes into it as into a folder: a `.zip`, or a `.tar` with nothing,
gzip, bzip2, xz or zstd around it (`.tar.gz`, `.tgz`, `.tar.bz2`, `.tar.xz`, `.tar.zst`
and their short forms). The row `..` at its top leads back out. What is in it is viewed
with F3 and copied out with F5 like any other file. Ctrl+PgDn goes into a file as an
archive whatever it is called; what the file is, its content tells.

Files are copied and moved into an archive with F5 and F6, and F7, F8, Shift+F6 and
Shift+F4 work in it as in a folder. The archive is then written anew beside the old one
and put in its place, once for all a copy or a delete did, so the archive on the disk is
whole at every moment. What it already held goes over as it is, without being
compressed again; a tar stays compressed the way it was. A file that comes in waits in
the app's cache until then, so a copy into an archive needs that much room twice. Times
and permission bits go in with the files and come out with them, without the bits above
the nine. Some archives can only be read: a tar with zstd around it, a tar with sparse
files in it, a copy of an archive, and an archive with members the app does not show
(devices, members with `..` in their paths, two members of one name), as writing it
anew would lose them. An archive that another program changed while
the app held changes for it is left as that program wrote it, and the app says so.

An archive on a server, or one inside another archive, is looked into as a copy of it.

Nothing in an archive is trusted. A member whose path has `..` in it is left out, so
none can name a place outside the archive; so is a member below a link. A link comes out
as a link. Enter on a program in an archive does not run it, as on a server. The first
file read from a compressed tar unpacks the tar into the app's cache, where it stays
until the archive is left: a compressed tar can only be read from its start.

## SFTP

An address that starts with `sftp://`, as `sftp://user@host` or
`sftp://host:2222/srv/www`, goes over SSH. Without a user in the address the one of
`~/.netrc` for that machine is taken, or else your own name.

The server is told by its host key. A key that your `~/.ssh/known_hosts` lists for the
server passes. Any other is shown with its fingerprint, written as `ssh-keygen -l`
writes it, and nothing is sent to the server, your name included, before you accept
it. An accepted key is kept in `~/.config/general-commander/trusted-host-keys`; your
`known_hosts` is only read. The app asks again when the server shows another key, and
says so when `known_hosts` lists the server with a different one.

The login tries the password of `~/.netrc` where there is one, then the first few keys
of the SSH agent, then `id_ed25519`, `id_ecdsa` and `id_rsa` in `~/.ssh` where they
have no passphrase (one with a passphrase belongs in the agent). When none of them gets
in and the server takes passwords, you are asked for one. Keys are never read from
`.netrc`.

## Installing

From the hwnhub Flatpak channel:

```bash
flatpak install --user https://hawwwran.github.io/hwnhub/com.hawwwran.generalcommander.flatpakref
```

`flatpak update` and GNOME Software bring new versions.

A Flatpak runs in a sandbox, and a file manager has to reach out of it. The app sees
the files of the system where they are, with two exceptions: `/usr` and `/etc` are
those of the Flatpak runtime, and the system's own are under `/run/host/usr` and
`/run/host/etc`. What Enter runs, the editor of F4 and the trash are the desktop's:
they are started outside the sandbox, which the permission to talk to
`org.freedesktop.Flatpak` allows. The settings file is then
`~/.var/app/com.hawwwran.generalcommander/config/general-commander/config`.

## Settings

`~/.config/general-commander/config`, lines of `key = value`:

```text
# The editor F4 starts, with the file as its last argument.
editor = code --wait
```

Without it F4 uses `$VISUAL`, then the application the desktop opens plain text with.

## Building

```bash
cargo build --release
```

The toolchain is pinned in `rust-toolchain.toml`. SFTP is libssh2, a C library: where
the system has no `libssh2` to link, the copy that comes with the crate is built, which
needs a C compiler and the headers of OpenSSL (`libssl-dev`). `gio` and `xdg-mime` are
used at run time for the trash and for opening files.

`data/install-local.sh` puts the app into the desktop's launcher for your user, with
its icon; `--remove` takes it out again. The desktop finds a window's icon through that
entry, so without it the window has none. The icon is drawn in
`data/icons/com.hawwwran.generalcommander.svg`; the two PNG files beside it are that
drawing rendered with `rsvg-convert` at 512 and 128 pixels.

`cargo dev` runs a build with Tasket's widget picker, which needs the `hwnhub` registry
set up in `.cargo/config.toml`.

`scripts/build-flatpak` builds the Flatpak into `target/flatpak/repo`: without network,
from the crates of `Cargo.lock`, with the runtime and the compiler at the versions
`com.hawwwran.generalcommander.yaml` pins. `--dev` builds the dev release, which holds
the picker. `.project-manager/release` is the release itself, run by Project Manager: it
publishes both builds to the hwnhub channel, the dev one to hwnhub-dev.

Dependencies are pinned and no release younger than 14 days is taken:
`scripts/check-dependency-age --check-yanked` checks the lock file.

## Licence

AGPL-3.0-only, see [LICENSE](LICENSE).
