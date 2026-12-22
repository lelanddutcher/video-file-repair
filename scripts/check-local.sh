#!/bin/bash
# The checks a pull request must pass, run on a local machine. GitHub runs the same checks on
# every pull request (.github/workflows/ci.yml); see docs/dev/releasing.md.
#
# Usage: scripts/check-local.sh [--windows]
#
#   (no option)  On this machine: the Rust interface (app/ui: fmt, clippy for WebAssembly,
#                its tests, `trunk build --release` into app/dist), then `cargo fmt --all
#                --check`, `cargo clippy --workspace --all-targets -- -D warnings` and
#                `cargo test --workspace`.
#   --windows    Also run `cargo test --workspace` on the Windows build host, from a
#                `git archive` of HEAD (so commit first). Needs FOOTAGEFIX_WIN_HOST; see
#                scripts/lib-local.sh.
#
# Tests that need real recordings stay skipped unless their environment variables are set
# (AGENTS.md, "Test media"). The run is at background priority (taskpolicy -b) and honours
# FOOTAGEFIX_GATE_CMD.
set -euo pipefail

# shellcheck source=scripts/lib-local.sh
. "$(cd "$(dirname "$0")" && pwd)/lib-local.sh"
be_background "$0" "$@"

WINDOWS=0
for a in "$@"; do
  case "$a" in
    --windows) WINDOWS=1 ;;
    -h | --help) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown option $a (see --help)" ;;
  esac
done
cd "$ROOT"
need cargo trunk
trap 'stop_gate_watcher; print_timings' EXIT

if [ $WINDOWS = 1 ]; then
  # The Windows host gets the built page with the source.
  gate_wait
  step "trunk build (for the Windows archive)"
  timed "web page (trunk build)" - build_web
  [ -z "$(git status --porcelain)" ] || echo "note: the Windows tests use HEAD; uncommitted changes are not in them"
  step "Windows: cargo test on $(win_host) (in the background)"
  WIN_LOG="$(mktemp -t footagefix-wintest)"
  (win_upload_source && win_run -Mode test) >"$WIN_LOG" 2>&1 &
  WIN_PID=$!
  WIN_T0=$(date +%s)
fi

gate_wait
start_gate_watcher

UI=app/ui/Cargo.toml
step "interface (app/ui): fmt, clippy (wasm32), tests"
timed "ui cargo fmt" - cargo fmt --manifest-path $UI --all --check
timed "ui cargo clippy (wasm32)" - cargo clippy --manifest-path $UI --target wasm32-unknown-unknown --all-targets -- -D warnings
timed "ui cargo test" - cargo test --manifest-path $UI --workspace
step "trunk build --release (app/ui -> app/dist)"
timed "web page (trunk build)" - build_web
step "cargo fmt --all --check"
timed "cargo fmt" - cargo fmt --all --check
step "cargo clippy --workspace --all-targets -- -D warnings"
timed "cargo clippy" - cargo clippy --workspace --all-targets -- -D warnings
step "cargo test --workspace"
timed "cargo test" - cargo test --workspace

if [ $WINDOWS = 1 ]; then
  step "Windows: wait for cargo test"
  if wait "$WIN_PID"; then
    printf '%-34s %6ss %s\n' "Windows cargo test" "$(( $(date +%s) - WIN_T0 ))" ok >>"$TIMINGS_FILE"
    grep -E '^test result:' "$WIN_LOG" | sed 's/^/  /'
  else
    printf '%-34s %6ss %s\n' "Windows cargo test" "$(( $(date +%s) - WIN_T0 ))" FAILED >>"$TIMINGS_FILE"
    tail -60 "$WIN_LOG" >&2
    die "the Windows tests failed; full log: $WIN_LOG"
  fi
  rm -f "$WIN_LOG"
fi
echo
echo "all checks passed"
