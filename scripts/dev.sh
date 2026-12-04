#!/bin/sh
# Builds Crow Bot and opens the client on your own daemon and data, in one
# command. A daemon of an older build is stopped first, so the window always
# talks to the daemon just built; one already running this build is kept, so
# its turns go on.
#
# When the systemd user unit of scripts/desktop-files.sh starts this build, the
# script restarts the unit and the client attaches to it. Otherwise it stops the
# unit and the client starts the daemon itself, detached. Windows of an older
# build of this client on the default daemon are closed. For a daemon apart
# from your data, use scripts/sandbox.zsh.
#
#   scripts/dev.sh                      debug build
#   scripts/dev.sh --release            release build
#   scripts/dev.sh [--release] <args>   the arguments go to the client

set -eu

profile=debug
release=
if [ "${1:-}" = --release ]; then
  profile=release
  release=--release
  shift
fi

repo=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
# Both workspaces build into one folder, so the client and the daemon sit side by side.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo/target}"
target=$(CDPATH='' cd -- "$CARGO_TARGET_DIR" 2>/dev/null && pwd || printf '%s' "$CARGO_TARGET_DIR")
daemon=$target/$profile/crowbotd
client=$target/$profile/crowbot

(
  cd "$repo"
  cargo build $release -p crowbotd
  cargo build $release --manifest-path crates/crowbot-desktop/Cargo.toml
)

absolute_or() {
  case ${1:-} in
    /*) printf '%s' "$1" ;;
    *) printf '%s' "$2" ;;
  esac
}
if [ "$(uname -s)" = Linux ]; then
  data=$(absolute_or "${XDG_DATA_HOME:-}" "$HOME/.local/share")/crowbot
else
  data=$HOME/.crowbot
fi
owner_file=$data/crowbot.db.owner
unit_name=crowbotd.service
unit=$(absolute_or "${XDG_CONFIG_HOME:-}" "$HOME/.config")/systemd/user/$unit_name

say() {
  echo "dev.sh: $*" >&2
}

# The program a process runs. On Linux a program that a build replaced reads
# "<path> (deleted)", so it never equals the path of the new build.
program_of() {
  if [ -e "/proc/$1/exe" ]; then
    readlink "/proc/$1/exe" 2>/dev/null || true
  else
    ps -p "$1" -o comm= 2>/dev/null || true
  fi
}

arguments_of() {
  if [ -r "/proc/$1/cmdline" ]; then
    tr '\0' '\n' <"/proc/$1/cmdline" 2>/dev/null | tail -n +2
  else
    ps -p "$1" -o args= 2>/dev/null | tr ' ' '\n' | tail -n +2
  fi
}

# Sends SIGTERM, then SIGKILL when the process outlives the daemon's own
# 5-second stop.
stop_process() {
  kill "$1" 2>/dev/null || return 0
  tries=0
  while kill -0 "$1" 2>/dev/null; do
    if [ "$tries" -ge 50 ]; then
      kill -9 "$1" 2>/dev/null || true
      break
    fi
    sleep 0.2
    tries=$((tries + 1))
  done
}

user_systemd() {
  command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1
}

# Whether the unit is installed and starts this build's daemon.
unit_runs_this_build() {
  [ -f "$unit" ] && user_systemd || return 1
  exec_start=$(sed -n 's/^ExecStart=//p' "$unit" | head -n 1)
  exec_start=${exec_start#\"}
  exec_start=${exec_start%\"}
  [ "$exec_start" = "$daemon" ]
}

unit_pid() {
  if [ -f "$unit" ] && user_systemd; then
    systemctl --user show -p MainPID --value "$unit_name" 2>/dev/null || echo 0
  else
    echo 0
  fi
}

# Windows of an older build, or of the other profile, of this client on the
# default daemon: the new window replaces them.
for pid in $(pgrep -x crowbot 2>/dev/null || true); do
  program=$(program_of "$pid")
  case $program in
    "$target"/debug/crowbot* | "$target"/release/crowbot*) ;;
    *) continue ;;
  esac
  [ "$program" = "$client" ] && continue
  arguments_of "$pid" | grep -qx -- --endpoint && continue
  say "closing the window of an older build ($pid)"
  stop_process "$pid"
done

# The daemon that holds the default database, read from <db>.owner. A process
# that is not a crowbotd on the default database means the file is stale.
running=
if [ -f "$owner_file" ]; then
  pid=$(sed -n 's/.*"pid":\([0-9][0-9]*\).*/\1/p' "$owner_file")
  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    case $(program_of "$pid") in
      */crowbotd | */crowbotd" (deleted)" | crowbotd)
        if ! arguments_of "$pid" | grep -qxE -- '--db|--guard-agent|--mcp-bridge'; then
          running=$pid
        fi
        ;;
    esac
  fi
fi

if unit_runs_this_build; then
  if [ -n "$running" ] && [ "$(program_of "$running")" != "$daemon" ]; then
    if [ "$running" = "$(unit_pid)" ]; then
      say "restarting the unit on the new build (its running turns stop)"
      systemctl --user restart "$unit_name"
    else
      say "stopping the daemon of an older build ($running; its running turns stop)"
      stop_process "$running"
    fi
  fi
  # With no daemon argument, the client starts the unit when none listens.
  exec "$client" "$@"
fi

if [ -n "$running" ] && [ "$(program_of "$running")" != "$daemon" ]; then
  if [ "$running" = "$(unit_pid)" ]; then
    say "stopping the unit, which starts another build (it starts again at login)"
    systemctl --user stop "$unit_name"
  else
    say "stopping the daemon of an older build ($running; its running turns stop)"
    stop_process "$running"
  fi
fi
exec "$client" --daemon "$daemon" "$@"
