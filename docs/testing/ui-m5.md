# M5 interface: test results (2026-12-02)

What was measured for M5 of the "Strips + List" interface and the fixes from the M3 review.
Machine: the Mac Studio, at background priority (`taskpolicy -b`), with the release build and
the dev hooks (`FOOTAGEFIX_DEV_AUTORUN` with `"m5": true`, see `docs/dev/rust-learnings.md`).

The real-media runs used the M3 test folder, rebuilt from the M3 report: the same 99 files (4.0
GB, 27 camera groups) copied by size from the general corpus. Two GoPro files of the same size
both came from the same damaged corpus copy, so one GoPro file that M3 showed as Recovered is
Partly here. The scratch copy was deleted after the runs.

## Fixes from the M3 review

| Finding | Fix | Check |
|---|---|---|
| A 1 s clip was a sliver beside a 15-minute one | Each strip fills the row at its own length; the length is printed ("0.6 s" under ten seconds). "To scale" keeps the old cross-file scale as an option | Screens `strips-own`, `strips-to-scale` |
| The barcode wall was a few tiny columns with 99 files | `model::wall_fit` picks the line pitch (5 to 28 px) and the columns so the wall fills the area; bars use a log scale | 99 files: 5 columns of 28 px lines. 2,000 files: 20 columns of 5 px lines, 1.3 screens (unchanged) |
| Generic camera names | GoPro's `GPRO` firmware block in the media data; `CAEP` and `niko` brands; a file type signature shared across the job; zeroed-header files take their folder's name | See below |
| Labels outside their lanes | The band header keeps one line (ellipsis); start and end markers of a narrow span merge; markers and ruler labels near an edge anchor inside | Screens `band`, `band-cutoff` at 1024 × 700 |

### Camera names, same 99 files

| | Maker only ("Canon camera", "GoPro camera · HEVC 3840 × 2160") | Unknown |
|---|---:|---:|
| M3 | 14 files in 5 groups | 4 |
| M5 | 5 files, all Insta360 | 4 |

Named now: Canon EOS 70D (signature `qt  /20070900/qt  ,CAEP`), DJI FC330 (`qt  /20140200`),
Nikon Z f (`qt  /20160900/qt  ,niko`) and GoPro HERO6 Black (firmware `HD6.01…` in the media
data). No Insta360 file in the folder names its model. The 4 unknown files are exports and a
file with no known structure.

## Accessibility

- Keyboard: every action in both views has a key (`docs/user/guide.md`, "Keyboard"). The wall
  moves with ← → ↑ ↓. Focus rings show for keyboard focus only.
- Screen readers: the list is a `listbox` with `aria-activedescendant`; each row is an `option`
  whose label reads name, outcome, length, loss, camera and folder. A polite live region reads
  the selected file (the wall has no row elements) and the job's start, pause and end. Chips and
  toggles carry `aria-pressed`, the inspector tabs `role="tab"`, the progress bars
  `role="progressbar"`.
- Colour-blind check: the wall and strips screenshots, run through deuteranopia and protanopia
  matrices, still tell every outcome apart by shape: Recovered solid, Partly half-filled,
  Healthy an outline, Failed an outline with a diagonal, Unsupported a dashed outline. The icons
  already differed in shape.
- Reduced motion: with the system setting on, spinners and transitions stop.
- Not done: a pass with VoiceOver and NVDA by hand.

## Settings and OS integration

| Item | Result |
|---|---|
| Settings sheet | Output, repairs at once, keep awake, notification, preview cache (100 MB to 2 GB, now in use, Clear cache). Opens from the gear, "Save to" and ⌘, |
| Dock / taskbar progress | `set_progress_bar` while repairs run; paused shows as paused; cleared at the end |
| Keep awake | `caffeinate -i -w <pid>` on macOS, `SetThreadExecutionState` on Windows, while repairs run and not paused |
| Notification | When a job of 30 s or more ends: title "Repairs finished", text "51 recovered, 22 partly recovered, 2 could not be repaired." `os::plan` is unit-tested; the banner itself was not checked by eye on the CI Mac |
| Clear cache | Deletes every cached frame and waveform; rows on screen ask again |

Errors: disk full, read-only, an input that cannot be opened and a missing input each give a
title and a next step (`error::format_tests`). With no ffmpeg, the job shows one notice: repairs
still run, unchecked and without previews.

## Performance, 2,000 synthetic rows

| View (1200 × 800) | Step p50 | Step p95 | Step max | Steps over 16.7 ms |
|---|---:|---:|---:|---:|
| Strips, full rows | 4 ms | 6 ms | 8 ms | 0 |
| Strips, barcode | 4 ms | 6 ms | 9 ms | 0 |
| Wall | 1 ms | 1 ms | 2 ms | 0 |
| List | 4 ms | 7 ms | 10 ms | 0 |

The 1024 × 700 synthetic run did not run: a CI gate held it until the time limit.

## Windows

The dev build `0.0.0-dev+163c0ce` (NSIS installer), on the Windows 11 build VM, at 2560 × 1440
and a 1280 × 800 window. The installer ran silently (`/S`) and put the app, `ffmpeg.exe` and
`ffprobe.exe` in the user's local app folder. The app was started in the signed-in desktop
session by a one-off interactive scheduled task (ssh's session 0 has no desktop) with the dev
autorun on a 15-file test folder (GoPro HERO6, iPhone 7, iPhone SE), and the harness took a
screenshot at every M5 screen, light and dark.

| Check | Result |
|---|---|
| Scan, read, repair | 15 files read in 5.6 s; 11 repaired in 13 s: 5 Recovered, 6 Partly, 4 Healthy |
| Camera names | GoPro HERO6 Black 5, iPhone 7 5, iPhone SE (2nd generation) 5 |
| Screens | All 32 screens drew as on macOS: strips, to scale, band, wall, compact, List, Settings |
| Diagnosis and outcome | A damaged GoPro file reads "Cut off before saving" and "Damage mid-file" with the lost span |
| Reveal button | Reads "Show in Explorer" |
| Uninstall (`/S`) | Removes the app folder. WebView2's data folder stays, as with every Tauri app |

Broke on Windows: Settings named the fallback folder "Movies/FootageFix"; the back-end already
uses the Videos folder. Fixed: the label is "Videos\\FootageFix" on Windows.

## Screenshots

Light and dark, at 1200 × 800 (the CI Mac's display is 1200 px wide, so 1280 × 800 is not
possible) and 1024 × 700: strips at their own scale and to scale, the band (damaged and cut
off), the wall (flat, a file picked, by camera), compact strips, the List with the inspector and
the Settings sheet; plus the job from empty to done at 1200 × 800 and colour-blind simulations.
They are kept outside the repo.
