#!/bin/bash
# The checks a pull request must pass, run on local machines. It replaces the old GitHub `rust`
# workflow; see docs/dev/releasing.md.
#
# Usage: scripts/check-local.sh [--windows]
#
#   (no option)  On this machine: the front-end typecheck and bundle (`npm ci && npm run
#                build`), `cargo fmt --all --check`, `cargo clippy --workspace --all-targets
#                -- -D warnings` and `cargo test --workspace`.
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
need cargo npm
trap 'stop_gate_watcher; print_timings' EXIT

if [ $WINDOWS = 1 ]; then
  [ -z "$(git status --porcelain)" ] || echo "note: the Windows tests use HEAD; uncommitted changes are not in them"
  step "Windows: cargo test on $(win_host) (in the background)"
  WIN_LOG="$(mktemp -t footagefix-wintest)"
  (win_upload_source && win_run -Mode test) >"$WIN_LOG" 2>&1 &
  WIN_PID=$!
  WIN_T0=$(date +%s)
fi

gate_wait
start_gate_watcher

web() { (cd app && npm ci --no-audit --no-fund && npm run build); }
step "npm ci && npm run build"
timed "front end (npm ci, build)" - web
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
