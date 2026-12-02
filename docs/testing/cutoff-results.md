# Cut-off recordings: before and after (2026-12-02)

## What this measures

A *cut-off recording* is a video file whose camera or app stopped writing before the file was
finished: the battery died, the card was pulled, or the app crashed. The video data is usually
still in the file, but the index that players need (the `moov` box) is missing, incomplete or
overwritten. This is the most common damage people bring to FootageFix, and the founder's first
priority.

The *cut-off set* is 705 cases from the general corpus (`cutoff_ids.json`, kept outside the repo
with the corpus):

- synthetic cases: healthy camera clips damaged on purpose in five ways: `truncated_37` and
  `truncated_91` (the file ends at 37 % or 91 %), `no_moov` (no index), `mdat_only` (only the
  media data, no file header), `zero_header` (the first bytes are zeros);
- real cases: broken files collected from real cameras and apps.

Each case runs through `footagefix fix --json --try-all` and is measured as `AGENTS.md`
describes:

- **Every frame**: the output has as many video frames as the healthy original (synthetic only;
  for `zero_header`, the frames that can still decode);
- **Clean decode**: `ffmpeg -v error` prints nothing;
- **A/V ≤ 50 ms**: audio and video durations differ by 50 ms or less;
- **Needs a clip**: the case is usable (every frame and a clean decode) with a healthy clip from
  the same camera, but not without one.

## The runs

| Run | Build | Clip | Cases |
|---|---|---|---:|
| before | `c4f0106` (main on 2026-12-01) | none | 705 (193 used here) |
| after | `2a738b8` (main with the M3-review fixes); the last 16 cases with `4621894`, whose output is byte-identical and only faster | none (built-in profiles, in-band settings) | 193 |
| after, with a clip | `2a738b8` | a healthy clip from the same camera folder (never the case's own original) | 193 |

The after runs used a **stratified sample of 193 of the 705 cases**: up to three cases from
each of 78 strata (camera family × damage type), drawn with a fixed seed (20261202). The full
705-case runs at background priority would have taken more than a day of CI pauses. No
"before, with a clip" run exists, so the clip column has no before value.

The runs ran at background priority. They paused for CI gates and batch windows and then
resumed. A pause does not count against a case's time limit. If a run stops, it restarts and
skips every case that already has a result.

## By damage type

Every frame / clean decode / A/V ≤ 50 ms / usable (every frame and clean):

| Damage | Cases | Before | After | After, with a clip |
|---|---:|---|---|---|
| `truncated_37` | 34 | 35 / 38 / 24 / 35 % | 82 / 79 / 71 / 76 % | 85 / 85 / 74 / 82 % |
| `truncated_91` | 39 | 23 / 28 / 21 / 23 % | 77 / 74 / 74 / 69 % | 82 / 85 / 79 / 79 % |
| `no_moov` | 35 | 3 / 3 / 0 / 3 % | 77 / 66 / 80 / 66 % | 91 / 83 / 86 / 83 % |
| `mdat_only` | 31 | 0 / 0 / 0 / 0 % | 87 / 58 / 94 / 55 % | 97 / 81 / 100 / 77 % |
| `zero_header` | 34 | 0 / 0 / 0 / 0 % | 62 / 44 / 79 / 44 % | 68 / 68 / 85 / 56 % |
| real files | 20 | — / 10 / 5 / 10 % | — / 50 / 75 / 50 % | — / 60 / 85 / 60 % |
| **All** | **193** | **13 / 14 / 9 / 12 %** | **77 / 63 / 79 / 61 %** | **84 / 78 / 84 / 74 %** |

## By camera family

| Family | Cases | Every frame (before → after → with clip) | Clean decode | A/V ≤ 50 ms | Needs a clip |
|---|---:|---|---|---|---:|
| Fragmented MP4 | 3 | 67 % → 67 % → 67 % | 67 % → 67 % → 100 % | 33 % → 67 % → 67 % | 0 |
| Apple | 37 | 5 % → 84 % → 86 % | 5 % → 49 % → 84 % | 0 % → 86 % → 86 % | 10 |
| Apple (AVFoundation encodes) | 10 | 10 % → 90 % → 90 % | 10 % → 60 % → 70 % | 0 % → 80 % → 80 % | 1 |
| Blackmagic | 5 | 0 % → 100 % → 100 % | 0 % → 100 % → 100 % | 0 % → 100 % → 100 % | 0 |
| Canon | 28 | 25 % → 57 % → 79 % | 36 % → 68 % → 89 % | 32 % → 79 % → 89 % | 6 |
| DJI | 27 | 11 % → 89 % → 89 % | 11 % → 78 % → 81 % | 7 % → 89 % → 89 % | 1 |
| Fujifilm | 5 | 40 % → 80 % → 80 % | 40 % → 80 % → 80 % | 40 % → 80 % → 80 % | 0 |
| GoPro | 20 | 10 % → 100 % → 100 % | 10 % → 95 % → 95 % | 10 % → 100 % → 100 % | 0 |
| Insta360 | 10 | 0 % → 60 % → 60 % | 0 % → 40 % → 40 % | 0 % → 70 % → 70 % | 0 |
| Nikon | 5 | 20 % → 100 % → 100 % | 20 % → 100 % → 100 % | 0 % → 80 % → 80 % | 0 |
| Panasonic | 5 | 40 % → 100 % → 100 % | 40 % → 60 % → 60 % | 0 % → 60 % → 60 % | 0 |
| Sony | 18 | 0 % → 33 % → 67 % | 0 % → 33 % → 61 % | 0 % → 33 % → 67 % | 5 |
| real files | 20 | — → — → — | 10 % → 50 % → 60 % | 5 % → 75 % → 85 % | 3 |
| **All** | 193 | 13 % → 77 % → 84 % | 14 % → 63 % → 78 % | 9 % → 79 % → 84 % | 26 |

Where the settings came from in the after runs (repaired cases): without a clip, 120 from a
built-in camera profile, 26 from the file's own index, 11 from settings in the video stream and
8 from a header left in the file; with a clip, 143 from the clip.

## What is left

- **Clean decode without a clip** is the largest gap (63 % against 78 % with a clip). Apple is
  the clearest case: 84 % have every frame but 49 % decode cleanly; with a clip, 84 %. The
  cause is not traced yet: the frames are all there, but ffmpeg reports errors that a
  clip's settings avoid.
- **Sony** (33 % every frame without a clip, 67 % with one) and **Canon** (57 % and 79 %): the
  built-in profiles do not cover every recording mode these cases use.
- **`zero_header`** stays the hardest damage: 44 % usable without a clip.
- Before PR #19, a Sony 7S III file with four PCM tracks ran for over an hour while the
  scanner probed 50 built-in profiles. It now takes 81 s.

The raw results, per-case logs and the summary tools stay outside the repo with the corpus.
