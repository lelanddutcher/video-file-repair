# M3 interface: test results (2026-12-02)

What was measured for M3 of the "Strips + List" interface: preview frames, waveforms, the
healthy-clip slots with auto-find, the barcode wall and multi-select. Machine: the Mac Studio.
Every run used background priority (`taskpolicy -b`), a release build, and the dev hooks
(`FOOTAGEFIX_DEV_AUTORUN`, see `docs/dev/rust-learnings.md`).

The real-media runs used a scratch copy of a mixed folder from the general corpus: 99 videos,
4.0 GB, in 27 camera groups (GoPro, Sony, Canon, DJI, Nikon, Insta360, several iPhones). The folder
held healthy clips, files cut off before their index was saved, zeroed files and one file no
reader supports. The scratch copy was deleted after the runs.

## Preview frames

The back-end makes 8 frames, 160 px wide, from a repaired output or a healthy original. It never
makes frames from a broken file before repair. It runs ffmpeg at background priority
(`PRIO_DARWIN_BG` on macOS, `IDLE_PRIORITY_CLASS` on Windows), one file at a time while repairs
run and two at a time otherwise. Only rows on screen ask for frames; a row that scrolls away
cancels its request.

| Measure | Value |
|---|---|
| Time per file, background priority | 1.1–2.9 s, mean about 2 s |
| Slowest kind | 4K 4:2:2 HEVC, about 2 s |
| Fastest kind | 720p H.264, about 0.2 s |
| First screen (29 rows) ready | 7–10 s |
| Cache per file (8 frames) | about 19 KB |
| Cache per 1,000 files | about 19 MB |
| Waveform per file | about 1.2 KB |
| Cache cap (least recently used goes first) | 500 MB, `FOOTAGEFIX_PREVIEW_CAP_MB` changes it |
| Decoded images held by the page | at most 900 (about 30 MB) |

Keyframe-only decoding (`-skip_frame nokey`) gives no frame for some short or rebuilt outputs.
The back-end then tries again with full decoding.

## Scrolling

| Run | Step p50 | Step p95 | Step max | Steps over 16.7 ms |
|---|---|---|---|---|
| 99 real rows, previews on, 1200 × 800 | 1 ms | 2–3 ms | 4 ms | 0 |
| 99 real rows, previews on, 1024 × 700 | 1 ms | 2 ms | 17 ms | 1 |
| 2,000 synthetic rows, full rows | — | 6 ms | 17 ms | 1 |
| 2,000 synthetic rows, barcode | — | 6 ms | — | 0 |
| 2,000 synthetic rows, wall | — | 1 ms | — | 0 (12 canvases) |
| 2,000 synthetic rows, List | — | 7 ms | — | 0 |

The web view's frame rate cannot be measured on this CI Mac; measure it by hand on a desktop Mac.

## Barcode wall

The smallest zoom packs files into 48 px columns of 5 px bars. A bar's length grows with the
square root of the file's length, so one long file does not shrink the rest.

| Window | Columns | Screens for 2,000 files |
|---|---|---|
| 1200 × 800 | 20 | 1.32 |
| 1024 × 700 | 17 | 1.76 |

## Healthy clips (auto-find)

After the read, the back-end looks for a healthy clip for each camera group that wants one. It
searches the job's folders, their sibling folders and the card root. It prefers camera
originals, never takes a FootageFix output, and checks each candidate (camera, mode, sound, then
an engine read test on the first 8 MB of the broken file). It checks at most 24 clips per group.

| Measure | Value |
|---|---|
| Groups that wanted a clip | 7 |
| Groups with a clip found | 5 (GoPro, Sony, Canon, DJI, Nikon) |
| Groups with an original anywhere in the folder | 5, so 5 of 5 found |
| Search time, all groups | 18.6 s |
| Read time, 99 files | 7.2 s |
| Repair with the 5 clips used | 75 files in 373 s |

Result: 51 Recovered, 22 Partly, 2 Failed, 1 Unsupported, 23 Healthy.

Four repairs made with an auto-found clip (one each from GoPro, Sony, Nikon and Canon) passed the
checks in `AGENTS.md`: the decoded frame count equals the index sample count, `ffmpeg -f null`
prints nothing, audio and video lengths agree, and a frame from the middle looks right.

Clips dropped on a slot that do not fit are refused with a reason:

| Clip dropped | Group | Shown |
|---|---|---|
| A GoPro original | Nikon | "recorded with GoPro HERO6 Black" |
| A FootageFix output | GoPro | "it is a FootageFix output, not a camera original" |

Almost no file in the corpus *needs* a clip any more: the engine rebuilds from built-in
profiles, parameter sets in the stream, or the Canon `repi` index. A group shows the slot when
files cut off before their index was saved have no clip beside them, or when files failed or
were only partly repaired.

## Camera from sibling files

A single dropped file whose camera is unknown is named from up to 6 healthy files in its folder.
An iPhone 7 file cut off before saving was named "iPhone 7" this way.

## Screenshots

Light and dark, at 1200 × 800 and 1024 × 700: empty, scanning, ready, clip slots, clip used,
repairing, each zoom (full, compact, wall), the band, a cut-off band, multi-select in both
views, the hero, and the synthetic wall. The display of the CI Mac is 1200 px wide, so the
window cannot reach 1280 × 800. The screenshots are kept outside the repo.

## Not covered

- A real drag onto a slot. The drop was tested through the same command (`job_use_clip`).
- A waveform for files whose detail lists no audio track.
- Two picture sizes of one codec when the group's mode is unknown: the read test cannot tell
  them apart.
