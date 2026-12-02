# M1 interface: test results (2026-12-02)

What was measured for M1 of the "Strips + List" interface, and how. Machine: the Mac Studio
(36 cores), every run at background priority (`taskpolicy -b`), release build.

## Folder walk (ingest)

| Tree | Entries | Videos found | Walk time |
|---|---|---|---|
| Synthetic: 10,000 files in 100 folders, 1 in 10 a video, the rest `.THM`, `.XML`, `.JPG` | 10,150 | 1,000 | 0.04 s |
| A copied corpus folder (`Shoot`), 46 folders, damaged copies, `truth.json` files, proxies | 676 | 254 | 0.06 s |

The first test is `walk::tests::ten_thousand_files_walk_in_seconds` (ignored by default):
`cargo test -p footagefix-app --release --lib -- --ignored --nocapture ten_thousand`.
Diagnosis of all 254 videos (4 workers) took 4.6 s after the walk.

## The list with 2,000 files

The synthetic job (`{"synthetic": {"n": 2000, "rate": 150}}`) scrolls the list from top to
bottom and back in 240 steps while rows change state. Each step's cost is the page's own work:
the scroll signal, the visible range, the row updates and the forced style and layout.

| Events | Step p50 | Step p95 | Step max | Steps over 16.7 ms | Rows in the page |
|---|---|---|---|---|---|
| Few (1 file a second) | 4 ms | 6 ms | 6 ms | 0 of 241 | 30–38 |
| Streaming (repairs finishing while scrolling) | 4 ms | 6 ms | 7 ms | 0 of 241 | 30 |

Only the visible rows exist (30–38 of 2,000). The web view's own frame rate could not be
measured: macOS throttles a window that is not frontmost to about 3 frames a second on this
CI Mac (`idle_fps` 2.5 with nothing to draw). Measure frame rate by hand on a desktop Mac.

## A real folder, end to end

254 videos (damaged copies from the general corpus, 43 camera modes, plus a few unsupported
and real broken files), copied read-only into a scratch folder.

1. Dropped through the dev hook; walked, read, then repaired with 2 workers.
2. Killed with `kill -9` 25 s into the repairs: 27 files finished, 2 in work, 203 waiting. The
   2 in work had left hidden `.footagefix-work` folders next to their outputs.
3. Relaunched: the job reopened **paused** with the notice "FootageFix closed before this job
   finished. 205 files will start again when you press Resume (2 had started; their partial
   files were deleted)". The work folders were gone. Resume finished the job in 193 s.
4. Result: 149 Recovered, 79 Partly, 4 Failed, 22 Unsupported. All 228 outputs sit next to
   their originals as `<name>_repaired.mp4`; none became `-2` (the interrupted files reused
   their names). The CSV has 254 rows and lists each output.
5. Spot checks of six outputs: the decoded frame count equals the index's sample count, audio
   and video lengths agree within one frame, and five of six decode with no error. A middle
   frame was extracted and looked at.

Screenshots of every state in both themes, and at 1024 × 700, are outside the repository (they
show real footage).
