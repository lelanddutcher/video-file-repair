# shellcheck shell=bash
# Shared helpers for scripts/release-local.sh and scripts/check-local.sh. Sourced, not run.
# See docs/dev/releasing.md.
#
# Environment:
#   FOOTAGEFIX_WIN_HOST      ssh destination of the Windows build host (for example an alias
#                            from your ssh config). Needed only for the Windows steps.
#   FOOTAGEFIX_WIN_SSH_OPTS  extra ssh/scp options, split on spaces (for example
#                            "-F $HOME/.ssh/build/config").
#   FOOTAGEFIX_WIN_WORK      work folder on the Windows host, relative to the ssh user's home
#                            (default: footagefix-build).
#   FOOTAGEFIX_GATE_CMD      optional shell command. It exits 0 while heavy work may run and
#                            non-zero while the machine is needed for something else (for
#                            example a CI gate on a shared Mac). While it fails, the build
#                            pauses its local processes (SIGSTOP) and resumes them after.
#   FOOTAGEFIX_GATE_POLL     seconds between gate checks (default 60).

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WIN_WORK="${FOOTAGEFIX_WIN_WORK:-footagefix-build}"
# shellcheck disable=SC2206  # split on spaces on purpose
SSH_OPTS=(-o BatchMode=yes -o ConnectTimeout=20 -o LogLevel=ERROR ${FOOTAGEFIX_WIN_SSH_OPTS:-})

step() { printf '\n== %s\n' "$*"; }
die() { echo "error: $*" >&2; exit 1; }
need() { for c in "$@"; do command -v "$c" >/dev/null || die "$c is not installed"; done; }

# Run heavy work at background priority on a shared Mac. Children inherit the policy.
# Call as: be_background "$0" "$@"
be_background() {
  if [ -z "${FOOTAGEFIX_BACKGROUND:-}" ] && command -v taskpolicy >/dev/null; then
    export FOOTAGEFIX_BACKGROUND=1
    exec taskpolicy -b "$@"
  fi
}

# Timings: `timed <label> <log|-> <command…>` runs the command in a subshell with `set -e`,
# records how long it took, and stops the script if it failed. Do not call it after `if`, `||`
# or `&&`: bash ignores `set -e` in such a context, even inside functions and subshells.
[ -n "${FOOTAGEFIX_LIB_ONLY:-}" ] || TIMINGS_FILE="$(mktemp -t footagefix-timings)"
timed() {
  local label="$1" log="$2" t0 rc; shift 2
  t0=$(date +%s)
  set +e
  if [ "$log" = - ]; then (set -e; "$@"); else (set -e; "$@") >"$log" 2>&1; fi
  rc=$?
  set -e
  printf '%-34s %6ss %s\n' "$label" "$(( $(date +%s) - t0 ))" "$([ $rc = 0 ] && echo ok || echo "FAILED ($rc)")" >>"$TIMINGS_FILE"
  if [ $rc != 0 ]; then
    [ "$log" = - ] || tail -40 "$log" >&2
    die "$label failed (exit $rc)$([ "$log" = - ] || echo "; log: $log")"
  fi
}
print_timings() { step "Timings"; cat "$TIMINGS_FILE"; }

# ---- CI gate -------------------------------------------------------------------------------
gate_open() { [ -z "${FOOTAGEFIX_GATE_CMD:-}" ] || sh -c "$FOOTAGEFIX_GATE_CMD" >/dev/null 2>&1; }

# Wait at a step boundary until the gate is open.
gate_wait() {
  [ -n "${FOOTAGEFIX_GATE_CMD:-}" ] || return 0
  local said=0
  until gate_open; do
    [ $said = 1 ] || { echo "gate closed: waiting before the next step ($(date '+%H:%M'))"; said=1; }
    sleep "${FOOTAGEFIX_GATE_POLL:-60}"
  done
  [ $said = 0 ] || echo "gate open: continuing ($(date '+%H:%M'))"
}

# All descendants of a pid, deepest last. ssh, scp and hdiutil are left alone: pausing them
# only stalls a remote build or risks a half-mounted disk image.
descendants() {
  local p c
  for c in $(pgrep -P "$1" 2>/dev/null); do
    case "$(ps -o comm= -p "$c" 2>/dev/null)" in
      *ssh | *scp | *hdiutil) ;;
      *) echo "$c" ;;
    esac
    descendants "$c"
  done
}

# A background watcher that pauses the build's processes while the gate is closed. It runs as
# its own bash process, so its $$ tells it which processes are its own.
gate_loop() {
  local main="$1" paused=0 mine pids p
  while kill -0 "$main" 2>/dev/null; do
    if gate_open; then
      if [ $paused = 1 ]; then
        # shellcheck disable=SC2046
        kill -CONT $(descendants "$main") 2>/dev/null || true
        echo "[gate] open again, resumed ($(date '+%H:%M'))" >&2
        paused=0
      fi
    else
      mine=" $$ $(descendants $$ | tr '\n' ' ') "
      pids=""
      for p in $(descendants "$main"); do case "$mine" in *" $p "*) ;; *) pids="$pids $p" ;; esac; done
      # shellcheck disable=SC2086
      [ -z "$pids" ] || kill -STOP $pids 2>/dev/null || true
      [ $paused = 1 ] || echo "[gate] closed, paused the build ($(date '+%H:%M'))" >&2
      paused=1
    fi
    sleep "${FOOTAGEFIX_GATE_POLL:-60}"
  done
}
GATE_WATCHER=""
start_gate_watcher() {
  [ -n "${FOOTAGEFIX_GATE_CMD:-}" ] || return 0
  bash -c 'FOOTAGEFIX_LIB_ONLY=1 . "$1"; gate_loop "$2"' _ "$ROOT/scripts/lib-local.sh" $$ &
  GATE_WATCHER=$!
}
stop_gate_watcher() {
  [ -n "$GATE_WATCHER" ] || return 0
  { kill "$GATE_WATCHER" && wait "$GATE_WATCHER"; } 2>/dev/null || true
  # shellcheck disable=SC2046
  kill -CONT $(descendants $$) 2>/dev/null || true
  GATE_WATCHER=""
}

# ---- The web page --------------------------------------------------------------------------
# Builds the Rust interface (app/ui) to WebAssembly with Trunk, into app/dist.
build_web() {
  need trunk
  rustup target list --installed | grep -q '^wasm32-unknown-unknown$' ||
    die "the wasm32-unknown-unknown target is missing: rustup target add wasm32-unknown-unknown"
  (cd "$ROOT/app/ui" && trunk build --release)
}

# ---- Windows host --------------------------------------------------------------------------
win_host() { echo "${FOOTAGEFIX_WIN_HOST:?set FOOTAGEFIX_WIN_HOST to the ssh destination of the Windows build host}"; }
win_ssh() { ssh "${SSH_OPTS[@]}" "$(win_host)" "$@"; }
win_ps() { win_ssh "powershell -NoProfile -ExecutionPolicy Bypass -Command \"$*\""; }
win_put() { scp -q "${SSH_OPTS[@]}" "$@"; }

# Upload a git archive of HEAD and windows-build.ps1 to <WIN_WORK>\in on the Windows host.
win_upload_source() {
  local tmp; tmp="$(mktemp -d -t footagefix-win)"
  git -C "$ROOT" archive --format=tar -o "$tmp/src.tar" HEAD
  # The built page (Trunk, WebAssembly) goes along: the Windows host has no Trunk.
  [ -f "$ROOT/app/dist/index.html" ] || die "app/dist is not built; run build_web first"
  tar -rf "$tmp/src.tar" -C "$ROOT" app/dist
  win_ps "New-Item -ItemType Directory -Force -Path '$WIN_WORK\\in' | Out-Null; Remove-Item -Force '$WIN_WORK\\in\\*' -ErrorAction SilentlyContinue" >/dev/null
  win_put "$tmp/src.tar" "$ROOT/scripts/windows-build.ps1" "$(win_host):$WIN_WORK/in/"
  rm -rf "$tmp"
}

# Run windows-build.ps1 on the Windows host with the given arguments.
win_run() {
  win_ssh "powershell -NoProfile -ExecutionPolicy Bypass -File $WIN_WORK\\in\\windows-build.ps1 -Work $WIN_WORK -Archive $WIN_WORK\\in\\src.tar $*"
}
