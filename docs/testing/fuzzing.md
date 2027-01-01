# Fuzzing

FootageFix reads files from strangers' cards: damaged, cut short, sometimes made to do harm.
**Fuzzing** is a test that changes such files at random, millions of times, and watches for a crash.
It keeps the changed files that reach new code and changes those further.

## What is covered

| Target | Input | Code it reaches |
|---|---|---|
| `diagnose` | A whole file of any kind | Format sniffing, box tree, index, data check, device, the plan, the private report |
| `mp4_index` | An MP4 or MOV | The whole and the partial box parser, sample tables, the rewrite of an index, fragments, a clip as reference |
| `scan` | A clip's header and media without an index | The frame scanner: H.264, HEVC, ProRes, AV1, AAC, AC-3, Opus, PCM |
| `codec_units` | One frame or record | Each small parser directly: AV1, H.264 and HEVC settings, AAC, AC-3, Opus, camera metadata |
| `fix` | A damaged file, with or without a healthy clip | A whole repair on disk, without ffmpeg |
| `containers` | A transport stream, MXF, MKV, WebM or AVI | Each container's examination and rebuild, without ffmpeg |
| `saved_files` | JSON | A posted camera profile, the profile bank, the settings, a job's file details |

- The Canon `.DAT` index, the slice headers and the clip parser have their targets in the crate
  they live in: `crates/canon-dat/fuzz` in `lelanddutcher/dat-file-repair`, with the same workflow.
- The job file (`job.json`) is tested in `app/src-tauri/src/job/persist.rs` with 20,000 damaged
  copies, on every pull request and all three systems. Its types need the whole desktop app, which
  is too large to build for fuzzing.
- A new container parser needs a seed in `crates/footagefix-core/fuzz/seeds.py` (`CLIPS`); `diagnose`
  and `fix` then reach it. Give it a target of its own when it has a public entry point.

## What counts as a failure

"No crash" is not enough. A target also fails when (`fuzz/src/limits.rs`):

- **Memory:** it needs more than 256 MB plus 400 bytes for each input byte. A damaged size field
  must not become a request for gigabytes.
- **Time:** it needs more than 3 s plus 20 ms for each KiB, three times in a row.
- **Work:** it reads the input more than 64 times over (4,096 times for the scanner, which tries
  every position).
- **The input was written to,** or a temporary file was left behind (`fix`).
- **A result makes no sense:** samples that overlap or end after the data, a copy past the end of the
  file, a file name in the private report.

Overflow checks are on, so arithmetic that wraps in a release build stops here.

## Running it

```sh
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked      # or a release from rust-fuzz/cargo-fuzz
scripts/fuzz.sh 60                     # every target for a minute
scripts/fuzz.sh 600 scan               # one target for ten
```

`.github/workflows/fuzz.yml` runs 20 minutes per target once a week (Sunday), and by hand with
`gh workflow run fuzz.yml`. Run it by hand on a pull request that changes a parser.

Every input grows from tiny clips that ffmpeg makes from a test pattern (`fuzz/seeds.py`). No real
recording is used, and nothing from the corpus goes into git.

## When it finds something

1. Download the artifact `fuzz-failures` from the run, or look in `fuzz/artifacts/<target>/`.
2. Repeat it: `cd crates/footagefix-core && cargo +nightly fuzz run --sanitizer none <target> <file>`.
   This uses all built-in profiles, as the app does. `scripts/fuzz.sh` uses four, for speed; to repeat a
   failure exactly, set `FOOTAGEFIX_PROFILE_BANK=$PWD/fuzz/corpus/small-bank.json`. A file that is slow
   only with all profiles is a finding too.
3. Fix the parser, and add a unit test that builds the same bytes in code. When the limit is in canon-dat,
   also test here that FootageFix uses it (`tests/fuzz_findings.rs`). Take the fix out once and see
   the test fail.
4. The files in `fuzz/artifacts/` are not in git and are not needed after that.

## Found so far

| Date | What | Where |
|---|---|---|
| 2026-12-22 | A profile bank with a character that is not hex stopped the program | `bank.rs`, and `profile.rs` in canon-dat |
| 2026-12-22 | A profile bank with a codec name under four characters stopped the program | `bank.rs` |
| 2026-12-22 | A metadata field that claims almost 2^64 bytes overflowed | `scan/meta.rs` |
| 2026-12-22 | A cut fragmented file could be planned to copy past its own end | `mp4/fragment.rs` in canon-dat |
| 2026-12-22 | A 3 KB index that claims millions of PCM samples took their memory, up to 1.3 GB | `mp4/remux.rs`, and `mp4/tables.rs` in canon-dat |
| 2026-12-22 | Finding the table entry of each chunk took time in proportion to chunks times entries | the same two files |
| 2026-12-22 | A box in the index that claims almost 2^64 bytes stopped the diagnosis, also in the released app | `diagnose/device.rs` |
| 2026-12-22 | A damaged job file overflowed the byte totals | `app/src-tauri/src/job/mod.rs` |
| 2026-12-22 | Eight bytes of a `ctts` table that claim millions of offsets took their memory, 512 MB | `mp4/tables.rs` in canon-dat |
| 2026-12-22 | A sound track with an absurd channel count overflowed its frame size | `scan/mod.rs` |
| 2026-12-22 | A chunk at the end of the 64-bit range overflowed the layout check | `scan/layout.rs` |
| 2026-12-22 | MPEG-2 data that ends right after a start code stopped the program | `container/video.rs` |
| 2026-12-22 | Each built-in profile tried on a 4 KB file filled 8 MB of memory first: 0.3 s in the app, 15 s in the fuzz build. Fixed later than the others, because `scripts/fuzz.sh` uses four profiles and hid it | `scan/window.rs` |
