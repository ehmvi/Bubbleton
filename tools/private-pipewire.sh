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
set -u
CMD=${1:-}; DIR=${2:-}
[ -n "$CMD" ] && [ -n "$DIR" ] || { sed -n '2,28p' "$0"; exit 2; }
ROOT=$(cd "$(dirname "$0")/.." && pwd)
PW=${PW:-}
[ -x "$PW/bin/pipewire" ] || PW=$(nix build --no-link --print-out-paths --inputs-from "path:$ROOT" "nixpkgs#pipewire^out" | head -1)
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
    { factory = metadata args = { metadata.name = default } }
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
  envs
  ;;
env) envs ;;
tool)
  shift 2
  T=$1; shift
  env -i PATH="$PATH" HOME="$DIR" XDG_RUNTIME_DIR="$RT" PIPEWIRE_REMOTE="$RT/pipewire-0" "$PW/bin/$T" "$@"
  ;;
stop)
  if [ -f "$DIR/pw.pid" ]; then
    P=$(cat "$DIR/pw.pid"); kill "$P" 2>/dev/null
    for _ in $(seq 30); do kill -0 "$P" 2>/dev/null || break; sleep 0.1; done
    kill -9 "$P" 2>/dev/null; rm -f "$DIR/pw.pid"
  fi
  rm -rf "$RT"
  ;;
*) echo "unknown command $CMD" >&2; exit 2 ;;
esac
