#!/bin/bash
# Fetch and stage the app's updater: Sparkle 2 (macOS) and WinSparkle (Windows).
# See docs/dev/releasing.md, "Updates".
#
# Usage:
#   scripts/fetch-updater.sh fetch                 download and check both (cached)
#   scripts/fetch-updater.sh tools                 print the folder with Sparkle's sign_update
#   scripts/fetch-updater.sh mac <dest-dir> [identity]
#        copy Sparkle.framework into <dest-dir>. With a codesign identity, sign its helpers
#        and the framework with it (hardened runtime, secure timestamp), as Sparkle's
#        documentation asks for a Developer ID app.
#   scripts/fetch-updater.sh win <dest-dir>         copy the x64 WinSparkle.dll into <dest-dir>
#
# Downloads are pinned by version and SHA-256 and cached in $FOOTAGEFIX_UPDATER_CACHE
# (default: ~/Library/Caches/footagefix/updater).
set -euo pipefail

SPARKLE_VERSION=2.10.1
SPARKLE_SHA256=1a856d2a9edb8e628de88121d7be04cf0e2167f8641650b78fca00b14244cf27
WINSPARKLE_VERSION=0.9.4
WINSPARKLE_SHA256=6037df37fc263bd1650a1c4949681a9d40ffe991d01f35892a406cb5d103c976

CACHE="${FOOTAGEFIX_UPDATER_CACHE:-$HOME/Library/Caches/footagefix/updater}"
SPARKLE_DIR="$CACHE/sparkle-$SPARKLE_VERSION"
WINSPARKLE_DIR="$CACHE/winsparkle-$WINSPARKLE_VERSION"

die() { echo "error: $*" >&2; exit 1; }

fetch_one() { # url sha256 dest-file
  local url="$1" sum="$2" out="$3" tmp
  if [ -f "$out" ] && [ "$(shasum -a 256 "$out" | cut -d' ' -f1)" = "$sum" ]; then return 0; fi
  mkdir -p "$(dirname "$out")"
  tmp="$out.part"
  curl -fsSL --retry 3 -o "$tmp" "$url"
  [ "$(shasum -a 256 "$tmp" | cut -d' ' -f1)" = "$sum" ] || { rm -f "$tmp"; die "checksum mismatch for $url"; }
  mv "$tmp" "$out"
}

fetch() {
  local sp="$CACHE/dl/Sparkle-$SPARKLE_VERSION.tar.xz" ws="$CACHE/dl/WinSparkle-$WINSPARKLE_VERSION.zip"
  fetch_one "https://github.com/sparkle-project/Sparkle/releases/download/$SPARKLE_VERSION/Sparkle-$SPARKLE_VERSION.tar.xz" "$SPARKLE_SHA256" "$sp"
  fetch_one "https://github.com/vslavik/winsparkle/releases/download/v$WINSPARKLE_VERSION/WinSparkle-$WINSPARKLE_VERSION.zip" "$WINSPARKLE_SHA256" "$ws"
  if [ ! -d "$SPARKLE_DIR/Sparkle.framework" ]; then
    rm -rf "$SPARKLE_DIR"; mkdir -p "$SPARKLE_DIR"
    tar -xJf "$sp" -C "$SPARKLE_DIR"
  fi
  if [ ! -f "$WINSPARKLE_DIR/WinSparkle.dll" ]; then
    local tmp; tmp="$(mktemp -d)"
    unzip -q "$ws" -d "$tmp"
    mkdir -p "$WINSPARKLE_DIR"
    cp "$tmp/WinSparkle-$WINSPARKLE_VERSION/x64/Release/WinSparkle.dll" "$WINSPARKLE_DIR/"
    cp "$tmp/WinSparkle-$WINSPARKLE_VERSION/COPYING" "$WINSPARKLE_DIR/" 2>/dev/null || true
    rm -rf "$tmp"
  fi
}

case "${1:-}" in
  fetch) fetch; echo "Sparkle $SPARKLE_VERSION: $SPARKLE_DIR"; echo "WinSparkle $WINSPARKLE_VERSION: $WINSPARKLE_DIR" ;;
  tools) fetch >/dev/null; echo "$SPARKLE_DIR/bin" ;;
  mac)
    dest="${2:?mac needs a destination folder}"; id="${3:-}"
    fetch
    mkdir -p "$dest"
    rm -rf "$dest/Sparkle.framework"
    # ditto keeps the framework's symlinks and extended attributes.
    ditto "$SPARKLE_DIR/Sparkle.framework" "$dest/Sparkle.framework"
    if [ -n "$id" ]; then
      fw="$dest/Sparkle.framework"
      sign() { codesign -f -s "$id" -o runtime --timestamp "$@"; }
      sign "$fw/Versions/B/XPCServices/Installer.xpc"
      sign --preserve-metadata=entitlements "$fw/Versions/B/XPCServices/Downloader.xpc"
      sign "$fw/Versions/B/Autoupdate"
      sign "$fw/Versions/B/Updater.app"
      sign "$fw"
      codesign --verify --deep --strict "$fw"
    fi
    echo "$dest/Sparkle.framework"
    ;;
  win)
    dest="${2:?win needs a destination folder}"
    fetch
    mkdir -p "$dest"
    cp "$WINSPARKLE_DIR/WinSparkle.dll" "$dest/"
    echo "$dest/WinSparkle.dll"
    ;;
  *) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 2 ;;
esac
