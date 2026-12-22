#!/usr/bin/env bash
# Puts General Commander in the desktop's launcher, with its icon:
#
#   cargo install --locked --path .    # or: cargo build --release
#   data/install-local.sh              # data/install-local.sh --remove takes it out
#
# The desktop finds the icon of a window by the entry named after the app's id, so a
# build run from the repository (cargo dev) gets the icon from the same entry.
set -euo pipefail

id=com.hawwwran.generalcommander
here=$(dirname "$(readlink -f "$0")")
share=${XDG_DATA_HOME:-$HOME/.local/share}
entry=$share/applications/$id.desktop
icon=$share/icons/hicolor/512x512/apps/$id.png

if [[ $# -gt 1 || ( $# -eq 1 && $1 != --remove ) ]]; then
    echo "usage: $0 [--remove]" >&2
    exit 2
fi

if [[ ${1:-} == --remove ]]; then
    rm -f "$entry" "$icon"
else
    # By its full path: the session's PATH may lack ~/.cargo/bin. Without an installed
    # one, the release build of this checkout.
    built=$here/../target/release/general-commander
    if app=$(command -v general-commander); then
        :
    elif [[ -x $built ]]; then
        app=$(readlink -f "$built")
    else
        echo "general-commander is neither on PATH nor built; see the top of $0" >&2
        exit 1
    fi
    # Written into the entry as it is, which other characters would need quoting for.
    if [[ ! $app =~ ^[A-Za-z0-9/._+-]+$ ]]; then
        echo "$app holds characters this script does not quote for a desktop entry" >&2
        exit 1
    fi
    mkdir -p "$(dirname "$entry")" "$(dirname "$icon")"
    sed "s|^Exec=general-commander\$|Exec=$app|" "$here/$id.desktop" >"$entry"
    cp "$here/icons/$id.png" "$icon"
fi
update-desktop-database "$share/applications" 2>/dev/null || true
