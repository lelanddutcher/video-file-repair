#!/bin/bash
# Build the small LGPL ffmpeg and ffprobe that the desktop app ships as Tauri sidecars.
#
# Why: the app checks every repair by decoding it with ffmpeg (`docs/design/pipeline.md` §5).
# Most users have no ffmpeg, so the app carries its own. The build is decode-only: no encoders
# except the two the `-f null` output needs and the JPEG encoder for the result screen's preview
# frames, no network, no GPL or non-free code. The license
# duties are in `docs/dev/ffmpeg-bundling.md`.
#
# Usage: scripts/build-ffmpeg.sh <target> [out-dir]
#        scripts/build-ffmpeg.sh sources <out-dir>
#
#   <target>   aarch64-apple-darwin | x86_64-apple-darwin | universal-apple-darwin
#              x86_64-pc-windows-msvc  (cross-built with mingw-w64 from macOS or Linux)
#   out-dir    default: app/src-tauri/binaries
#   sources    copy the checked FFmpeg and dav1d tarballs and this script to <out-dir>, for the
#              release assets that meet the LGPL's source duty. Builds nothing.
#
# Output, named the way Tauri's `externalBin` expects:
#   <out-dir>/ffmpeg-<target>[.exe]  <out-dir>/ffprobe-<target>[.exe]
#
# Needs: curl, a C compiler, make, nasm, meson, ninja, pkg-config. Windows also needs
# x86_64-w64-mingw32-gcc. Work files go to $FFMPEG_WORK (default: target/ffmpeg-build).
# Run heavy builds at background priority on a shared machine: `taskpolicy -b scripts/...`.
set -euo pipefail

FFMPEG_VERSION=9.1
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
DAV1D_VERSION=1.5.4
DAV1D_SHA256=686616b7c69eb88d44459391ab25cac13b6647a3b288835c5784e71c1514a5c5
MACOS_MIN=11.0 # matches bundle.macOS.minimumSystemVersion in tauri.conf.json

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET="${1:?usage: build-ffmpeg.sh <target> [out-dir]}"
OUT="${2:-$ROOT/app/src-tauri/binaries}"
WORK="${FFMPEG_WORK:-$ROOT/target/ffmpeg-build}"
JOBS="${JOBS:-$( (sysctl -n hw.ncpu 2>/dev/null || nproc) | head -1)}"

# The notices file must describe the build this script makes.
grep -q "FFmpeg $FFMPEG_VERSION" "$ROOT/THIRD_PARTY_NOTICES.md" ||
  { echo "THIRD_PARTY_NOTICES.md does not name FFmpeg $FFMPEG_VERSION; update it" >&2; exit 1; }

# Decode-only component list. Keep it in step with the configure line in
# THIRD_PARTY_NOTICES.md and docs/dev/ffmpeg-bundling.md.
COMPONENTS=(
  --disable-everything --disable-autodetect --disable-network --disable-doc
  --disable-debug --disable-ffplay --disable-avdevice
  --disable-shared --enable-static --enable-libdav1d
  --enable-protocol=file,pipe
  --enable-demuxer=mov,mxf,h264,hevc,obu,aac,ac3,eac3,mp3,wav
  --enable-demuxer=matroska,avi,mpegts,mpegps,mpegvideo,asf,flv,ogg,dv,m4v,h263,ivf
  --enable-muxer=null,image2pipe
  --enable-encoder=wrapped_avframe,pcm_s16le,mjpeg,rawvideo
  --enable-decoder=h264,hevc,prores,libdav1d,mpeg2video,mpeg4,mjpeg,dnxhd
  --enable-decoder=vp8,vp9,dvvideo,cfhd,mpeg1video,h263,flv,theora,vc1,wmv1,wmv2,wmv3
  --enable-decoder=msmpeg4v1,msmpeg4v2,msmpeg4v3
  --enable-decoder=aac,ac3,eac3,opus,mp3,alac,flac
  --enable-decoder=vorbis,mp1,mp2,wmav1,wmav2,amrnb,amrwb,pcm_dvd,pcm_bluray
  --enable-decoder=pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be
  --enable-decoder=pcm_f32le,pcm_f32be,pcm_f64le,pcm_f64be,pcm_alaw,pcm_mulaw,pcm_u8,pcm_s8
  --enable-parser=h264,hevc,av1,aac,ac3,opus,mpegaudio,mpegvideo,mpeg4video,mjpeg,dnxhd,prores
  --enable-parser=vp8,vp9,vc1,h263,flac,vorbis
  --enable-filter=null,anull,format,aformat,aresample,scale,trim,atrim
)

fetch() { # name url sha256
  local f="$WORK/src/$1"
  mkdir -p "$WORK/src"
  if [ ! -f "$f" ]; then
    curl -sSfL --retry 3 -o "$f.part" "$2"
    mv "$f.part" "$f"
  fi
  echo "$3  $f" | shasum -a 256 -c - >/dev/null ||
    { echo "checksum mismatch for $1" >&2; rm -f "$f"; exit 1; }
}

unpack() { # tarball dir
  rm -rf "$2"
  mkdir -p "$2"
  tar -xJf "$1" -C "$2" --strip-components 1
}

# build_one <arch-triple> <prefix>: dav1d, then ffmpeg, installed into <prefix>.
build_one() {
  local triple="$1" prefix="$2" b="$WORK/build-$1"
  local cross=() meson_cross=() cflags="" ldflags="" exe=""
  mkdir -p "$b"
  case "$triple" in
    aarch64-apple-darwin | x86_64-apple-darwin)
      local arch="${triple%%-*}"; [ "$arch" = aarch64 ] && arch=arm64
      cflags="-arch $arch -mmacosx-version-min=$MACOS_MIN"
      ldflags="$cflags"
      export MACOSX_DEPLOYMENT_TARGET="$MACOS_MIN"
      if [ "$arch" != "$(uname -m)" ]; then
        cat >"$b/meson-cross.txt" <<EOF
[binaries]
c = ['cc', '-arch', '$arch']
ar = 'ar'
strip = 'strip'
nasm = 'nasm'
[built-in options]
c_args = ['-mmacosx-version-min=$MACOS_MIN']
c_link_args = ['-mmacosx-version-min=$MACOS_MIN']
[host_machine]
system = 'darwin'
cpu_family = '$([ "$arch" = arm64 ] && echo aarch64 || echo x86_64)'
cpu = '$arch'
endian = 'little'
EOF
        meson_cross=(--cross-file "$b/meson-cross.txt")
        cross=(--enable-cross-compile --target-os=darwin --arch="$arch")
      else
        export CFLAGS="$cflags" LDFLAGS="$ldflags"
      fi
      ;;
    x86_64-pc-windows-msvc)
      exe=.exe
      cat >"$b/meson-cross.txt" <<EOF
[binaries]
c = 'x86_64-w64-mingw32-gcc'
ar = 'x86_64-w64-mingw32-ar'
strip = 'x86_64-w64-mingw32-strip'
windres = 'x86_64-w64-mingw32-windres'
nasm = 'nasm'
[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
EOF
      meson_cross=(--cross-file "$b/meson-cross.txt")
      # -static: no libgcc or winpthread DLLs next to the exe.
      cross=(--enable-cross-compile --target-os=mingw32 --arch=x86_64
        --cross-prefix=x86_64-w64-mingw32- --disable-pthreads --enable-w32threads)
      ldflags="-static"
      ;;
    *) echo "unknown target $triple" >&2; exit 1 ;;
  esac

  unpack "$WORK/src/dav1d-$DAV1D_VERSION.tar.xz" "$b/dav1d"
  meson setup "$b/dav1d/build" "$b/dav1d" ${meson_cross[@]+"${meson_cross[@]}"} \
    --prefix="$prefix" --libdir=lib --buildtype=release --default-library=static \
    -Denable_tools=false -Denable_tests=false -Denable_examples=false >"$b/dav1d.log"
  ninja -C "$b/dav1d/build" -j "$JOBS" install >>"$b/dav1d.log"

  unpack "$WORK/src/ffmpeg-$FFMPEG_VERSION.tar.xz" "$b/ffmpeg"
  (
    cd "$b/ffmpeg"
    # A neutral --prefix: ffmpeg embeds its configure line (`ffmpeg -buildconf`), and the
    # binaries are copied out of the build folder, never installed.
    PKG_CONFIG_LIBDIR="$prefix/lib/pkgconfig" ./configure --prefix=/usr/local \
      --pkg-config=pkg-config --pkg-config-flags=--static \
      ${cflags:+--extra-cflags="$cflags"} ${ldflags:+--extra-ldflags="$ldflags"} \
      ${cross[@]+"${cross[@]}"} "${COMPONENTS[@]}" >"$b/ffmpeg-configure.log" ||
      { tail -30 ffbuild/config.log >&2; exit 1; }
    make -j "$JOBS" >"$b/ffmpeg.log"
  )
  mkdir -p "$prefix/bin"
  for t in ffmpeg ffprobe; do # the stripped copies of ffmpeg_g and ffprobe_g
    cp "$b/ffmpeg/$t$exe" "$prefix/bin/$t$exe"
    if LC_ALL=C grep -q "$WORK" "$prefix/bin/$t$exe"; then
      echo "$t$exe contains the local build path $WORK" >&2; exit 1
    fi
  done
  unset CFLAGS LDFLAGS MACOSX_DEPLOYMENT_TARGET
}

fetch "ffmpeg-$FFMPEG_VERSION.tar.xz" \
  "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz" "$FFMPEG_SHA256"
fetch "dav1d-$DAV1D_VERSION.tar.xz" \
  "https://downloads.videolan.org/pub/videolan/dav1d/$DAV1D_VERSION/dav1d-$DAV1D_VERSION.tar.xz" \
  "$DAV1D_SHA256"

mkdir -p "$OUT"
case "$TARGET" in
  sources)
    cp "$WORK/src/ffmpeg-$FFMPEG_VERSION.tar.xz" "$WORK/src/dav1d-$DAV1D_VERSION.tar.xz" "$OUT/"
    cp "$0" "$OUT/build-ffmpeg.sh"
    ls -l "$OUT/ffmpeg-$FFMPEG_VERSION.tar.xz" "$OUT/dav1d-$DAV1D_VERSION.tar.xz" "$OUT/build-ffmpeg.sh"
    exit 0
    ;;
  universal-apple-darwin)
    for t in aarch64-apple-darwin x86_64-apple-darwin; do build_one "$t" "$WORK/prefix-$t"; done
    # A universal `cargo tauri build` compiles each architecture on its own, and Tauri's build
    # step looks for that architecture's sidecar; the bundle then takes the universal file.
    for bin in ffmpeg ffprobe; do
      lipo -create -output "$OUT/$bin-$TARGET" \
        "$WORK/prefix-aarch64-apple-darwin/bin/$bin" "$WORK/prefix-x86_64-apple-darwin/bin/$bin"
      for t in aarch64-apple-darwin x86_64-apple-darwin; do
        cp "$WORK/prefix-$t/bin/$bin" "$OUT/$bin-$t"
      done
    done
    ;;
  *-apple-darwin)
    build_one "$TARGET" "$WORK/prefix-$TARGET"
    for bin in ffmpeg ffprobe; do cp "$WORK/prefix-$TARGET/bin/$bin" "$OUT/$bin-$TARGET"; done
    ;;
  x86_64-pc-windows-msvc)
    build_one "$TARGET" "$WORK/prefix-$TARGET"
    for bin in ffmpeg ffprobe; do cp "$WORK/prefix-$TARGET/bin/$bin.exe" "$OUT/$bin-$TARGET.exe"; done
    ;;
  *) echo "unknown target $TARGET" >&2; exit 1 ;;
esac
chmod 755 "$OUT"/ff*-*
ls -l "$OUT"/ff*-*
