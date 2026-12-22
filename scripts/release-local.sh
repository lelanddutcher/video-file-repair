#!/bin/bash
# Build every FootageFix release asset: macOS on this Mac (signing needs its keychain), Windows
# from GitHub's `release` workflow or on a Windows build host reached by ssh. The procedure is in
# docs/dev/releasing.md.
#
# Usage: scripts/release-local.sh [options]
#
#   --dev            Name the assets 0.0.0-dev+<short sha> (a dry run). The binaries keep the
#                    version in Cargo.toml. Without --dev the version is the one in Cargo.toml
#                    and app/package.json, which must agree.
#   --version <v>    Fail unless the app and crate versions equal <v> (a release check).
#   --from-github
#                    Take the Windows assets, the unsigned Mac app and the Mac CLI from the
#                    `release` workflow run for this commit (a pushed v* tag starts one; with
#                    --dev, start it by hand). Waits for the run and fails unless all of it
#                    passed. Nothing is compiled here; needs --sign.
#   --skip-windows   Build only the macOS assets. The run is then incomplete and gets no
#                    SHA256SUMS.txt.
#   --sign           Sign and notarize the macOS app with scripts/release-macos.sh. Needs
#                    APPLE_SIGNING_IDENTITY and FOOTAGEFIX_NOTARY_PROFILE and the maintainer's
#                    keychain; see that script.
#   --draft-release  After the build, create a draft GitHub Release for tag v<version> and
#                    upload the assets. The tag must exist on GitHub and point at HEAD. Uses no
#                    GitHub runners.
#   --out <dir>      Output root (default: dist). The assets go to <dir>/<version>/.
#
# Assets (in <out>/<version>/):
#   FootageFix_<v>_macos_universal.dmg               desktop app, Apple silicon + Intel
#   FootageFix_<v>_windows_x64-setup.exe             desktop app installer (NSIS)
#   FootageFix_<v>_windows_x64_en-US.msi             desktop app installer (MSI)
#   footagefix-cli-<v>-aarch64-apple-darwin.tar.gz   CLI + README.md + LICENSE
#   footagefix-cli-<v>-x86_64-apple-darwin.tar.gz
#   footagefix-cli-<v>-x86_64-pc-windows-msvc.zip
#   ffmpeg-<f>.tar.xz, dav1d-<d>.tar.xz, build-ffmpeg.sh   source of the bundled LGPL ffmpeg
#   SHA256SUMS.txt
# Logs and the release notes go to <out>/<version>.logs/.
#
# Updates: the app carries Sparkle (macOS) or WinSparkle (Windows), staged by
# scripts/fetch-updater.sh. Without --dev, the script signs the .dmg and the setup .exe with the
# ed25519 key in the login keychain (Sparkle's sign_update, account footagefix.sparkle) and adds
# this version to docs/appcast.xml and docs/appcast-windows.xml. Commit those after the release
# is published. FOOTAGEFIX_APPCAST_BASE replaces the download URL's folder (default: this
# version's GitHub Release), for a local update test.
#
# The ffmpeg sidecars are built by scripts/build-ffmpeg.sh on this Mac (the Windows ones are
# cross-built with mingw-w64) and cached by the script's SHA-256 in
# $FOOTAGEFIX_FFMPEG_CACHE (default: ~/Library/Caches/footagefix/ffmpeg/<hash>/<target>/).
#
# Environment: see scripts/lib-local.sh (FOOTAGEFIX_WIN_HOST, FOOTAGEFIX_WIN_SSH_OPTS,
# FOOTAGEFIX_GATE_CMD). The whole run is at background priority (taskpolicy -b).
set -euo pipefail

# shellcheck source=scripts/lib-local.sh
. "$(cd "$(dirname "$0")" && pwd)/lib-local.sh"
be_background "$0" "$@"

DEV=0 WANT_VERSION="" WINDOWS=1 GITHUB=0 SIGN=0 DRAFT=0 OUT_ROOT="$ROOT/dist"
while [ $# -gt 0 ]; do
  case "$1" in
    --dev) DEV=1 ;;
    --version) WANT_VERSION="${2:?--version needs a value}"; shift ;;
    --from-github) GITHUB=1 ;;
    --skip-windows) WINDOWS=0 ;;
    --sign) SIGN=1 ;;
    --draft-release) DRAFT=1 ;;
    --out) OUT_ROOT="${2:?--out needs a value}"; shift ;;
    -h | --help) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown option $1 (see --help)" ;;
  esac
  shift
done
[ $GITHUB = 0 ] || { [ $SIGN = 1 ] && [ $WINDOWS = 1 ]; } || die "--from-github needs --sign, and not --skip-windows"
[ $DRAFT = 0 ] || [ $DEV = 0 ] || die "--draft-release needs a real version, not --dev"
[ $DRAFT = 0 ] || [ $WINDOWS = 1 ] || die "--draft-release needs the Windows assets"

MAC_TARGET=universal-apple-darwin
WIN_TARGET=x86_64-pc-windows-msvc
MAC_CLI_TARGETS="aarch64-apple-darwin x86_64-apple-darwin"
CACHE_ROOT="${FOOTAGEFIX_FFMPEG_CACHE:-$HOME/Library/Caches/footagefix/ffmpeg}"
T_START=$(date +%s)
cd "$ROOT"

# ---- 1. Preflight: clean tree, versions, tools ---------------------------------------------
step "Preflight"
need git cargo jq lipo hdiutil shasum python3
[ $GITHUB = 1 ] || need rustup npm trunk
[ $WINDOWS = 0 ] || [ $GITHUB = 1 ] || need x86_64-w64-mingw32-objdump
[ -z "$(git status --porcelain)" ] || { git status --short; die "the working tree is not clean; commit or stash first"; }
scripts/fetch-updater.sh fetch | sed 's/^/  /'
SHA="$(git rev-parse HEAD)"
SHORT="$(git rev-parse --short=7 HEAD)"

meta="$(cargo metadata --no-deps --format-version 1)"
crate_version() { jq -r --arg n "$1" '.packages[] | select(.name == $n) | .version' <<<"$meta"; }
BASE_VERSION="$(crate_version footagefix-app)"
tauri_version="$(jq -r '.version // empty' app/src-tauri/tauri.conf.json)"
fail=0
check_version() {
  if [ "$2" != "$BASE_VERSION" ]; then echo "  $1: $2 (expected $BASE_VERSION)" >&2; fail=1; else echo "  $1: $2"; fi
}
check_version "crate footagefix-app" "$BASE_VERSION"
[ -z "$tauri_version" ] || check_version "app/src-tauri/tauri.conf.json" "$tauri_version"
check_version "app/package.json" "$(jq -r .version app/package.json)"
for crate in footagefix footagefix-core; do check_version "crate $crate" "$(crate_version "$crate")"; done
[ $fail = 0 ] || die "the versions disagree; bump [workspace.package] in Cargo.toml and app/package.json together"
if [ -n "$WANT_VERSION" ] && [ "$WANT_VERSION" != "$BASE_VERSION" ]; then
  die "--version $WANT_VERSION, but the app and crates are $BASE_VERSION"
fi
if [ $DEV = 1 ]; then VERSION="0.0.0-dev+$SHORT"; else VERSION="$BASE_VERSION"; fi
if [ $DRAFT = 1 ]; then
  need gh
  [ "$(git rev-parse -q --verify "refs/tags/v$VERSION^{commit}" || true)" = "$SHA" ] ||
    die "tag v$VERSION must exist and point at HEAD ($SHORT) for --draft-release"
  git ls-remote --exit-code --tags origin "refs/tags/v$VERSION" >/dev/null ||
    die "tag v$VERSION is not on GitHub yet: git push origin v$VERSION"
fi
if [ $GITHUB = 1 ]; then
  need gh
  GH_RUN="$(gh run list --workflow release.yml --commit "$SHA" --limit 1 --json databaseId --jq '.[0].databaseId // empty')"
  [ -n "$GH_RUN" ] || die "no release workflow run for $SHORT on GitHub (push the tag, or: gh workflow run release.yml --ref <branch>)"
elif [ $WINDOWS = 1 ]; then
  win_ps "'windows host ok'" >/dev/null || die "cannot reach the Windows build host $(win_host) by ssh"
fi

OUT="$OUT_ROOT/$VERSION"
LOGS="$OUT_ROOT/$VERSION.logs"
rm -rf "$OUT" "$LOGS"
mkdir -p "$OUT" "$LOGS"
echo "FootageFix $VERSION from $SHORT -> $OUT"
if [ $WINDOWS = 0 ]; then echo "Windows: skipped"
elif [ $GITHUB = 1 ]; then echo "Windows: GitHub run $GH_RUN"
else echo "Windows host: $(win_host)"; fi

trap 'stop_gate_watcher; print_timings' EXIT
start_gate_watcher

# ---- 2. ffmpeg sidecars ---------------------------------------------------------------------
FF_HASH="$(shasum -a 256 scripts/build-ffmpeg.sh | cut -d' ' -f1)"
CACHE="$CACHE_ROOT/$FF_HASH"
export FFMPEG_WORK="$CACHE_ROOT/work"

check_sidecars() { # target dir: the checks ffmpeg.yml ran
  local t="$1" d="$2" b dlls archs
  if [ "$t" = "$WIN_TARGET" ]; then
    for b in ffmpeg ffprobe; do
      dlls="$(x86_64-w64-mingw32-objdump -p "$d/$b-$t.exe" | awk '/DLL Name/{print tolower($3)}' | tr '\n' ' ')"
      echo "  $b.exe needs: $dlls"
      if echo "$dlls" | grep -E 'libgcc|libwinpthread|libstdc|libdav1d'; then die "$b.exe needs a mingw DLL"; fi
    done
  else
    for b in ffmpeg ffprobe; do
      archs="$(lipo -archs "$d/$b-$t")"
      [[ "$archs" == *arm64* && "$archs" == *x86_64* ]] || die "$b-$t is not universal ($archs)"
      echo "  $b: $archs, $("$d/$b-$t" -hide_banner -version | head -1)"
    done
    "$d/ffmpeg-$t" -hide_banner -buildconf | grep -q -- --enable-libdav1d || die "ffmpeg has no libdav1d"
    if "$d/ffmpeg-$t" -hide_banner -buildconf | grep -E -- '--enable-(gpl|nonfree)'; then
      die "GPL or non-free component in the ffmpeg build"
    fi
    # The VLC-class check reads every container FootageFix recognises (docs/design/playability.md).
    local x
    for x in mov mxf matroska avi mpegts asf flv ogg; do
      "$d/ffmpeg-$t" -hide_banner -demuxers | awk '{print $2}' | tr ',' '\n' | grep -qx "$x" ||
        die "ffmpeg cannot read $x"
    done
    for x in h264 hevc prores dnxhd vp9 libdav1d mpeg2video dvvideo wmv2 mjpeg aac pcm_s24le; do
      "$d/ffmpeg-$t" -hide_banner -decoders | awk '{print $2}' | grep -qx "$x" ||
        die "ffmpeg cannot decode $x"
    done
  fi
}

sidecars() { # target: build into the cache unless it is there
  local t="$1" dir="$CACHE/$1"
  if [ -d "$dir" ]; then
    echo "reusing $t sidecars from the cache ($FF_HASH)"
  else
    gate_wait
    echo "building $t sidecars (log: $LOGS/ffmpeg-$t.log)"
    local tmp="$CACHE/.tmp-$t-$$"
    rm -rf "$tmp"
    scripts/build-ffmpeg.sh "$t" "$tmp" >"$LOGS/ffmpeg-$t.log" 2>&1 ||
      { tail -30 "$LOGS/ffmpeg-$t.log" >&2; die "build-ffmpeg.sh $t failed"; }
    check_sidecars "$t" "$tmp"
    mv "$tmp" "$dir"
  fi
  check_sidecars "$t" "$dir"
}

if [ $GITHUB = 0 ]; then
step "ffmpeg sidecars (cache $CACHE)"
timed "ffmpeg sidecars, macOS" - sidecars "$MAC_TARGET"
if [ $WINDOWS = 1 ]; then timed "ffmpeg sidecars, Windows" - sidecars "$WIN_TARGET"; fi
mkdir -p app/src-tauri/binaries
rm -f app/src-tauri/binaries/ff*-*
cp -p "$CACHE/$MAC_TARGET"/ff*-* app/src-tauri/binaries/
chmod 755 app/src-tauri/binaries/*

# ---- 2b. The web page (Rust interface, WebAssembly), built once for both systems ----------
step "Web page (trunk build)"
gate_wait
timed "web page (trunk build)" - build_web
fi

# ---- 3. Windows, on the build host, in the background ---------------------------------------
windows_build() {
  local t0
  t0=$(date +%s)
  win_upload_source
  local dll; dll="$(scripts/fetch-updater.sh win "$LOGS/winsparkle" | tail -1)"
  win_put "$CACHE/$WIN_TARGET/ffmpeg-$WIN_TARGET.exe" "$CACHE/$WIN_TARGET/ffprobe-$WIN_TARGET.exe" \
    "$dll" "$(win_host):$WIN_WORK/in/"
  echo "upload: $(( $(date +%s) - t0 ))s"
  t0=$(date +%s)
  win_run -Mode release -Sidecars "$WIN_WORK\\in" -Version "$VERSION"
  echo "remote build: $(( $(date +%s) - t0 ))s"
  t0=$(date +%s)
  local f
  for f in "FootageFix_${VERSION}_windows_x64-setup.exe" "FootageFix_${VERSION}_windows_x64_en-US.msi" \
    "footagefix-cli-${VERSION}-$WIN_TARGET.zip"; do
    win_put "$(win_host):$WIN_WORK/out/$f" "$OUT/$f"
    chmod 644 "$OUT/$f"  # scp from Windows gives 0600 or 0700
  done
  echo "download: $(( $(date +%s) - t0 ))s"
}
WIN_PID=""
if [ $WINDOWS = 1 ] && [ $GITHUB = 0 ]; then
  step "Windows build started (log: $LOGS/windows.log)"
  WIN_T0=$(date +%s)
  windows_build >"$LOGS/windows.log" 2>&1 &
  WIN_PID=$!
fi

# ---- 3b. Everything from GitHub ------------------------------------------------------------
from_github() {
  # Exits non-zero when any job failed, the installer smoke test included.
  gh run watch "$GH_RUN" --interval 30 --exit-status >/dev/null
  gh run download "$GH_RUN" -n windows-release -D "$LOGS/github"
  gh run download "$GH_RUN" -n macos-unsigned -D "$LOGS/github"
  mv "$LOGS/github/"*_windows_* "$LOGS/github/"footagefix-cli-* "$OUT/"
  chmod 644 "$OUT"/*
  export FOOTAGEFIX_UNSIGNED_APP="$LOGS/github/FootageFix-unsigned.app.tar.gz"
}
if [ $GITHUB = 1 ]; then
  step "Wait for GitHub run $GH_RUN, then download"
  from_github
fi

# ---- 4. macOS -------------------------------------------------------------------------------
mac_app() {
  if [ $GITHUB = 1 ]; then
    scripts/release-macos.sh "$LOGS/signed"
    cp "$LOGS"/signed/FootageFix_*_macos_universal.dmg "$OUT/FootageFix_${VERSION}_macos_universal.dmg"
    return
  fi
  gate_wait
  rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
  (cd app && npm ci --no-audit --no-fund)
  if [ $SIGN = 1 ]; then
    scripts/release-macos.sh "$LOGS/signed"
    cp "$(ls "$LOGS"/signed/FootageFix_*_macos_universal.dmg | head -1)" "$OUT/FootageFix_${VERSION}_macos_universal.dmg"
    return
  fi
  # CI=true skips the Finder layout script in the .dmg step (it needs an automation
  # permission). The .dmg is plain but valid. scripts/setfile-shim/SetFile sets the volume
  # icon with xattr where SetFile fails on disk images (macOS 27). bundle_dmg.sh fails now and
  # then; retry.
  # Sparkle.framework (the updater) as it ships, unsigned by us.
  scripts/fetch-updater.sh mac app/src-tauri/vendor >/dev/null
  local attempt
  for attempt in 1 2 3; do
    (cd app && PATH="$ROOT/scripts/setfile-shim:$PATH" CI=true npx tauri build --target "$MAC_TARGET" --config src-tauri/tauri.ffmpeg.conf.json --config src-tauri/tauri.prebuilt.conf.json --config src-tauri/tauri.sparkle.conf.json) && break
    [ $attempt -lt 3 ] || die "tauri build failed 3 times"
    echo "tauri build failed (attempt $attempt of 3); retrying"
    hdiutil info | awk '/^\/dev\/disk/ && /Apple_HFS/ {print $1}' | xargs -n1 hdiutil detach -force 2>/dev/null || true
    rm -f "target/$MAC_TARGET/release/bundle/macos/"rw.*.dmg
    sleep 20
  done
  local dmgs=("target/$MAC_TARGET"/release/bundle/dmg/FootageFix_*_universal.dmg)
  [ ${#dmgs[@]} = 1 ] && [ -f "${dmgs[0]}" ] || die "expected one .dmg, found: ${dmgs[*]}"
  cp "${dmgs[0]}" "$OUT/FootageFix_${VERSION}_macos_universal.dmg"
}

mac_cli() {
  gate_wait
  local args=() t stage
  for t in $MAC_CLI_TARGETS; do args+=(--target "$t"); done
  cargo build --release --locked -p footagefix "${args[@]}"
  for t in $MAC_CLI_TARGETS; do
    stage="$(mktemp -d -t footagefix-cli)"
    cp "target/$t/release/footagefix" README.md LICENSE "$stage/"
    tar -czf "$OUT/footagefix-cli-${VERSION}-$t.tar.gz" -C "$stage" footagefix README.md LICENSE
    rm -rf "$stage"
  done
}

step "macOS app (log: $LOGS/macos-app.log)"
timed "macOS app + dmg" "$LOGS/macos-app.log" mac_app
if [ $GITHUB = 0 ]; then
  step "macOS CLI (log: $LOGS/macos-cli.log)"
  timed "macOS CLI (2 targets)" "$LOGS/macos-cli.log" mac_cli
fi

# ---- 5. Contents checks ---------------------------------------------------------------------
# `lipo -verify_arch` with two architectures fails on recent macOS ("requires exactly one input
# file"), so compare the list instead.
is_universal() { local a; a=" $(lipo -archs "$1") "; [[ "$a" == *" arm64 "* && "$a" == *" x86_64 "* ]]; }
check_dmg() {
  local dmg="$OUT/FootageFix_${VERSION}_macos_universal.dmg" mnt b
  mnt="$(mktemp -d -t footagefix-dmg)"
  hdiutil attach -readonly -nobrowse -noautoopen -mountpoint "$mnt" "$dmg" >/dev/null
  local app="$mnt/FootageFix.app/Contents" rc=0
  (
    for b in ffmpeg ffprobe; do
      test -x "$app/MacOS/$b" || { echo "$b is missing from the .dmg"; exit 1; }
      is_universal "$app/MacOS/$b" || { echo "$b in the .dmg is not universal"; exit 1; }
      echo "  dmg: MacOS/$b $(lipo -archs "$app/MacOS/$b")"
    done
    is_universal "$app/MacOS/footagefix-app" || { echo "the app binary is not universal"; exit 1; }
    test -f "$app/Resources/THIRD_PARTY_NOTICES.md" || { echo "THIRD_PARTY_NOTICES.md is missing from the .dmg"; exit 1; }
    test -x "$app/Frameworks/Sparkle.framework/Versions/B/Sparkle" || { echo "Sparkle.framework is missing from the .dmg"; exit 1; }
    is_universal "$app/Frameworks/Sparkle.framework/Versions/B/Sparkle" || { echo "Sparkle is not universal"; exit 1; }
    /usr/libexec/PlistBuddy -c 'Print :SUPublicEDKey' "$app/Info.plist" >/dev/null || { echo "SUPublicEDKey is missing from Info.plist"; exit 1; }
    echo "  dmg: Frameworks/Sparkle.framework present; SUPublicEDKey $(/usr/libexec/PlistBuddy -c 'Print :SUPublicEDKey' "$app/Info.plist")"
    if "$app/MacOS/ffmpeg" -hide_banner -buildconf | grep -E -- '--enable-(gpl|nonfree)'; then exit 1; fi
    echo "  dmg: Resources/THIRD_PARTY_NOTICES.md present; app binary universal"
  ) || rc=$?  # every check above exits explicitly; `||` keeps the detach below running
  hdiutil detach -quiet "$mnt" || hdiutil detach -force -quiet "$mnt" || true
  rmdir "$mnt" 2>/dev/null || true
  return $rc
}
check_cli() {
  local t
  for t in $MAC_CLI_TARGETS; do
    tar -tzf "$OUT/footagefix-cli-${VERSION}-$t.tar.gz" | sort | tr '\n' ' ' | grep -q '^LICENSE README.md footagefix $' ||
      die "footagefix-cli-${VERSION}-$t.tar.gz has the wrong contents"
  done
  echo "  CLI archives: footagefix README.md LICENSE"
}
step "Check the macOS assets"
timed "macOS contents checks" - check_dmg
timed "macOS CLI archive check" - check_cli

if [ -n "$WIN_PID" ]; then
  step "Wait for the Windows build"
  if wait "$WIN_PID"; then
    printf '%-34s %6ss %s\n' "Windows (upload+build+download)" "$(( $(date +%s) - WIN_T0 ))" ok >>"$TIMINGS_FILE"
    grep -E '^(upload|remote build|download):' "$LOGS/windows.log" | sed 's/^/  /'
  else
    printf '%-34s %6ss %s\n' "Windows (upload+build+download)" "$(( $(date +%s) - WIN_T0 ))" FAILED >>"$TIMINGS_FILE"
    tail -40 "$LOGS/windows.log" >&2
    die "the Windows build failed; see $LOGS/windows.log"
  fi
  # The installer contents were checked on the Windows host (7-Zip listing of the setup .exe,
  # administrative unpack of the .msi). Show that part of the log.
  sed -n '/Check that the installers/,/Build the command-line tool/p' "$LOGS/windows.log" | grep -E 'ffmpeg|ffprobe|WinSparkle|NOTICES' | sed 's/^/  /' || true
fi
if [ $WINDOWS = 1 ]; then
  unzip -Z1 "$OUT/footagefix-cli-${VERSION}-$WIN_TARGET.zip" | sort | tr '\n' ' ' | grep -q '^LICENSE README.md footagefix.exe $' ||
    die "the Windows CLI zip has the wrong contents"
  echo "  Windows CLI zip: footagefix.exe README.md LICENSE"
fi

# ---- 6. ffmpeg source (LGPL 2.1 section 6) --------------------------------------------------
step "ffmpeg and dav1d source"
scripts/build-ffmpeg.sh sources "$OUT" | sed 's/^/  /'

# ---- 7. Release notes, SHA256SUMS -----------------------------------------------------------
CHANGES="docs/release-notes/$BASE_VERSION.md"
[ -s "$CHANGES" ] || [ $DEV = 1 ] || die "write $CHANGES first: what changed and the known problems, in plain English"
python3 -I - "$VERSION" "v$VERSION" "$LOGS/release-notes.md" "$CHANGES" <<'PY'
import os, sys
version, tag, out, changes = sys.argv[1:5]
text = open(changes, encoding="utf-8").read().strip() if os.path.exists(changes) else "(no release notes yet)"
notes = open(".github/workflows/release-notes.md", encoding="utf-8").read()
notes = notes.replace("{{CHANGES}}", text).replace("{{VERSION}}", version).replace("{{TAG}}", tag)
# GitHub shows every line break of a release text, so join the wrapped lines of a paragraph.
lines = []
for line in notes.splitlines():
    new_block = not line.strip() or line.lstrip().startswith(("#", "- ", "|", "<"))
    if lines and not new_block and lines[-1].strip() and not lines[-1].startswith(("#", "|", "<")):
        lines[-1] += " " + line.strip()
    else:
        lines.append(line)
notes = "\n".join(lines) + "\n"
open(out, "w", encoding="utf-8").write(notes)
PY

step "Check names and write SHA256SUMS.txt"
expected=("FootageFix_${VERSION}_macos_universal.dmg"
  "footagefix-cli-${VERSION}-aarch64-apple-darwin.tar.gz"
  "footagefix-cli-${VERSION}-x86_64-apple-darwin.tar.gz")
[ $WINDOWS = 0 ] || expected+=("FootageFix_${VERSION}_windows_x64-setup.exe"
  "FootageFix_${VERSION}_windows_x64_en-US.msi"
  "footagefix-cli-${VERSION}-$WIN_TARGET.zip")
(
  cd "$OUT"
  for f in "${expected[@]}" ffmpeg-*.tar.xz dav1d-*.tar.xz build-ffmpeg.sh; do
    [ -s "$f" ] || die "missing asset $f"
  done
  if [ $WINDOWS = 1 ]; then
    shasum -a 256 -- * | LC_ALL=C sort -k2 >SHA256SUMS.txt
    shasum -a 256 -c SHA256SUMS.txt >/dev/null
    echo "  SHA256SUMS.txt: $(wc -l <SHA256SUMS.txt | tr -d ' ') files, verified"
  else
    echo "  --skip-windows: incomplete release, no SHA256SUMS.txt"
  fi
)

# ---- 7b. Update feeds (appcast) ------------------------------------------------------------
# Sparkle and WinSparkle check the ed25519 signature of the file they download against the
# public key in the app. sign_update prints: sparkle:edSignature="<base64>" length="<bytes>".
appcast_add() { # feed os file [extra appcast.py args]
  local feed="$1" os="$2" file="$3" sig len in; shift 3
  sig="$("$SPARKLE_BIN/sign_update" --account footagefix.sparkle "$OUT/$file")" || die "sign_update failed for $file"
  len="$(sed -n 's/.*length="\([0-9]*\)".*/\1/p' <<<"$sig")"
  sig="$(sed -n 's/.*sparkle:edSignature="\([^"]*\)".*/\1/p' <<<"$sig")"
  [ -n "$sig" ] && [ -n "$len" ] || die "could not read sign_update's output for $file"
  in="$feed"; [ -f "$feed" ] || in=-
  python3 -I scripts/appcast.py --feed "$in" --out "$feed" --version "$VERSION" --os "$os" \
    --url "$APPCAST_BASE/$file" --signature "$sig" --length "$len" \
    --notes-url "https://github.com/lelanddutcher/video-file-repair/releases/tag/v$VERSION" "$@"
  echo "  $feed: $file signed ($len bytes), signature $sig"
}
if [ $DEV = 0 ]; then
  step "Sign the update archives and write the appcast"
  SPARKLE_BIN="$(scripts/fetch-updater.sh tools)"
  APPCAST_BASE="${FOOTAGEFIX_APPCAST_BASE:-https://github.com/lelanddutcher/video-file-repair/releases/download/v$VERSION}"
  appcast_add docs/appcast.xml macos "FootageFix_${VERSION}_macos_universal.dmg" --min-system 11.0
  [ $WINDOWS = 0 ] || appcast_add docs/appcast-windows.xml windows "FootageFix_${VERSION}_windows_x64-setup.exe" \
    --installer-args "/P /R /UPDATE"
  echo "  Commit docs/appcast*.xml once the release is published (docs/dev/releasing.md, \"Updates\")."
fi

# ---- 8. Optional: draft GitHub Release ------------------------------------------------------
if [ $DRAFT = 1 ]; then
  step "Draft GitHub Release v$VERSION"
  gh release create "v$VERSION" "$OUT"/* --draft --verify-tag \
    --title "FootageFix $VERSION" --notes-file "$LOGS/release-notes.md"
fi

step "Assets in $OUT"
ls -l "$OUT" | tail -n +2
printf '%-34s %6ss\n' "total" "$(( $(date +%s) - T_START ))" >>"$TIMINGS_FILE"
