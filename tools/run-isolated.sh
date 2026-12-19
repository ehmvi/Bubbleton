#!/usr/bin/env bash
# Runs the built program (target/debug/bubbleton) away from your desktop, then runs a driver
# script against it, then stops it with SIGTERM. Needs Xvfb; a driver usually wants xdotool
# and ImageMagick:
#
#   nix shell nixpkgs#xorg.xvfb nixpkgs#imagemagick nixpkgs#xdotool -c \
#     tools/run-isolated.sh <rundir> <display> <driver.sh>
#
# Isolation: private X server <display> (1280x800x24; the app window is 1100x760 at 0,0),
# HOME=<rundir>/home (created if missing; put a session.json in
# <rundir>/home/.config/Bubbleton/ beforehand to start from a given session), private
# XDG_RUNTIME_DIR, no session bus (so no tray icon), software GL, and no audio server
# (PIPEWIRE_REMOTE points nowhere), unless AUDIO_ENV is set (see below).
#
# The driver script runs with DISPLAY set and R=<rundir>, e.g.
#   xdotool mousemove 25 12; sleep 0.3; xdotool click 1; sleep 0.8
#   import -window root -crop 1100x760+0+0 +repage $R/menu.png
# Give xdotool separate "mousemove" and "click" steps with a short sleep between them.
# There is no window manager, so a click does not give keyboard focus: before any
# "xdotool key", run:  xdotool windowfocus "$(xdotool search --name '^Bubbleton$')"
#
# Optional environment:
#   BIN         the program to run (default: target/debug/bubbleton, or under CARGO_TARGET_DIR)
#   LIBS        LD_LIBRARY_PATH for the app (default: the one of the Nix dev shell)
#   EXTRA_ENV   extra "NAME=value" words for the app's environment
#   AUDIO_ENV   replaces the "no audio server" settings, e.g. "PIPEWIRE_REMOTE=/path/to/socket"
#   START_WAIT  seconds to wait after starting the app (default 6)
# App output goes to <rundir>/out.log. Prints the app's exit code at the end.
R=$1; D=$2; SCRIPT=$3
ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN=${BIN:-${CARGO_TARGET_DIR:-$ROOT/target}/debug/bubbleton}
mkdir -p "$R/home" "$R/rt"; chmod 700 "$R/rt"
# The run-time libraries the program loads by name (libjack, GL, X11): the dev shell's list.
LLP=${LIBS:-$(cd "$ROOT" && nix develop path:. -c printenv LD_LIBRARY_PATH 2>/dev/null)}
Xvfb "$D" -screen 0 1280x800x24 -nolisten tcp >/dev/null 2>&1 &
XP=$!
sleep 1
# shellcheck disable=SC2086
env -i PATH="$PATH" HOME="$R/home" XDG_RUNTIME_DIR="$R/rt" DISPLAY="$D" LIBGL_ALWAYS_SOFTWARE=1 \
  DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent LD_LIBRARY_PATH="$LLP" \
  BUBBLETON_INSTANCE="test${D#:}" ${AUDIO_ENV:-PIPEWIRE_REMOTE=bubbleton-none} $EXTRA_ENV \
  nice -n 19 "$BIN" >"$R/out.log" 2>&1 &
AP=$!
sleep "${START_WAIT:-6}"
export DISPLAY=$D R AP
unset WAYLAND_DISPLAY
bash "$SCRIPT"
kill -TERM $AP 2>/dev/null
for _ in $(seq 40); do kill -0 $AP 2>/dev/null || break; sleep 0.25; done
if kill -0 $AP 2>/dev/null; then echo "app did not stop on SIGTERM"; kill -9 $AP; fi
wait $AP 2>/dev/null; echo "app exit code $?"
kill $XP 2>/dev/null
