#!/bin/bash
# Build, sign, notarize and staple the FootageFix macOS app on a Mac.
#
# Why not in GitHub Actions: signing and notarization need a Developer ID certificate and a
# notary credential, which stay on the maintainer's machine. Stapling needs no credential.
#
# Usage: scripts/release-macos.sh [out-dir]          (default out-dir: dist/)
#
# Environment:
#   APPLE_SIGNING_IDENTITY  required. The codesign identity, for example
#                           "Developer ID Application: <Name> (<TEAMID>)". The certificate must
#                           be in the login keychain.
#   FOOTAGEFIX_NOTARY_PROFILE   required. A `notarytool store-credentials` keychain profile name.
#   FOOTAGEFIX_UNSIGNED_APP optional. A FootageFix-unsigned.app.tar.gz from the GitHub `release`
#                           workflow. The script then signs that app instead of building one.
#   FOOTAGEFIX_NOTARYTOOL       optional. A command that takes `notarytool` arguments (default:
#                           `xcrun notarytool`). Set it to a wrapper script to notarize elsewhere.
#
# The app bundles ffmpeg and ffprobe (docs/dev/ffmpeg-bundling.md). This script builds them with
# scripts/build-ffmpeg.sh when app/src-tauri/binaries/ has none; Tauri signs them with the same
# identity and the hardened runtime, and the checks below fail if it did not.
#
# Run from a GUI-session shell (codesign may need keychain access).
# Optional: upload to a draft release with
#   gh release upload v<version> <out-dir>/FootageFix_<version>_macos_universal.dmg --clobber
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:-$ROOT/dist}"
IDENTITY="${APPLE_SIGNING_IDENTITY:?set APPLE_SIGNING_IDENTITY to your Developer ID Application identity}"
PROFILE="${FOOTAGEFIX_NOTARY_PROFILE:?set FOOTAGEFIX_NOTARY_PROFILE to a notarytool keychain profile}"
NOTARY="${FOOTAGEFIX_NOTARYTOOL:-}"
VERSION="$(sed -n 's/.*"version": *"\([^"]*\)".*/\1/p' "$ROOT/app/package.json" | head -1)"
[ -n "$VERSION" ] || { echo "could not read the version from app/package.json" >&2; exit 1; }
TARGET=universal-apple-darwin
BUNDLE="$ROOT/target/$TARGET/release/bundle"
FINAL="$OUT/FootageFix_${VERSION}_macos_universal.dmg"

step() { printf '\n== %s\n' "$*"; }

sign() { codesign -f -s "$IDENTITY" -o runtime --timestamp "$@"; }

if [ -n "${FOOTAGEFIX_UNSIGNED_APP:-}" ]; then
  step "Sign the app built on GitHub ($IDENTITY)"
  WORK="$(mktemp -d -t footagefix-sign)"
  mkdir "$WORK/dmg"
  tar -xzf "$FOOTAGEFIX_UNSIGNED_APP" -C "$WORK/dmg"
  APP="$WORK/dmg/FootageFix.app"
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$APP/Contents/Info.plist")" = "$VERSION" ] ||
    { echo "the app from GitHub is not version $VERSION" >&2; exit 1; }
  # Inside out: Sparkle (a fresh copy, checked against its pinned checksum), ffmpeg, the app.
  "$ROOT/scripts/fetch-updater.sh" mac "$WORK/vendor" "$IDENTITY"
  rm -rf "$APP/Contents/Frameworks/Sparkle.framework"
  ditto "$WORK/vendor/Sparkle.framework" "$APP/Contents/Frameworks/Sparkle.framework"
  sign "$APP/Contents/MacOS/ffmpeg" "$APP/Contents/MacOS/ffprobe"
  sign "$APP"
  step "Make the .dmg"
  ln -s /Applications "$WORK/dmg/Applications"
  DMG="$WORK/FootageFix_${VERSION}_universal.dmg"
  hdiutil create -quiet -volname FootageFix -srcfolder "$WORK/dmg" -fs HFS+ -format UDZO "$DMG"
  codesign -s "$IDENTITY" --timestamp "$DMG"
else
  SIDECARS="$ROOT/app/src-tauri/binaries"
  if [ ! -x "$SIDECARS/ffmpeg-$TARGET" ] || [ ! -x "$SIDECARS/ffprobe-$TARGET" ]; then
    step "Build the bundled ffmpeg and ffprobe ($TARGET)"
    "$ROOT/scripts/build-ffmpeg.sh" "$TARGET"
  fi

  step "Stage Sparkle.framework (the updater), signed with $IDENTITY"
  # Sparkle's helpers (Autoupdate, Updater.app, the XPC services) must carry our Developer ID and
  # the hardened runtime, or notarization fails. Tauri then signs the framework itself again.
  "$ROOT/scripts/fetch-updater.sh" mac "$ROOT/app/src-tauri/vendor" "$IDENTITY"

  step "Build and sign FootageFix $VERSION ($IDENTITY)"
  rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
  (cd "$ROOT/app" && npm ci --silent)
  # CI=true skips Finder's DMG layout script, which needs an automation permission.
  # scripts/setfile-shim/SetFile sets the .dmg volume icon with xattr where SetFile fails on disk
  # images (macOS 27). tauri.ffmpeg.conf.json adds the ffmpeg/ffprobe sidecars.
  (cd "$ROOT/app" && PATH="$ROOT/scripts/setfile-shim:$PATH" APPLE_SIGNING_IDENTITY="$IDENTITY" CI=true \
    cargo tauri build --target "$TARGET" --config src-tauri/tauri.ffmpeg.conf.json \
      --config src-tauri/tauri.sparkle.conf.json)
  APP="$BUNDLE/macos/FootageFix.app"
  DMG="$(ls "$BUNDLE"/dmg/FootageFix_*.dmg | head -1)"
fi
codesign --verify --deep --strict "$APP"
SIGINFO="$(codesign -dv "$APP" 2>&1)"
[[ "$SIGINFO" == *"(runtime)"* ]] || { echo "hardened runtime missing" >&2; exit 1; }
TEAM="$(sed -n 's/^TeamIdentifier=//p' <<<"$SIGINFO")"
# Notarization rejects any executable without a Developer ID signature and the hardened runtime.
for bin in ffmpeg ffprobe; do
  SIDE="$APP/Contents/MacOS/$bin"
  [ -x "$SIDE" ] || { echo "$bin is missing from the app" >&2; exit 1; }
  codesign --verify --strict "$SIDE"
  SIDEINFO="$(codesign -dv "$SIDE" 2>&1)"
  [[ "$SIDEINFO" == *"(runtime)"* ]] || { echo "$bin: hardened runtime missing" >&2; exit 1; }
  [ "$(sed -n 's/^TeamIdentifier=//p' <<<"$SIDEINFO")" = "$TEAM" ] ||
    { echo "$bin is not signed by the app's team ($TEAM)" >&2; exit 1; }
  ARCHS="$(lipo -archs "$SIDE")"
  [[ "$ARCHS" == *arm64* && "$ARCHS" == *x86_64* ]] || { echo "$bin is not universal" >&2; exit 1; }
done
# The updater: present, and every part signed by the app's team. Its executables (the helpers)
# need the hardened runtime; the framework itself is a library and carries no runtime flag.
FW="$APP/Contents/Frameworks/Sparkle.framework"
[ -d "$FW" ] || { echo "Sparkle.framework is missing from the app" >&2; exit 1; }
for part in "$FW" "$FW/Versions/B/Autoupdate" "$FW/Versions/B/Updater.app" \
  "$FW/Versions/B/XPCServices/Installer.xpc" "$FW/Versions/B/XPCServices/Downloader.xpc"; do
  codesign --verify --strict "$part"
  PARTINFO="$(codesign -dv "$part" 2>&1)"
  [ "$part" = "$FW" ] || [[ "$PARTINFO" == *"(runtime)"* ]] ||
    { echo "$part: hardened runtime missing" >&2; exit 1; }
  [ "$(sed -n 's/^TeamIdentifier=//p' <<<"$PARTINFO")" = "$TEAM" ] ||
    { echo "$part is not signed by the app's team ($TEAM)" >&2; exit 1; }
done
codesign --verify "$DMG"

mkdir -p "$OUT"
cp "$DMG" "$FINAL"

if [ -n "$NOTARY" ]; then
  step "Notarize via $(basename "$NOTARY") (profile $PROFILE)"
  bash "$NOTARY" submit "$FINAL" --keychain-profile "$PROFILE" --wait --timeout 30m
else
  step "Notarize via xcrun notarytool (profile $PROFILE)"
  xcrun notarytool submit "$FINAL" --keychain-profile "$PROFILE" --wait --timeout 30m
fi

step "Staple and verify"
xcrun stapler staple "$FINAL"
DMGCHECK="$(spctl -a -vv -t open --context context:primary-signature "$FINAL" 2>&1)"; echo "$DMGCHECK"
[[ "$DMGCHECK" == *"Notarized Developer ID"* ]]
MNT="$(hdiutil attach -readonly -nobrowse "$FINAL" | awk -F'\t' '/\/Volumes\//{print $NF}')"
trap 'hdiutil detach -quiet "$MNT" 2>/dev/null || true' EXIT
APPCHECK="$(spctl -a -vv "$MNT/FootageFix.app" 2>&1)"; echo "$APPCHECK"
[[ "$APPCHECK" == *"Notarized Developer ID"* ]]
hdiutil detach -quiet "$MNT"; trap - EXIT

(cd "$OUT" && shasum -a 256 "$(basename "$FINAL")")
echo "Done: $FINAL"
