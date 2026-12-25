#!/usr/bin/env bash
# A private PipeWire server for audio tests of Bubbleton: its own socket in <dir>, null devices only
# (no ALSA, no Bluetooth, no session manager, no pulse). Nothing it carries reaches a real device,
# and the user's own server never sees its clients.
#
#   tools/private-pipewire.sh start <dir>   start it (dir is created; prints the env to use)
#   tools/private-pipewire.sh env <dir>     print the env to use (eval "$(... env <dir>)")
#   tools/private-pipewire.sh stop <dir>    stop it
#   tools/private-pipewire.sh tool <dir> pw-cli ls Node   run a pw-* tool against it
#
# Nodes (JACK client names as pipewire-jack shows them; all null nodes, node.physical = true):
#   "Test Sink"     stereo null sink, the graph driver: playback_FL/FR (physical), monitor_FL/FR
#   "Test Sink 2"   the same, not a driver (an "Audio To" device for strips)
#   "Test Source", "Test Source 2"  null sinks with class Audio/Source: playback_FL/FR take the
#                   signal, monitor_FL/FR give it out. Monitor ports are never flagged physical,
#                   so they serve as strip "Audio From" devices, not as the main input device.
#   A real capture device (physical output ports) cannot be made from null nodes; the tests'
#   JACK client registers physical ports itself (tests/audio_server.rs, "Probe").
# Rate 48000, quantum 256 by default (PW_RATE / PW_QUANTUM override). The "settings" metadata
# (clock.force-quantum, clock.force-rate) is the core's own: `tool <dir> pw-metadata -n settings`.
#
# The env sets XDG_RUNTIME_DIR=<dir>/rt and PIPEWIRE_REMOTE=<that dir>/pipewire-0 (an absolute
# socket path, which libpipewire accepts); a socket path must fit in 108 bytes, so a long <dir>
# gets its socket folder under ${TMPDIR:-/tmp}/bubbleton-pwrt-<hash> instead. `stop` removes it.
# PipeWire comes from the flake's nixpkgs (the build pipewire.jack is taken from), so client
# and server match. PW=<pipewire store path> skips that lookup.
#
# PW_SESSION=1 (at start) also runs WirePlumber and pipewire-pulse, as a desktop does, for the
# "programs" tests: WirePlumber with every hardware monitor off (no ALSA, Bluetooth, camera),
# its config, state and data under <dir>/xdg; pipewire-pulse on <rt>/pulse/native. The server
# then leaves the "default" metadata to WirePlumber. WP=<wireplumber store path> skips its lookup.
#   tools/private-pipewire.sh wp-stop <dir> / wp-start <dir>   stop or start WirePlumber alone
set -u
CMD=${1:-}; DIR=${2:-}
[ -n "$CMD" ] && [ -n "$DIR" ] || { sed -n '2,33p' "$0"; exit 2; }
ROOT=$(cd "$(dirname "$0")/.." && pwd)
# Prints the store path of a package from the nixpkgs revision the flake pins. Nix copies a path:
# flake into its store whole, so give it the lock file alone and not the checkout with target/.
pinned() {
  local flake; flake=$(mktemp -d)
  cp "$ROOT/flake.nix" "$ROOT/flake.lock" "$flake/"
  nix build --no-link --print-out-paths --inputs-from "path:$flake" "nixpkgs#$1^out" | head -1
  rm -rf "$flake"
}
PW=${PW:-}
[ -x "$PW/bin/pipewire" ] || PW=$(pinned pipewire)
DIR=$(realpath -m "$DIR")
RT=$DIR/rt
# A Unix socket path must fit in 108 bytes; long scratchpad paths do not, so the socket folder
# then goes under the temporary folder (named after DIR, so two instances never meet).
if [ ${#RT} -gt 90 ]; then
  RT=${TMPDIR:-/tmp}/bubbleton-pwrt-$(printf %s "$DIR" | md5sum | cut -c1-8)
fi

envs() {
  echo "export XDG_RUNTIME_DIR=$RT"
  echo "export PIPEWIRE_REMOTE=$RT/pipewire-0"
  echo "export PW_BIN=$PW/bin"
  if [ -f "$DIR/session" ]; then
    echo "export PW=$PW WP=$(cat "$DIR/session") PW_DIR=$DIR"
    echo "export PATH=$PW/bin:\$PATH"
    echo "export PULSE_SERVER=unix:$RT/pulse/native"
    echo "export WP_BIN=$(cat "$DIR/session")/bin"
  fi
}

wp_path() {
  [ -x "${WP:-}/bin/wireplumber" ] || WP=$(pinned wireplumber)
  echo "$WP"
}

# The session daemons see only <dir>: no D-Bus, no user config or state.
session_env=(env -i PATH="$PATH" HOME="$DIR" XDG_RUNTIME_DIR="$RT" PIPEWIRE_REMOTE="$RT/pipewire-0"
  XDG_CONFIG_HOME="$DIR/xdg/config" XDG_STATE_HOME="$DIR/xdg/state" XDG_DATA_HOME="$DIR/xdg/data"
  XDG_CACHE_HOME="$DIR/xdg/cache" DISABLE_RTKIT=1)

wp_start() {
  "${session_env[@]}" setsid "$(cat "$DIR/session")/bin/wireplumber" >"$DIR/wp.log" 2>&1 </dev/null &
  echo $! >"$DIR/wp.pid"
}

stop_pid() { # pidfile
  [ -f "$1" ] || return 0
  local P; P=$(cat "$1"); kill "$P" 2>/dev/null
  for _ in $(seq 30); do kill -0 "$P" 2>/dev/null || break; sleep 0.1; done
  kill -9 "$P" 2>/dev/null; rm -f "$1"
}

null_node() { # name class positions driver priority monitor
  cat <<N
    { factory = adapter
      args = {
        factory.name     = support.null-audio-sink
        node.name        = "$1"
        node.description = "$1"
        media.class      = "$2"
        audio.position   = [ $3 ]
        node.driver      = $4
        priority.driver  = ${5:-0}
        node.physical    = true
        node.terminal    = true
        monitor.channel-volumes = false
        adapter.auto-port-config = { mode = dsp monitor = ${6:-false} control = false position = preserve }
      }
    }
N
}

case $CMD in
start)
  if [ -f "$DIR/pw.pid" ] && kill -0 "$(cat "$DIR/pw.pid")" 2>/dev/null; then
    echo "already running (pid $(cat "$DIR/pw.pid"))" >&2; envs; exit 0
  fi
  mkdir -p "$RT" "$DIR/conf"; chmod 700 "$RT"
  cat >"$DIR/conf/pipewire.conf" <<C
context.properties = {
    core.daemon = true
    core.name   = pipewire-0
    default.clock.rate          = ${PW_RATE:-48000}
    default.clock.allowed-rates = [ 44100 48000 96000 ]
    default.clock.quantum       = ${PW_QUANTUM:-256}
    default.clock.min-quantum   = 16
    default.clock.max-quantum   = 8192
    settings.check-quantum      = true
    settings.check-rate         = true
    log.level = 2
}
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    audio.adapt     = audioconvert/libspa-audioconvert
    support.*       = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-profiler }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-access }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-link-factory }
]
context.objects = [
$([ "${PW_SESSION:-}" = 1 ] || echo '    { factory = metadata args = { metadata.name = default } }')
$(null_node "Test Sink" Audio/Sink "FL FR" true 2000 true)
$(null_node "Test Source" Audio/Source "FL FR" false 0 true)
$(null_node "Test Source 2" Audio/Source "FL FR" false 0 true)
$(null_node "Test Sink 2" Audio/Sink "FL FR" false 0 true)
]
C
  # env -i: nothing of the caller's session (its XDG_RUNTIME_DIR, PIPEWIRE_*) leaks in.
  env -i PATH="$PATH" HOME="$DIR" XDG_RUNTIME_DIR="$RT" PIPEWIRE_CONFIG_DIR="$DIR/conf" \
    PIPEWIRE_CONFIG_NAME=pipewire.conf DISABLE_RTKIT=1 \
    setsid "$PW/bin/pipewire" >"$DIR/pw.log" 2>&1 </dev/null &
  echo $! >"$DIR/pw.pid"
  for _ in $(seq 50); do [ -S "$RT/pipewire-0" ] && break; sleep 0.1; done
  [ -S "$RT/pipewire-0" ] || { echo "pipewire did not start; see $DIR/pw.log" >&2; cat "$DIR/pw.log" >&2; exit 1; }
  rm -f "$DIR/session"
  if [ "${PW_SESSION:-}" = 1 ]; then
    wp_path >"$DIR/session"
    mkdir -p "$DIR/xdg/config/wireplumber/wireplumber.conf.d" "$DIR/xdg/state" "$DIR/xdg/data" "$DIR/xdg/cache" "$DIR/pulse"
    cat >"$DIR/xdg/config/wireplumber/wireplumber.conf.d/90-private.conf" <<W
wireplumber.profiles = {
  main = {
    hardware.audio = disabled
    hardware.bluetooth = disabled
    hardware.video-capture = disabled
    support.reserve-device = disabled
    support.portal-permissionstore = disabled
    script.client.access-portal = disabled
    support.logind = disabled
  }
}
W
    install -m 644 "$PW/share/pipewire/pipewire-pulse.conf" "$DIR/pulse/pipewire-pulse.conf"
    wp_start
    "${session_env[@]}" PIPEWIRE_CONFIG_DIR="$DIR/pulse" setsid "$PW/bin/pipewire-pulse" >"$DIR/pulse.log" 2>&1 </dev/null &
    echo $! >"$DIR/pulse.pid"
    # Ready once WirePlumber has picked the default sink and the pulse socket answers.
    for _ in $(seq 100); do
      [ -S "$RT/pulse/native" ] && "${session_env[@]}" "$PW/bin/pw-metadata" -n default 2>/dev/null | grep -q default.audio.sink && break
      sleep 0.1
    done
  fi
  envs
  ;;
env) envs ;;
wp-stop) stop_pid "$DIR/wp.pid" ;;
wp-start) [ -f "$DIR/session" ] && wp_start ;;
tool)
  shift 2
  T=$1; shift
  B=$PW/bin; [ -x "$B/$T" ] || B=$(cat "$DIR/session" 2>/dev/null)/bin
  env -i PATH="$PATH" HOME="$DIR" XDG_RUNTIME_DIR="$RT" PIPEWIRE_REMOTE="$RT/pipewire-0" "$B/$T" "$@"
  ;;
stop)
  stop_pid "$DIR/wp.pid"; stop_pid "$DIR/pulse.pid"; stop_pid "$DIR/pw.pid"
  rm -f "$DIR/session"
  rm -rf "$RT"
  ;;
*) echo "unknown command $CMD" >&2; exit 2 ;;
esac
