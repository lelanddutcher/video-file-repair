# M2 interface: test results (2026-12-02)

What was measured for M2 of the "Strips + List" interface (the Strips view, the detail band, the
one-file hero, lost spans from the engine, camera groups), and how. Machine: the Mac Studio, every
run at background priority (`taskpolicy -b`), release build, run through the dev hooks
(`FOOTAGEFIX_DEV_AUTORUN`, see `docs/dev/rust-learnings.md`).

## Scrolling 2,000 rows

The synthetic job (`{"synthetic": {"n": 2000, "rate": 150}}`) scrolls each view from top to
bottom and back in 240 steps while repairs finish (lost spans are drawn on Partly rows and
cut-off ends on some Recovered rows). Each step's cost is the page's own work: the scroll
signal, the visible range, the new rows, their canvas drawing and the forced style and layout.

| View | Step p50 | Step p95 | Step max | Steps over 16.7 ms | Rows in the page | Canvases |
|---|---|---|---|---|---|---|
| Strips, full rows (52 px) | 4 ms | 5 ms | 1,017 ms (the first step) | 2 of 241 | 16 | 16 |
| Strips, barcode (7 px) | 3 ms | 5 ms | 6 ms | 0 of 241 | 115 | 115 |
| List (28 px) | 3 ms | 9 ms | 10 ms | 0 of 241 | 29 | — |

One canvas per visible row holds 2,000 rows easily; only the visible rows (and their canvases)
exist. The one slow step is the first one after switching to the Strips: fonts and hatch
patterns are made then. The web view's frame rate cannot be measured on this CI Mac (macOS
throttles a window that is not frontmost, `idle_fps` 5); measure it by hand on a desktop Mac.

## Lost spans

Checked with the CLI on corpus cases with known damage (`truth.json`):

| Case | Engine says | Truth |
|---|---|---|
| iPhone 7, file cut at 37 % (index lost, rebuilt by scan) | cut-off, 10.2 s from 6.0 s | 315 frames = 10.5 s missing |
| iPhone 7, file cut at 91 % | cut-off, 1.46 s from 15.0 s | 45 frames = 1.5 s |
| iPhone 6 Plus, 1 MiB zeroed mid-file, no index | damaged, 0.79 s at 12.47 s | 18 frames = 0.6 s damaged |
| iPhone 7, 1 MiB zeroed mid-file, index kept | damaged, 4.90 s at 6.10–11.00 s (held) | 118 frames damaged until the next keyframe |
| Canon MP4 copy cut to 10 MB (index at the start) | cut-off, 32.35 s from 0.05 s | ~10 MB of 1.85 GB in the file |

The scan's estimates come from the file's own data rate, so they are within a few frames, not
exact. A span narrower than 2 px is widened so it stays visible.

## A real folder, end to end

298 videos copied read-only into a scratch folder: 48 camera modes from the general corpus, each
with its healthy original and up to six damaged copies, plus 20 real broken files.

- Walked in 0.45 s, read in 16.7 s, 228 repaired with 2 workers in 343 s.
- Result: 148 Recovered, 77 Partly, 3 Failed, 23 Unsupported, 47 Healthy. Header-less MXF files
  are now Unsupported (M1: Failed).
- Cut-off files read Recovered with "ends early · last 1.5 s never saved", or "not in this
  file" for a copy that stopped early.

### Camera groups

The same 298 files, grouped by `main` (M1) and by this branch
(`cargo test --release -p footagefix-app --lib -- --ignored corpus_camera_groups` with
`FOOTAGEFIX_FP_DIR`):

| | Groups | Files in "Unknown" |
|---|---|---|
| M1 (`main`) | 10 | 159 |
| M2 | 47 | 16 |

The 16 left are lone real broken files with no healthy file beside them, and four YouTube
downloads that carry no maker at all. They are grouped by mode ("Unknown · H.264 1920 ×
1080").

## One file

Three cut-off recordings dropped one at a time open the hero: a Canon MP4 copy cut to 10 MB, an
iPhone clip cut at 91 % (with its healthy original beside it), and a 64 MB piece of a Canon R5
Mark II `.DAT`. Each shows Recovered, its cut-off tail hatched with a marker at its start, the
Recovered and Never saved tiles, and two frames that are not black.

Screenshots of every screen in both themes are outside the repository (they show real footage).
