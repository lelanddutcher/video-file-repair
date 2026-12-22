#!/bin/bash
# Runs the fuzz targets of footagefix-core from synthetic seeds. Guide: docs/testing/fuzzing.md.
#
# Usage: scripts/fuzz.sh [seconds per target, default 60] [target ...]
#
# Needs a nightly Rust toolchain (FUZZ_TOOLCHAIN, default "nightly"), cargo-fuzz and ffmpeg.
# FUZZ_JOBS targets run at the same time (default 4). An input that fails is kept in
# crates/footagefix-core/fuzz/artifacts/<target>/.
set -euo pipefail
seconds=${1:-60}
shift || true
cd "$(dirname "$0")/../crates/footagefix-core"
tool=+${FUZZ_TOOLCHAIN:-nightly}
targets=("$@")
if [ ${#targets[@]} = 0 ]; then
  while read -r t; do targets+=("$t"); done < <(cargo "$tool" fuzz list)
fi
python3 -I fuzz/seeds.py "$PWD/fuzz/corpus"
host=$(rustc "$tool" -vV | sed -n 's/^host: //p')
# The target is named because the cargo-fuzz release for Linux would build for musl. No address
# sanitizer: the parsers are safe Rust, and without it many more inputs run.
cargo "$tool" fuzz build --sanitizer none --target "$host"
# Four profiles in place of 133, or every repair without a clip tries them all.
export FOOTAGEFIX_PROFILE_BANK="$PWD/fuzz/corpus/small-bank.json"
mkdir -p fuzz/logs
one() {
  local t=$1
  mkdir -p "fuzz/corpus/$t" "fuzz/artifacts/$t"
  # -timeout: one input may never hang. -malloc_limit_mb: one request for memory over 1 GB fails.
  if "fuzz/target/$host/release/$t" -artifact_prefix="fuzz/artifacts/$t/" -max_total_time="$seconds" \
    -timeout=60 -rss_limit_mb=3000 -malloc_limit_mb=1024 -max_len=131072 -print_final_stats=1 \
    "fuzz/corpus/$t" >"fuzz/logs/$t.log" 2>&1; then
    echo "ok     $t: $(sed -n 's/^stat::number_of_executed_units: *//p' "fuzz/logs/$t.log") runs"
  else
    echo "FAILED $t"
    grep -E "panicked at|ERROR:|^SUMMARY|Test unit written|^(memory|time|work):" -A1 "fuzz/logs/$t.log" | head -20
    return 1
  fi
}
export -f one
export seconds host
printf '%s\n' "${targets[@]}" | xargs -P "${FUZZ_JOBS:-4}" -I{} bash -c 'one {}'
