# Rust learnings (macOS)

A practical log for agents who port the owner's tools to Rust on macOS. It is based on
building `footagefix`, the Canon `.DAT` repair core and CLI. Short notes, most useful first.

## Toolchain

- Rust comes from `rustup`. It installs `cargo`, `rustc`, `clippy` and `rustfmt` in
  `~/.cargo/bin`. Check with `cargo --version` and `rustup component list --installed`.
- This repo was built with Rust 1.94 (stable). The workspace sets `rust-version = "1.85"`,
  the first version with the 2024 edition.
- No Xcode project is needed. The Xcode command-line tools provide the linker.
- `int_roundings` (for example `i64::div_ceil`) is still unstable for signed integers.
  `u64::div_ceil` is stable. Clippy suggests `div_ceil` for unsigned code; use it there.

## Workspace layout

- Root `Cargo.toml` is a workspace only. It lists the members and shares the version,
  edition, license and dependency versions (`[workspace.package]`, `[workspace.dependencies]`).
- `crates/footagefix-core` is the library. All logic lives here.
- `crates/footagefix` is the CLI binary. It only parses arguments and prints. A GUI (Tauri) will be
  a third member that depends on the core, so keep the CLI thin.
- Commit `Cargo.lock`. The workspace builds a binary, and the lock file makes builds repeatable.
- `target/` is ignored by `.gitignore`.

## Crates chosen and why

| Crate | Why |
|---|---|
| `clap` (derive) | Standard CLI parser. `conflicts_with` and `required_unless_present` express "either `--reference` or `--reference-dir`". |
| `serde` + `serde_json` | Progress events and results become JSON lines with `#[serde(tag = "event")]`. One enum serves both the CLI and a future GUI. |
| `thiserror` | Gives each error a friendly `Display` message without boilerplate. |
| `tempfile` (dev only) | Temporary folders in tests. |

Not used, on purpose:

- **No MP4 crate** (`mp4-atom`, `mp4`). The repair copies almost every box verbatim and rebuilds
  only a few tables. A 200-line box tree (`mp4/atom.rs`) was simpler than mapping a full typed
  model, and it can never drop an unknown Canon box by accident.
- **No bit-reader or HEVC crate.** The slice-header fields we need fit in ~300 lines and are easy
  to test.
- **No `anyhow`** in the core. Library errors are a typed enum so a GUI can match on them.

## Reading huge files

- Use positional reads, not a shared cursor. `std::os::unix::fs::FileExt::read_at` on macOS and
  Linux, `std::os::windows::fs::FileExt::seek_read` on Windows. Wrap both behind one trait
  (`read_at.rs`) and implement the same trait for `[u8]` so unit tests run on in-memory data.
- `read_at` may return fewer bytes than asked. Loop until the buffer is full (`read_exact_at`).
- Scanning for a magic value: probe the expected position first with a 4-byte read. Only fall
  back to block scanning when the probe fails. A naive 1 MiB read per group multiplied the I/O
  for small audio groups.
- Copy large payloads with an 8 MiB buffer and `write_all`. An 80 GB copy is limited by the disk,
  not the code.
- Open inputs with `File::open` only (read-only). Create outputs with
  `File::options().write(true).create_new(true)` so nothing is ever clobbered. Write to a hidden
  temp file next to the output and `rename` on success; delete the temp file on failure.
- Call `sync_all()` before the rename.

## Testing against large media

- Media never goes into git. Synthetic data covers the logic; real files cover reality.
- Unit tests sit next to the code (`#[cfg(test)] mod tests`). They build tiny `repi` streams in
  memory: clean, padded, truncated, damaged header, misaligned samples.
- Integration tests live in `crates/footagefix-core/tests/`. Shared builders go in
  `tests/common/mod.rs` (a folder, so Cargo does not treat it as its own test).
- Tests that need real media are gated on environment variables and return early when unset,
  so `cargo test` stays fast and green everywhere:
  - `FOOTAGEFIX_SCAN_GENERAL=<folder>`: scans the damaged copies of the general corpus.
  - The Canon corpus tests moved with the shared engine (`crates/canon-dat/tests/` in
    `dat-file-repair`; `DATFIX_CORPUS`, `DATFIX_REF`).
- Run media tests with `--release`. Debug builds are 10–50× slower at byte crunching.
- Use `-- --nocapture` to see `eprintln!` progress from tests.
- `cargo test --release` builds the test binaries but **does not rebuild the CLI binary**. Run
  `cargo build --release` before using `target/release/<bin>` by hand, or you test stale code.
- Verify outputs with ffmpeg tools:
  - `ffprobe -v error -count_frames -select_streams v:0 -show_entries stream=nb_read_frames -of csv=p=0 out.mp4`
  - `ffmpeg -v error -i out.mp4 -f null -` must print nothing.
  - `ffprobe -show_entries stream=index,codec_type,duration_ts,time_base` for durations.
  - Extract frames with `ffmpeg -ss <t> -i out.mp4 -frames:v 1 -vf scale=1024:-1 x.jpg` and
    look at them.
- A healthy clip is the best oracle. Running our analysis on the camera's own samples and
  comparing with the camera's own tables caught a keyframe rule difference that synthetic tests
  could not.

## Dev loop

```sh
cargo build                                  # debug build
cargo test                                   # unit + integration tests (media tests skip)
cargo clippy --all-targets -- -D warnings    # lints, warnings are errors
cargo fmt                                    # format; CI runs `cargo fmt --check`
cargo build --release                        # optimized binary in target/release/
```

- Run `cargo fmt` before `clippy`; it rewrites files and saves a round trip.
- Clippy lints met here: `manual_range_contains` (write `(a..=b).contains(&x)`), unused functions
  after refactors (`dead_code` is an error under `-D warnings`).
- A test-helper module used by only some test files needs `#![allow(dead_code)]`.

## MP4 box writing

- A box is `u32 size | 4-byte type | payload`. Size 1 means a 64-bit size follows; size 0 means
  "to end of file" (Canon `.DAT` files start with a size-0 `mdat`).
- Always write `co64` (64-bit chunk offsets). It costs 4 extra bytes per chunk and removes the
  4 GiB limit.
- Write `mdat` with the 16-byte large header so payloads above 4 GiB work.
- `mvhd`, `tkhd` and `mdhd` have version 0 (32-bit times/durations) and version 1 (64-bit).
  Parse both into one struct and re-emit version 1 only when a value no longer fits.
- Build the `moov` twice: once to learn its size, then with the real chunk offsets. The size does
  not depend on offset values because `co64` entries are fixed width.
- `ctts` version 0 offsets cannot be negative. Shift all offsets up by the largest "display
  before decode" distance and put the same shift into the edit list (`elst` media time). Canon
  does exactly this (one frame at 119.88p).
- Drop sample-table boxes you cannot rebuild correctly (`sdtp`, `sgpd`, `sbgp`) instead of
  copying stale ones. Report what was dropped.
- Keep the reference's `stsd` (codec settings) byte for byte. Canon video has no in-band
  parameter sets; the decoder needs `hvcC`/`avcC` from the reference.

## Canon-specific gotchas

- Not all Canon video samples are packed. R3 (`CAEP`) pads each video sample to an 8-byte file
  offset; R5 Mark II (`XFVC`) packs them. Detect it per group: for each candidate alignment,
  check that the NAL length prefixes of **every** sample add up exactly to its size. Checking
  only the first few samples let a wrong alignment pass by chance.
- Padded samples are not contiguous, so each becomes its own chunk (Canon's own R3 files use one
  sample per chunk).
- Older bodies store a PCM group as one big sample (96096 bytes = 24024 stereo 16-bit frames).
  MP4 wants one sample per audio frame; split it to match the reference's `stsz`.
- A finished Canon MP4 still contains the `repi` groups inside its `mdat`. Walking them gives a
  fingerprint of the recording mode (streams, samples per group). Comparing it with the `.DAT`
  rejects references from another frame rate or audio setting.
- Canon lists only IDR frames in `stss`. CRA frames followed by RASL pictures are not listed,
  because those leading pictures cannot be decoded when playback starts at the CRA.
- Files copied by a mirroring job can arrive with mode `070` (no owner read). Reads fail with
  "Permission denied" until the mirror's final `chmod 444` runs.

## Desktop app (Tauri)

### What Tauri is

Tauri builds a desktop app from two parts. A Rust program (the "backend") opens a native window.
The window shows a web page (the "frontend") that the system web view draws: WebKit on macOS,
WebView2 on Windows. No browser engine ships inside the app, so the `.dmg` is about 6 MB.

The page calls Rust functions marked `#[tauri::command]` with `invoke("name", { args })`. Rust
sends progress back through a `tauri::ipc::Channel`, which the page creates and passes as an
argument.

### Layout

| Path | Holds |
|---|---|
| `app/ui/` | The page, in Rust (Leptos, WebAssembly), built by Trunk. Until 2026-12-02 it was TypeScript (`app/src/`); see "Rust front-end" below. |
| `app/src-tauri/src/engine.rs` | The only module that calls `footagefix-core`. Converts engine results and errors into plain-words types. Fix this file when the engine API changes. |
| `app/src-tauri/src/commands.rs` | The commands. Each moves slow work to `spawn_blocking`, keeps cancel flags and cached `.DAT` indexes. |
| `app/src-tauri/src/lib.rs` | Builds the app, registers plugins and commands, handles window close. |
| `app/src-tauri/tauri.conf.json` | Product name, window, bundle and signing settings. |
| `app/src-tauri/capabilities/default.json` | What the page may call (Tauri v2 denies everything not listed). |
| `app/src-tauri/tests/engine_media.rs` | Real-media tests of the engine layer, gated on environment variables. |

The app's name is `productName` in `tauri.conf.json`. The window title and page heading read it at
start-up, so a rename is a one-line change (plus `identifier` if the bundle id should change).

### Commands

```sh
cd app
npm ci                                   # once; installs Vite, TypeScript and the Tauri JS API
cargo tauri dev                          # runs Vite and the app with hot reload of the page
npm run typecheck                        # TypeScript check
cargo tauri build --bundles app          # quick release .app for this Mac only
cargo tauri build --target universal-apple-darwin   # .app + .dmg for Apple Silicon and Intel
```

- The universal build needs both Rust targets: `rustup target add x86_64-apple-darwin`.
- Outputs land in the workspace `target/`, for example
  `target/universal-apple-darwin/release/bundle/dmg/FootageFix_0.1.0_universal.dmg`.
- The app is a workspace member but not a `default-members` entry. Plain `cargo build`, `test`
  and `clippy` at the root skip it, because it needs `app/dist` (the built page) and, on Linux,
  WebKitGTK. Check it with `cargo clippy -p footagefix-app --all-targets -- -D warnings` after
  `npm run build`.
- Media tests: `FOOTAGEFIX_APP_DAT=<.DAT> FOOTAGEFIX_APP_REFS=<folder> FOOTAGEFIX_APP_OUT=<folder>
  [FOOTAGEFIX_APP_BIG_DAT=<multi-GB .DAT>] cargo test --release -p footagefix-app -- --nocapture`.

### Gotchas met

- **Versions must match.** `tauri build` refuses to run when the npm packages
  (`@tauri-apps/api`, `plugin-dialog`, `plugin-opener`) are on a different minor version than the
  Rust crates. The workspace `rust-version = "1.85"` makes Cargo pick the newest crate versions
  that support Rust 1.85 (tauri 2.11), which are older than the newest npm packages. Pin the npm
  packages with `~` to the same minor. Check with `cargo tree -p footagefix-app -d` and
  `npm ls`.
- **Clippy `result_large_err`.** A rich error struct (title, message, next step, reasons) trips
  this lint. The app allows it at crate level; errors are rare and become JSON.
- **Long work must leave the main thread.** A command that blocks freezes the window. Use
  `async fn` commands plus `tauri::async_runtime::spawn_blocking`.
- **Cancel = shared `AtomicBool`.** The engine checks it about every 8 MB and deletes its
  temporary file. Closing the window during a repair sets every flag and waits (up to 15 s) for
  jobs to finish before the process exits. A forced kill (`kill`, Activity Monitor) still leaves
  a hidden `.<name>.footagefix-partial` file next to the output.
- **Drag and drop gives real paths only through Tauri.** HTML5 drop events in the web view do
  not carry file paths. Use `getCurrentWebview().onDragDropEvent`.
- **The web view cannot be clicked by test tools on macOS** (WKWebView has no WebDriver). The app
  reads `FOOTAGEFIX_DEV_AUTORUN` (JSON: `dats`, `reference`, `outDir`, `repair`, `cancelAfterMs`,
  `scrollY`) and drives its own UI, then prints `FOOTAGEFIX_DEV_REPORT <json>` to stdout.
  `FOOTAGEFIX_DEV_THEME=light|dark` forces the theme. Window screenshots: find the window id with
  `CGWindowListCopyWindowInfo` (a 10-line Swift program) and run `screencapture -x -o -l <id>`.

### Signing and notarization (macOS: done, 2026-11-26)

Run `scripts/release-macos.sh [out-dir]` on a Mac from a GUI-session shell. It:

1. Builds the universal app with `APPLE_SIGNING_IDENTITY` (required; a "Developer ID
   Application: …" identity in the login keychain). Tauri signs the app with the hardened
   runtime and signs the `.dmg`.
2. Notarizes with `xcrun notarytool` and the keychain profile in `FOOTAGEFIX_NOTARY_PROFILE`
   (required). `FOOTAGEFIX_NOTARYTOOL` can name a wrapper script that takes the same arguments, for
   example one that runs `notarytool` on another machine that holds the credential.
3. Staples and checks `spctl` says `Notarized Developer ID` for the `.dmg` and the app.

`scripts/release-local.sh --sign` runs this script in place of its unsigned macOS build
(`docs/dev/releasing.md`).

Gotchas: the app binary inside the bundle is `Contents/MacOS/footagefix-app`, not `FootageFix`. A first
notarization takes about a minute. Test a notarized build with the quarantine flag set
(`xattr -w com.apple.quarantine "0081;<hex time>;Safari;" FootageFix.app`) to see what a downloader sees.

Windows:

1. Buy a code-signing certificate (OV or EV), or use Azure Trusted Signing.
2. Put its thumbprint in `bundle.windows.certificateThumbprint` and set a `timestampUrl`
   (for example `http://timestamp.digicert.com`), or configure `bundle.windows.signCommand`
   for Azure Trusted Signing.
3. Install the certificate on the build machine (a CI step imports it from a secret).

## Engine v2: repair without a matching reference

Notes from adding the profile bank, hybrid references and damage handling.

### Canon facts learned on the way

- **Padding is on the size, not the offset.** In family B (`CAEP` + LPCM) the video data
  starts at 4 mod 8, so "align each sample to an 8-byte file offset" puts every frame 4 bytes
  off and the NAL check fails. Sample `i + 1` starts `round_up(size_i, 8)` after sample `i`.
  Family A hid the bug because its data happens to start at 0 mod 8.
- **`tmcd` is time of day.** The first timecode counter divided by the frame rate is the
  local time when recording started (it matched the file name `H010203_040506` to the
  second). It is a 32-bit frame count, so it measures lost frames exactly.
- **The record frame counter is 7 bits** (byte `0x54` of each 128-byte record, `& 0x7f`). It
  wraps every 128 frames; combine it with a byte-count estimate to pick the wrap.
- **The `moov` `uuid` box holds a JPEG thumbnail with Exif** (`CNTH`), and `udta/loci` holds
  GPS. Never ship either; the profile bank strips them.
- **Video settings do not depend on the audio mode.** An R5 Long-GOP AAC clip's `hvcC`
  decoded R5 All-Intra LPCM `.DAT` frames cleanly. All Canon 4K 4:2:2 10-bit HEVC bodies in
  the corpus share the same SPS/PPS fields; a full slice-header parse cannot tell R3 from
  R5 Mark II, so the body code from the records is part of the profile key.
- **Profiles that differ only in VUI** (colour tags) or in the `tkhd` matrix (rotation)
  decode identically. Reset the matrix at harvest; group the rest by parsed SPS/PPS fields.

### Techniques

- **Verify settings by parsing to the end of the slice header.** A wrong SPS/PPS almost
  never lands on `byte_alignment()` (a 1 bit, then zeros). With wavefronts (WPP), the entry
  point count must equal CTB rows - 1 for a one-slice picture; slice addresses must be inside
  the picture. Reading 4 KiB per slice NAL is enough for the entry point table.
- **Embed data with `include_str!` + `serde_json`.** The bank is ~40 KB of JSON with hex
  strings; diffs stay reviewable and a unit test checks every entry still parses and holds no
  `uuid`/`loci`/`CNTH`.
- **A virtual offset for inserted data.** Silence chunks point at a zero block appended after
  the copied payload. Give them the `.DAT` offset `copy_end`; the same offset shift as every
  other chunk then lands them on the zero block.
- **Lost video frames: stretch the previous frame's `stts` delta**, do not invent frames.
  Later frames keep their time, the picture holds over the gap.
- **Testing sync: compare two repairs.** Repair a clean copy and a damaged copy; map every
  output sample back to its `.DAT` offset and assert the decode time is the same in both.
  It checks every track at once, with no media knowledge in the test.
- `Result::unwrap_err()` needs `T: Debug`. For results holding big structs, use
  `let Err(e) = ... else { panic!() };` instead of deriving `Debug` everywhere.
- Shell: `scp` with a remote path in escaped quotes fails under the SFTP protocol ("No such
  file"). `ssh host "cat \"$path\"" > file` works.

## App on engine v2

Notes from moving the desktop app onto the reference-free engine.

### API shape that worked for a GUI

- **Two texts per error.** `Error`'s `Display` stays technical (paths, offsets, codec names).
  `Error::user_message()` returns a title, a message, a next step and plain reasons. The CLI
  prints the user message first and the technical text under `details:`; the app shows the
  technical text behind a "Details" disclosure. One source of words keeps the CLI and the app
  saying the same thing.
- **Reasons are pairs.** A clip that does not fit gets a `Reason { user, detail }`. Producing
  both where the check happens is easier than translating jargon afterwards with string
  matching.
- **Search returns verdicts, not just a winner.** `search_references` lists every clip it
  checked (fits, video only, skipped + reason) and the chosen one. The app shows "N clips
  checked" with a reason per clip, and the fallback note ("None of the 4 clips in the folder
  “100CANON” matches this file") comes from the same data.
- **Reuse the index.** `RepairOptions::index` takes the index `inspect_with` returned. A 38 GB
  file's walk takes about 40 s; the app reads it once when the file is added. The engine
  ignores a cached index whose file size no longer matches the file.
- **Stale temp files.** A killed repair leaves `.<name>.footagefix-partial`. A running repair writes
  continuously, so "not modified for 60 s" separates a dead file from a live one.
  `remove_partials` refuses any name that is not a temp-file name.

### Gotchas met

- **`window.set_theme()` does not reach the page on macOS.** It changes the title bar, but
  WKWebView's `prefers-color-scheme` keeps following the system. Force the page theme with a
  `data-theme` attribute on `<html>` and write the dark tokens twice:
  `@media (prefers-color-scheme: dark) { :root:not([data-theme="light"]) {…} }` and
  `:root[data-theme="dark"] {…}`.
- **Testing system light mode.** `osascript -e 'tell application "System Events" to tell
  appearance preferences to set dark mode to false'` switches the whole Mac; set it back
  afterwards.
- **A drive root is not a camera card.** Treating every `/Volumes/<disk>` as a card made a
  `.DAT` on a 14 TB work disk scan the whole disk. Only folders with `DCIM`, `XFVC`,
  `PRIVATE` or `CONTENTS` count as a card.
- **The video edit list must come from the rebuilt tables.** Copying the reference's `elst`
  media time onto an All-Intra repair (no reordering) shifted playback by one frame, and
  players dropped a frame. Use `shift_frames × sample_delta` for video always.
- **`count_frames` on 4K ALL-I files decodes every frame.** Checking a few GB takes minutes;
  run it in the background.
- **The `.dmg` step fails in a session without Finder automation rights.** `bundle_dmg.sh`
  runs an AppleScript that lays out the Finder window. Without permission it fails and leaves
  `bundle/macos/rw.*.dmg`. `CI=true cargo tauri build --target universal-apple-darwin` skips
  that script; the `.dmg` is plain but valid (`hdiutil verify`).
- **On macOS 27, `SetFile` fails on a mounted disk image.** `bundle_dmg.sh` gives the volume
  its icon with `SetFile -c icnC .VolumeIcon.icns` and `SetFile -a C <volume>`. Both stop with
  `ERROR: Unexpected Error. (-1401)`, and the `.dmg` step fails (the real error shows only with
  `cargo tauri build --verbose`). `scripts/release-local.sh` and `scripts/release-macos.sh` put
  `scripts/setfile-shim` first on `PATH` for `tauri build`: its `SetFile` runs the real one
  and, when one of those two calls fails, writes the same Finder information with `xattr`.

## Keep the local toolchain current (2026-11-26)

CI installs the latest stable Rust. This Mac had 1.94 while CI had 1.100, so a new clippy lint
(`needless_range_loop`) failed CI but passed locally. Run `rustup update stable` before a work session,
or the local `cargo clippy` will not match CI.

## Hardening: fuzzing, failing cards, drives

Notes from making the engine survive hostile input and hostile environments. The fuzz crate and
`fuzz_smoke.rs` are now with the shared engine, in `crates/canon-dat/` of `dat-file-repair`.

### Fuzzing with cargo-fuzz

- `cargo-fuzz` drives libFuzzer. It needs a nightly toolchain:
  `rustup toolchain install nightly --profile minimal` and `cargo install cargo-fuzz --locked`
  (about 2 minutes together). Stable builds never see it.
- The fuzz crate lives in `crates/canon-dat/fuzz/` with its own `[workspace]`, so the main
  workspace ignores it. Its `.gitignore` keeps `corpus/`, `artifacts/`, `logs/` and `target/`
  out of git. Seeds cut from real media stay on the media disk, never in git.
- Run one target: `cargo +nightly fuzz run repi_walk fuzz/corpus/repi_walk <seed dir> --
  -max_total_time=900 -max_len=4194304 -rss_limit_mb=3072 -malloc_limit_mb=2048 -timeout=20`
  from `crates/canon-dat`. `-malloc_limit_mb` turns a huge allocation into a reported crash
  instead of a slow swap; `-timeout` turns a hang into one.
- Reproduce a crash: `cargo +nightly fuzz run <target> fuzz/artifacts/<target>/crash-<hash>`.
- Fuzz builds keep debug assertions, so integer overflow panics. Release builds wrap
  silently, which hides the bug and produces garbage. Fuzz or test in debug to catch them.
- Every input is "untrusted": sizes read from the file must be checked against the bytes
  left (`size > len - pos`, never `pos + size > len`, which overflows for a 64-bit size), and
  allocations must grow with the data found, not with a count the file claims
  (`Vec::with_capacity(count.min(1 << 20))`).
- Exp-Golomb `ue(v)` can code values up to 2^32 - 2. Any later `+ 1`, `* 16` or `as i32`
  overflows. Rejecting codes of 2^31 and up in the bit reader, plus spec range checks on the
  few fields that matter (picture size, POC deltas), removed a whole class of panics.
- Recursion on nested boxes needs a depth limit; a 100,000-deep `trak` chain is 800 KB.
- A fuzz target over the whole pipeline needs the pipeline to run on bytes in memory. Split
  "plan" (everything up to the bytes to write) from "write" and make the plan generic over
  `ReadAt`. The same split made the failing-card second pass easy.
- To let the fuzzer mutate two inputs at once (a `.DAT` and a reference clip), give the
  input a small header: `REF1` + u32 length + clip + `.DAT`.
- Keep a stable `cargo test` stand-in (`tests/fuzz_smoke.rs`): a fixed-seed xorshift
  mutator over synthetic files hits the same entry points in a few seconds, so CI catches
  regressions without nightly.

### Failing cards

- A failing SD/CFexpress card returns `EIO` (raw OS error 5) for unreadable sectors. A
  removed card returns other errors (`ENXIO`, `ENOENT`). Only skip the first kind.
- Mark unreadable regions in 64 KiB blocks and double the skip on consecutive failures (up
  to 16 MiB), as ddrescue's first pass does. Each failed read can take seconds on a real
  card; one read per sector would take hours over a dead region.
- Never re-read a region known to be bad; return zeros for it.
- Stop when a quarter of the file is unreadable: the card is gone, and a "repair" made of
  zeros helps nobody.
- A bad region found while copying the payload means the tables already point at zeros.
  Plan again around it and write a second file, reading the payload back from the first
  output instead of from the card. Name that file like any other temp file
  (`.<name>.pass1.footagefix-partial`), so the stale-file cleanup finds it after a crash.
- Simulate a failing card with an in-memory `ReadAt` that returns
  `io::Error::from_raw_os_error(5)` (23 on Windows) inside chosen ranges.

### Output drives

- FAT32 cannot hold a file of 4 GiB or more; the write fails at exactly 4 GiB with `EFBIG`
  (`ErrorKind::FileTooLarge`). Detect the file system up front: `statfs` `f_fstypename` is
  `msdos` on macOS; Linux reports `f_type` 0x4d44; Windows `GetVolumeInformationW` returns
  `FAT32`. The `libc` and `windows-sys` crates give the calls; gate them with
  `#[cfg(target_os = ...)]` and `[target.'cfg(windows)'.dependencies]`.
- `statfs` field widths differ between platforms (`u32` on some), so a cast that is needless
  on macOS is needed elsewhere. Allow `clippy::unnecessary_cast` on that function only.
- Probe that the output folder accepts files by creating and deleting a small file before a
  long job. It catches locked cards, read-only shares and missing folders in milliseconds.
- File names are limited to 255 bytes. A hidden temp name built as `.<name>.footagefix-partial`
  can pass the limit when the user's name is long; shorten on a `char` boundary and add a
  short hash so two long names stay distinct.
- Rust's standard library adds the `\\?\` prefix for long absolute paths on Windows by
  itself; no special handling is needed for paths over 260 characters.
- Test drives on macOS without root: `hdiutil create -size 64m -fs "MS-DOS FAT32"` and
  `hdiutil attach -nobrowse` (FAT32), a 150 MB HFS+ image with three concurrent repairs
  (disk full mid-write), `hdiutil attach -readonly` (read-only volume). Detach afterwards.

### Network shares

- Over SMB, thousands of tiny header reads dominate the index walk, not bandwidth.
  macOS's read-ahead makes each tiny read pull a large block; `fcntl(fd, F_RDAHEAD, 0)` for
  the walk (and back to 1 for the copy) made cold walks 1.5-2x faster.
- Measuring cold-cache times on a share is hard: the first read of a file warms the
  client cache, and `purge` needs root. Compare different files of the same camera and size,
  and record s/GB.

### Toolchain drift

- Another session ran `rustup update stable` (1.94 to 1.100) in the middle of this work.
  The newer clippy flagged older code (`needless_range_loop`), and builds failed for a
  minute with "the 'rustc' binary is not applicable" while the update ran. CI should pin
  the toolchain (`rust-toolchain.toml`) if exact clippy results matter.
- `cargo check --target x86_64-pc-windows-msvc` works from a Mac for pure-Rust crates after
  `rustup target add x86_64-pc-windows-msvc`. The Tauri app's build script also needs
  `llvm-rc` (a Windows resource compiler), so it does not check from a Mac without it.

## Engine round 3 (metadata, dates, rotation)

### Privacy of copied boxes

- A Canon camera MP4 carries a `uuid` box (`85c0b687-820f-11e0-8111-f4ce462b6a48`) in its
  `moov`. Inside: `CNCV` (compressor version), `CNDM`, `CNTH` (a JPEG thumbnail whose EXIF
  holds the body model, firmware, battery, lens name and serial, body serial and the capture
  dates with time zone) and `CNOP` (another copy of the body serial). Copying the reference's
  `moov` "verbatim except the tables" therefore stamps another clip's identity onto every
  repair. Treat any box you copy from a user's file as personal data until shown otherwise.
- QuickTime/AVFoundation, ffmpeg and the built-in profiles (which never had the box) all play
  files without it. Old exiftool (11.38) shows only `CompressorVersion` and `ThumbnailImage`
  from it; `strings` on the first megabyte is a better leak check.
- Removing children of `moov` shifts the index of every later child. Code that stores
  "track = n-th child of moov" (`RefTrack::moov_index`) must skip boxes while it builds the
  output, not edit the reference tree beforehand.
- When rewriting a `udta`, keep only what you can vouch for (`manu`, `modl`), and write the
  model from the `.DAT`'s own body code, not from the reference.

### Time

- FAT32 and exFAT timestamps share the DOS layout: date = `(year-1980)<<9 | month<<5 | day`,
  time = `hour<<11 | minute<<5 | seconds/2`, plus a 10 ms byte (0–199). exFAT adds a
  time-zone byte: bit 7 = valid, low 7 bits a signed count of 15-minute steps. FAT32 has no
  zone, so its times are camera local time and stay that way.
- A local time without a zone can still be tied to UTC when a second clock agrees: round the
  difference to a real zone (multiples of 30 min plus +5:45, +8:45, +12:45) and accept only a
  small remainder. Rounding to 15 minutes accepts everything (any value is within 7.5 min of
  a quarter hour), so it is not a check at all.
- Canon timecode in `tmcd` is usually the camera clock (frames / real fps = time of day), but
  some clips use a preset timecode (ABC18029: 6 h 51 min off). The per-frame records and
  `tdmt` hold no date.
- Do not use a carved file's own modification time: it is the time it was extracted.

### Display rotation

- Orientation lives only in the `tkhd` matrix `{a b u; c d v; tx ty w}` (16.16 fixed point,
  `w` 2.30). For a clockwise turn of a W×H picture: 90° = `0,1,-1,0, tx=H`; 180° =
  `-1,0,0,-1, tx=W, ty=H`; 270° = `0,-1,1,0, ty=W`. Keep `tkhd` width and height unrotated.
- ffprobe reports the display matrix as `rotation=-90` for a 90° clockwise turn (ffmpeg
  counts counter-clockwise). AVFoundation's `preferredTransform` shows `[0 1 -1 0]`.

### Small Rust notes

- `#[serde(into = "u32", try_from = "u32")]` serializes an enum such as `Rotation` as a
  plain number and rejects bad values on input, with no hand-written serde code.
- A `\` at the end of a line inside a Python string written with a heredoc is a Python line
  continuation, not a Rust one: generated Rust strings lost their newline and kept the
  indentation. Check generated string literals for runs of spaces.
- Adding a field to a public struct breaks callers that build it with a literal. Give new
  option structs `Default` and tell callers to use `..Default::default()`.

## Releasing

Releases are built on local machines by `scripts/release-local.sh`; the procedure is in
`docs/dev/releasing.md`. The GitHub `release` workflow it replaced is disabled and kept only as a
reference. Versioning still works the same way: `tauri.conf.json` has no `version` field, so the
app version is the workspace version in `Cargo.toml`, and it must equal `app/package.json`. A dry
run names the files `0.0.0-dev+<short sha>`; the binaries keep the `Cargo.toml` version (WiX
refuses a non-numeric pre-release in an MSI version).

### Gotchas met

- The release script sets `CI=true`, so the `.dmg` step skips the Finder layout script (see "App on engine
  v2"). The dmg is plain but valid.
- The CLI archives are flat: `footagefix` (or `footagefix.exe`), `README.md`, `LICENSE`. A user runs
  `./footagefix` right after extracting.
- Check a download: `shasum -a 256 -c SHA256SUMS.txt --ignore-missing`.

## App: Recover from a memory card (2026-11-26)

Notes from adding the card flow to the desktop app. The engine side is `carve` (see
`docs/format/card-carving.md`); the app wraps it.

### Where it lives

| Path | Holds |
|---|---|
| `app/src-tauri/src/engine/card.rs` | A child module of `engine.rs`: scan, copy off the card, list cards, image a card. Plain-words types for the page. Added as a new module so `engine.rs` itself only gained one `pub mod card;` line. |
| `app/src-tauri/src/commands.rs` | `list_cards`, `image_card`, `scan_card`, `card_prepare_repair`, `card_save`. The last scan (`ImageSource` + `ScanReport`) is kept in `AppState.card` for "Repair all". |
| `app/src/card.ts` | The card screens: choose, imaging, scanning, results, copying. main.ts lends it render and UI helpers through a `Host` object. |

"Repair all" copies each chosen recording into the output folder, copies up to 3 nearby finished
clips per recording into `<folder>/Card clips/`, then hands the copies to the normal repair flow
with that folder as the reference search folder. The engine falls back to built-in settings when
no clip fits. Nothing new was needed in the repair path.

### Things learned

- **A 0-byte entry can still be named.** It has no first cluster, so the scan cannot tie it to a
  recording. But Canon XF names hold the start time (`…H010203_142223…`), and the recording's first
  `tmcd` counter divided by the frame rate is the same time of day (6202965 / 119.88 = 14:22:23.4).
  A unique match within 2 s names the copy after the original file, which also gives the repaired
  MP4 the right creation time instead of the scan time.
- **Raw device permissions.** A real card reader's `/dev/rdiskN` is `root:operator`, so a normal
  user cannot read it. A disk image attached with `hdiutil attach` belongs to the user who attached
  it, so the in-process imaging path can be tested without a password. The admin path runs `dd`
  through `osascript … with administrator privileges` (the standard macOS password prompt). A user
  process cannot signal a root `dd`, so the root shell watches for a stop file and ends `dd` itself.
  The admin path is **not tested** in this session (it needs a person to type a password).
- **`diskutil info` can be slow.** Asking it about every mounted volume took 16 s here (network
  shares, big APFS disks). Filter `mount` output first: only `/dev/disk…` mounted under `/Volumes`
  with `exfat` or `msdos`. Cameras use only those, and the list then takes about a second.
- **`plutil -convert json -o - -`** turns `diskutil -plist` output into JSON for `serde_json`.
  No plist crate needed.
- **Writing to the card is refused by device number.** For a raw device source, the output folder's
  `st_dev` is compared with the `st_rdev` of `/dev/diskN` and its partitions.

### Dev hooks added

- `FOOTAGEFIX_DEV_AUTORUN='{"card": {…}}'` drives the card flow (`DevCardRun` in `app/src/api.ts`):
  `image`, or `device` + `imageDir` (make an image), or `device` + `direct`; `fromEmptyDat`
  (drop a 0-byte `.DAT` first and enter from its error); `outDir`; `repair`; `cancelAfterMs`;
  `pauseMs`. With `pauseMs`, each screen prints `FOOTAGEFIX_DEV_REPORT {"screen":"<name>"}` and waits,
  so a script can take a screenshot.
- `FOOTAGEFIX_DEV_SCAN_MBPS=300` slows the scan and imaging reads, so progress and Cancel can be seen
  on a 2 GB test image (it otherwise scans in under a second).
- With `FOOTAGEFIX_DEV_AUTORUN` set, the window is kept on top. **macOS stops painting a WKWebView
  whose window is hidden behind others**: screenshots came out blank or stale, and
  `requestAnimationFrame` stopped firing, so a dev wait built on it stalled for minutes.
- An always-on-top window is on CoreGraphics layer 3, not 0. A window-id helper that filters on
  layer 0 finds nothing and `screencapture -l` silently writes no file.

### Test card images

`hdiutil create -size 2g -fs ExFAT -volname EOS_DIGITAL -layout MBRSPUD card.dmg` gives a raw
read/write image with an MBR partition, like an SD card. Attach, copy a corpus `.DAT` and a real
camera clip from the same body, then delete the `.DAT` (deleted entry) or truncate it with
`: > file` (0-byte entry), and detach. Use a camera original as the neighbour clip: one corpus
"neighbour" MP4 turned out to be an AV1 transcode (`ftyp isom`), which the scan rightly ignores.

## Final integration (2026-11-26)

### One matching rule, in the engine

- The app had its own "0-byte entry ↔ recording" matching (Canon name time vs. first timecode).
  Moving it into `carve::scan` as `Recovered::file` + `file_match: start_time` made the CLI,
  `recovered_name` and `hint_for` pick it up with no other change. When two front ends need the
  same rule, put it where both already read the result.
- A match must be unique both ways: one entry for the recording, and one open recording for the
  entry. Checking only one side named two copies of the same recording after one entry.
- The match also accepts the entry's creation time when the name has no time (`ABC12345.DAT`).

### Passing engine data through the page

- `RecordingHint` derives `Serialize` and `Deserialize`, so the app sends it to the page with
  each prepared card recording and the page hands it back to `repair_dat` unchanged. No
  server-side map keyed by path, and nothing to go stale.
- `Rotation` serializes as a plain number (`#[serde(into = "u32", try_from = "u32")]`), so
  `rotation: 90 | null` from TypeScript deserializes straight into `Option<Rotation>`.
- Opening a web page from the app needs `opener:allow-open-url` with a URL scope in
  `capabilities/default.json`. The scope is a glob; `*` also covers the `?template=…` query.

### Test hooks added

- `FOOTAGEFIX_DEV_AUTORUN` (main flow) also takes `rotation`, `keepReferenceMetadata`,
  `openAdvanced` and `pauseMs`. With `pauseMs` it announces `ready`, `repairing`, `done` and
  `done-bottom` screens, like the card flow.
- `FOOTAGEFIX_DEV_SLOW_MS=20` pauses after each repair progress step, so the progress screen of the
  64 MB test sample can be captured.

### exFAT time zones written by macOS

A card image written by macOS (Mac at UTC-05:00) stored the creation time as 02:33 with a zone
byte of UTC+05:00 for a file created at 16:33 local. The UTC instant (21:33) is right, but the
zone is not the Mac's. A Canon name time combined with that zone is off by twice the zone. Test
dates on macOS-written images against the UTC instant, not the zone.

## Repair pipeline (P2.1, 2026-11-27)

Notes from turning the Canon engine into "diagnose → strategies → score → pick best"
(`docs/design/pipeline.md`).

### Design choices that paid off

- **A strategy is a trait object with two methods**, `applies` and `run`. The runner never knows
  what a strategy does. Tests swap in fake strategies that write tiny synthetic MP4s, so order,
  early stop, cleanup, ties and cancel are checked in milliseconds without media.
- **Score is two functions.** `measure()` reads a candidate (our own parser, optional ffmpeg);
  `score()` is pure. Unit tests feed `score()` made-up measurements.
- **Candidates go into a hidden work folder next to the output** (`.<name>.footagefix-work/`). The
  winner is a `rename` (same volume, instant even at 40 GB); losers are deleted; the folder is
  removed on every exit path, cancel included.
- **Share expensive work through the context.** Both Canon strategies need the `repi` index
  (40 s on 38 GB). A `std::sync::OnceLock<Arc<DatIndex>>` in the `Context` walks it once, and
  `RepairOptions::index` hands it to the engine.
- **An oracle scanner proves the moov builder before the real scanner exists.** The test reads
  the true sample positions from a healthy ffmpeg file, renames its `moov` to `free`, and feeds
  the positions back through the scanner interface. The rebuilt file must decode every frame.

### MP4 facts learned

- **Cut B-frame video at a display-closed point.** Truncating in decode order leaves a P-frame
  whose display slot comes after B-frames that were cut; players drop it (240 frames in the
  table, 238 decoded). Keep the longest prefix whose largest display time is below every later
  frame's display time.
- **Do not recompute an edit list; shorten it.** ffmpeg's video edit starts at the B-frame shift
  with a segment as long as the track; its AAC edit starts at the priming delay with a segment
  shorter than the track. Subtract exactly the removed media duration from the existing segment.
- **Count decoded frames, not just errors.** `ffmpeg -nostats -progress pipe:1 -f null -` prints
  `frame=N` lines on stdout. A frame in the table that the decoder never outputs is a defect that
  `-v error` does not report.
- **A placeholder `mdat` size can look like valid boxes.** A ProRes proxy left `mdat` with size 8;
  the next "box" is the first frame (`size` + `icpf`). Treat an `mdat` followed by a non-top-level
  box type as running to the end of the file.
- **A zero-filled head hides the payload.** Probe forward 64 KiB per MiB to find the first
  non-zero byte, then search 4 MiB from the sector before it for a run of length-prefixed NAL
  units (four or more, one a slice). A frame's 4-byte length starts with zero bytes, so the first
  non-zero byte is not where the frame starts.
- **Short signatures need context.** A 3-letter maker string (`DJI`) appears by chance in a few MB
  of compressed video. Search short codes only in the `moov`; search long maker strings in the
  head and tail too.

### Process

- `footagefix diagnose` over the 1,395-file general corpus took under 1 s per file (largest 32 GB
  Canon `.DAT`: 0.98 s). Running it over a large mixed corpus found three wrong verdicts in an
  hour that synthetic tests had not.

## General repair flow in the app (2026-11-28)

The app's main screen (`app/src/general.ts`, `app/src-tauri/src/engine/general.rs`) runs the
repair pipeline on any file. Notes from building it:

- **Use the pipeline's own plan to decide what to ask.** `diagnose_and_plan` already says, per
  strategy, `Applicable`, `NeedsReference` or `NotApplicable`. "Needs a healthy clip" is
  "nothing applies, and something needs a reference"; "a clip would help" is "something applies,
  and something else needs a reference". The page never guesses from the container.
- **A sibling clip may be damaged.** With `ReferenceSource::Auto`, `generic_scan` takes the
  first same-extension file next to the input whose index opens. In the general corpus the
  siblings are other damaged copies, so test the "needs a clip" screen on a copy in a folder of
  its own.
- **The engine's tolerance decides "Fully recovered".** The report adds an estimate loss only
  when the gap is over 2 % or 1 s; the page's label uses the same rule, else a scan that
  recovered everything reads "Mostly recovered (about 24.4 s of 25.1 s)".
- **Preview frames need an encoder.** The bundled ffmpeg was decode-only, so it could not write
  a JPEG. The build now adds FFmpeg's own `mjpeg` encoder and the `image2pipe` output
  (`docs/dev/ffmpeg-bundling.md`). Frames go to the page as `data:` URLs; nothing is written to
  disk.
- **Dev hook.** `FOOTAGEFIX_DEV_AUTORUN='{"general": {...}}'` drives this flow (`DevGeneralRun`
  in `app/src/api.ts`): `files` (files or folders), `clip` (chosen when the diagnosis asks for
  one), `outDir`, `repair`, `holdDiagnosingMs` (keeps the quick "Checking the file…" screen up),
  `cancelAfterMs` and `pauseMs`. With `pauseMs` it announces `empty`, `diagnosing`, `diagnosed`,
  `clip-chosen`, `repairing`, `done` and `done-bottom`. `FOOTAGEFIX_DEV_SLOW_MS=500` keeps the
  progress bar on screen for small files. A scripted run without a bundle uses `cargo tauri
  build --debug --no-bundle` (a plain `cargo build` loads the page from the dev server).

## Rust front-end: Leptos and WebAssembly (M1, 2026-12-02)

The app's interface is Rust too. It replaced the TypeScript page. Notes from building it.

### Terms

- **WebAssembly (WASM)** is a compact machine code that web views run. `rustc` compiles to it
  with the target `wasm32-unknown-unknown` (`rustup target add wasm32-unknown-unknown`).
- **wasm-bindgen** generates the glue between Rust and JavaScript: Rust can call a JavaScript
  function, and JavaScript can call Rust. `web-sys` and `js-sys` are its ready-made bindings to
  the browser APIs (DOM, canvas, storage) and to JavaScript's own types (Promise, Object).
- **Leptos** is a Rust UI framework. A component is a Rust function that returns `view! { … }`
  (HTML-like markup inside Rust). Its state lives in **signals**: values that remember who read
  them, and rerun only that code when they change. No virtual DOM, no full re-render.
- **Trunk** is the build tool. It reads `app/ui/index.html`, compiles the crate to WASM, runs
  `wasm-bindgen` and `wasm-opt`, hashes the files and writes everything to `app/dist`.

### Choices and why

| Choice | Why |
|---|---|
| Leptos 0.8 (client-side rendering, `csr` feature) | The founder chose "all Rust" (SCOPE §7). Leptos keeps concept E's HTML and CSS as they are, and its fine-grained signals update one row without touching the rest. |
| Trunk, not cargo-leptos | cargo-leptos is built for server rendering; this app has no server. Trunk is one binary (`trunk-aarch64-apple-darwin.tar.gz` from GitHub releases, checked against its `.sha256`), needs no Node, and fetches the matching `wasm-bindgen` itself. |
| No Tauri wrapper crate (`tauri-sys`, …) | Three bindings are enough (`invoke`, `Channel`, `listen`, about 40 lines in `shell/src/tauri.rs`). Fewer crates to keep in step with Tauri. |
| Dialogs and "Show in Finder" in Rust commands | The page then needs no plugin JavaScript at all (`job/commands.rs` uses `DialogExt` and `OpenerExt`). |
| `app/protocol` crate shared by both sides | One Rust type per message. A renamed field breaks both builds at once instead of failing at run time. |
| `app/ui` is its own Cargo workspace | It builds for `wasm32`; the main workspace builds for the desktop. `cargo clippy --workspace` at the root would otherwise compile Leptos for macOS. |
| Pure logic in `shell/src/model.rs` | Filter, sort, layout and formats have no web code, so `cargo test` runs them natively in milliseconds. |
| Node stays, for the Tauri CLI only | `app/package.json` has one dev dependency, `@tauri-apps/cli`, pinned to the Rust crate's minor version. The installed `cargo tauri` was an older minor. |

### Gotchas met

- **CSP: `connect-src 'self'`.** The page was blank inside Tauri and fine in Chrome. wasm-bindgen
  loads the `.wasm` file with `fetch()`, and the app's CSP allowed `connect-src ipc:` only. Add
  `'self'`, and `script-src 'self' 'wasm-unsafe-eval'` so the web view may compile WASM. Tauri
  hashes Trunk's inline loader script into the CSP by itself.
- **Seeing errors before Rust runs.** There is no web inspector in a scripted run. A 10-line
  `assets/boot-errors.js` (the only hand-written JavaScript) sends `error`, `unhandledrejection`
  and `securitypolicyviolation` events to the `dev_report` command, which prints them on stdout.
  That is how the CSP problem above showed up: `CSP connect-src tauri://localhost/…_bg.wasm`.
- **Panics.** A Rust panic stops the WASM module. The panic hook calls `invoke` *without
  awaiting it* (a second binding that returns the Promise): the message leaves at once, while
  an `async` call would never be polled again.
- **`window.__TAURI__` needs `app.withGlobalTauri: true`** in `tauri.conf.json`. The bindings
  use `js_namespace = ["window", "__TAURI__", "core"]`.
- **`serde_wasm_bindgen` turns maps into JavaScript `Map`s** by default; Tauri wants plain
  objects. Use `Serializer::json_compatible()`.
- **A signal read in a broad closure reruns the whole closure.** The shell's main view first
  read `store.job` (which changes ten times a second during repairs) to know whether the job
  was empty, so the header, rail and list were rebuilt ten times a second. Read a `Memo` of the
  one fact you need (`Memo::new(move |_| job.with(|j| j.phase))`); a memo only notifies when its
  value changes.
- **Do not make every row subscribe to the layout.** Each row has its own `RwSignal<FileRow>`.
  The layout memo (filter, sort, group) depends on an `epoch` counter that the store bumps only
  when a change can move rows (status, camera, length, a new file), so a progress tick redraws
  one row and never re-sorts.
- **Leptos 0.8 signals need `Send + Sync` values.** Plain Rust data is fine. JavaScript values
  (closures, `Function`) are not; hand them to JavaScript with `Closure::forget()` instead.
- **A `rust-version` mismatch.** Leptos 0.8 needs Rust 1.88. The main workspace says 1.85 (and
  Cargo's resolver picks dependency versions by it), so the UI keeps its own `rust-version`, and
  the back-end avoids `let` chains (stable only since 1.88).
- **macOS throttles a web view that is not frontmost** to about 3 frames a second
  (`requestAnimationFrame` included). Frame-rate measurements from a scripted run are useless
  on a CI Mac; measure the page's own work per step instead (`dev.rs`, the synthetic test).
- **Clippy on WASM:** `cargo clippy --target wasm32-unknown-unknown`. New lints met:
  `manual_is_multiple_of`, `redundant_closure` on event handlers (`on:mousedown=jump`).
- **`gen` is a reserved word in edition 2024** (for `gen` blocks). A variable named `gen` fails
  to parse.

### Dev hooks for the new interface

- `FOOTAGEFIX_DEV_AUTORUN='{"job": {…}}'` drives a job (`app/ui/shell/src/dev.rs`): `roots`,
  `start`, `resume`, `pauseMs`, `themes` (`["light","dark"]`: every screen in both),
  `group`, `exportCsv`, `exportJson`, `synthetic: {"n": 2000, "rate": 150}` (a made-up job,
  then the scroll test in the Strips at full rows, as a barcode, and in the List), and `m2`
  (after the job: Strips full, compact and barcode, the detail band on a damaged and on a
  cut-off file, the List with the inspector; a one-file job shows the hero). Each screen prints
  `FOOTAGEFIX_DEV_REPORT {"screen": …, "theme": …}`.
- `duringScan: true` (with `roots`): screens `during-scan-1` … while files repair during the
  scan, each reported with its counts, then `during-scan-done`. `FOOTAGEFIX_DEV_SLOW_MS` also
  pauses before each diagnosis in a job, so the overlap lasts long enough to see;
  `FOOTAGEFIX_DEV_DIAG_MS` sets that pause on its own (repairs have many steps, so a slow
  repair and a slow reading need different numbers).
- `FOOTAGEFIX_DEV_JOB_DIR` keeps a scripted run's saved job apart from the real one.
- `FOOTAGEFIX_DEV_WINDOW=1024x700` sets the window size.
- A run without a bundle: `cd app && npx tauri build --no-bundle`, then copy the ffmpeg
  sidecars next to `target/release/footagefix-app` as `ffmpeg` and `ffprobe`.

## Strips view, detail band and hero (M2, 2026-12-02)

What the M2 interface added in Rust and WebAssembly, and what it taught.

### How the Strips draw

- **One small `<canvas>` per visible row.** The Strips view is virtual like the List (only the
  rows on screen exist). Each row's bar is a canvas that redraws when that row's signal, the
  theme, the zoom or the width changes. Text (name, camera, length, loss) stays HTML. One
  full-screen canvas for all bars was the other choice; per-row canvases keep each row
  independent, so a progress tick redraws one bar and nothing else.
- **Variable item heights.** `model::build_layout` takes `Metrics { row_h, band }`: the List's
  28 px rows, or a Strips zoom stop (52, 26, 20, 10 or 7 px), plus the detail band as its own
  item under the selected row. The binary search over `offsets` did not change.
- **Geometry is plain Rust.** `model::strip_geom` turns a row's spans into shares of the bar and
  widens a span narrower than 2 px so a one-frame loss stays visible. `cargo test` checks that a
  span lands within one frame of its time.

### Gotchas met

- **web-sys types are behind features.** `CanvasPattern` (and the `create_pattern_*` and
  `set_fill_style_canvas_pattern` methods that use it) do not exist until the `CanvasPattern`
  feature is listed in `Cargo.toml`. The compiler only says "no method named …".
- **`Memo<T>` needs `T: PartialEq`.** A memo compares the new value with the old one to decide
  whether to notify. A struct of colours needs `#[derive(PartialEq)]`.
- **Read CSS tokens once per theme, not per row.** `getComputedStyle` forces a style pass. The
  Strips read every colour once into a `Palette` memo that depends on the theme.
- **Effect order.** The palette memo and the effect that sets `data-theme` both depend on the
  theme, and nothing orders them. Reading the tokens before the attribute changed gave the old
  theme's colours. The memo now sets the attribute itself before it reads.
- **Device pixel ratio.** A canvas is sharp only when its pixel size is its CSS size times
  `devicePixelRatio`. Setting `width` clears the canvas and resets its transform, so each draw
  calls `set_transform(dpr, …)` first.
- **JavaScript values in Rust statics.** Hatch patterns are cached in a `thread_local!` map.
  WebAssembly here is single-threaded, and a `thread_local` needs no `Send`, which a
  `CanvasPattern` (a JavaScript object) is not.

## Previews, clip slots and the barcode wall (M3, 2026-12-02)

What M3 added (preview frames, waveforms, healthy-clip search, multi-select, the wall) and what
it taught.

### Preview frames with a decode-only ffmpeg

- **The bundled ffmpeg has two outputs: `image2pipe` and `null`.** There is no `select`, `fps`
  or `tile` filter and no `s16le` or `wav` muxer. Two tricks cover what M3 needed:
  - **Several frames in one run:** one input per frame (`-ss t -i file`, repeated) and one
    output per input (`-map i:v:0 -frames:v 1 … -f image2pipe out_i.jpg`). One process start,
    one file open per frame.
  - **Raw sound:** `-c:a pcm_s16le -f image2pipe -` writes the PCM packets to stdout one after
    another. `image2pipe` does not care that the stream is audio.
- **Seek to keyframes and decode only keyframes.** `-noaccurate_seek -skip_frame nokey -threads 1`
  per input made 8 frames of a 4K 4:2:2 10-bit HEVC file take 2 s instead of 9–12 s at
  background priority. A strip tile does not need the exact frame.
- **Start the child at low priority.** A thread's QoS class is not a process policy. On macOS,
  `Command::pre_exec` with `setpriority(PRIO_DARWIN_PROCESS, 0, PRIO_DARWIN_BG)` gives ffmpeg the
  same policy as `taskpolicy -b`; on Windows `creation_flags(IDLE_PRIORITY_CLASS |
  CREATE_NO_WINDOW)`. `pre_exec` makes `std` fork instead of `posix_spawn`; that is fine for a
  rare child.
- **A custom URI scheme serves the cache.** `register_asynchronous_uri_scheme_protocol("thumb", …)`
  answers `thumb://localhost/<key>/<i>` (macOS) and `http://thumb.localhost/<key>/<i>` (Windows)
  from a thread. Add both to the CSP's `img-src`. The key hashes path, size and modified time,
  so the response can be `immutable`.
- **One cache file per result** (`<key>.thm`: a small header, then the JPEGs) makes the LRU
  simple: the file's modified time is "last used" (`File::set_modified` on a hit), the index is
  rebuilt from `read_dir` at start, and eviction deletes whole files down to 90 % of the cap.
- **FNV-1a for cache keys.** `DefaultHasher` is not promised to stay the same across Rust
  versions; a 10-line FNV is.

### Leptos

- **A signal belongs to the component that made it.** A row made its preview slot's signals; the
  row scrolled away and was disposed; the slot stayed in a map, and the next read panicked
  ("Tried to access a reactive value that has already been disposed"). Make long-lived signals
  under the shell's `Owner` (`owner.with(|| RwSignal::new(…))`; keep `Owner::current()` from
  the shell in a `StoredValue::new_local`).
- **`try_set` from async work.** A waveform that arrives after its band closed must not touch a
  disposed signal.
- **Ask in batches.** Rows call `want(id)` / `unwant(id)` as they mount and unmount; a 60 ms
  timer sends one `thumbs_request` and one `thumbs_cancel`. A fast scroll sends a few messages.
- **Images on a canvas.** `HtmlImageElement` with `set_onload` (`Closure::once_into_js`, freed
  after the call) bumps a per-file counter; the row's draw effect reads the counter and draws
  the images that are `complete()`. Decoded images live in a capped LRU (900).
- **`ResizeObserver` on the scrolling area**, not only `window.resize`: the inspector opening
  narrows the area, and the wall's column count depends on it.
- **The wall is one canvas per block of 12 lines**, not one element per file: 2,000 files are
  about 10 canvases. Clicks map `offset_x/offset_y` back to a file.
- **Tauri drag events carry a position** in physical pixels; divide by `devicePixelRatio`, then
  `document.elementFromPoint` and `closest("[data-camera]")` find the clip slot under the drop.

## Accessibility, settings and OS integration (M5, 2026-12-02)

### Leptos

- `class:r=a > 0.82` does not parse: the `view!` macro reads `>` as the end of the tag. Bind the
  comparison to a `let` first (`let near_end = a > 0.82;`), then `class:r=near_end`.
- `if c > 1 && usable / c as f64 < min_col` does not parse either: `f64 <` starts generic
  arguments. Write `(usable / c as f64) < min_col`.
- Rows of a virtual list cannot each take focus (most of them do not exist). The list takes
  focus once (`tabindex="0"`, `role="listbox"`) and names the selected row with
  `aria-activedescendant="f<id>"`; each row is `role="option"` with an `aria-label` from
  `model::spoken`. The wall has no row elements at all, so a polite `aria-live` region
  (`Store::live`) reads the selected file aloud.
- The wall's size now depends on the number of files shown (`model::wall_fit`). `Store::metrics`
  therefore counts the filtered rows per group; it tracks `epoch` and the filters, so the layout
  memo still reruns only when rows move.

### Back-end

- Dock and taskbar progress need no plugin: `WebviewWindow::set_progress_bar` with
  `ProgressBarStatus::{Normal, Paused, None}` (macOS Dock badge bar, Windows taskbar button).
- Keeping the computer awake: on macOS a `caffeinate -i -w <our pid>` child (it ends by itself if
  the app is killed); on Windows `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` on a
  thread that lives as long as the hold, because the request belongs to the calling thread.
- `tauri-plugin-notification` works from Rust (`app.notification().builder()`), with no
  capability entry: capabilities only gate calls from the page.
- The job tells `os.rs` its state through a hook called from the event thread (`OsTick`), so the
  OS work stays out of the job model; `os::plan` decides what to do and is tested without a
  window.
