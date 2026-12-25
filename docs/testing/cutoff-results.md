# Damaged recordings: what FootageFix gets back

Two measurements: the engine after 0.1.1 without a healthy clip (2026-12-23), and the first one
(2026-12-02, [below](#first-measurement-2026-12-02)). Their numbers cannot be compared: the cases, the
built-in settings and the meaning of "usable" differ.

## Without a clip, 2026-12-23

### Method

- **Three fixed samples** from the general corpus, drawn by camera family and kind of damage with fixed seeds. No recording is
  in two of them. Files over 900 MB (real files: 3 GB) were left out.
  - **A** (133 cases) was used while fixing.
  - **B** (116) was held back. Its first run showed that Sony files 0.1.1 repairs now failed: the new phone settings
    had pushed the Sony ones off the list of settings that are tried. #121 fixes that and three smaller
    faults, one of them seen in B. So the B numbers of the final engine are no longer blind. The first run is given beside them.
  - **C** (66) was drawn after the last change and run once. It is the blind test of the final engine.
- **Damage**: healthy camera clips cut at 37 % or 91 %, without their index, reduced to the media data, with
  their first bytes zero, or with a block of zeros in the middle, with and without the index. 22 cases are real broken files.
- **Before** is release 0.1.1. **After** is the engine of pull request #121. Version 0.2.0 has five more
  fixes; [the check before the release](#check-before-020-2026-12-25) measured them.
- **No case may use settings from its own recording.** The built-in settings were made from healthy clips, and
  many of these clips are also the originals of the cases. Both runs therefore used, for each case, a set of
  settings built without that clip. This is what a stranger's file meets, and it lowers the "before" numbers too.

What counts, for each case:

- **Every frame**: at least as many frames as have undamaged bytes. After a hole some of these frames cannot be shown,
  because they build on lost ones, so files with zeros inside often miss this even when nothing more is possible.
- **Clean decode**: `ffmpeg -v error` prints nothing.
- **A/V ≤ 50 ms**: sound and picture have the same length.
- **Right rate**: the frame rate is within 0.2 % of the original's.
- **All four**: the strictest reading of "usable".

Real files have no original, so only a clean decode and the lengths can be checked there.

### All three samples, by damage

| Damage | Cases | Every frame | Clean decode | A/V ≤ 50 ms | Right rate | All four |
|---|---:|---|---|---|---|---|
| cut at 91 % | 47 | 37 → 42 of 47 | 29 → 43 of 47 | 33 → 39 of 47 | 29 → 34 of 47 | 14 → 23 of 47 |
| first bytes zero | 44 | 11 → 19 of 44 | 11 → 37 of 44 | 32 → 38 of 44 | 16 → 28 of 44 | 4 → 12 of 44 |
| cut at 37 % | 44 | 36 → 42 of 44 | 27 → 42 of 44 | 34 → 38 of 44 | 31 → 34 of 44 | 17 → 26 of 44 |
| no index | 43 | 34 → 40 of 43 | 19 → 38 of 43 | 39 → 43 of 43 | 22 → 33 of 43 | 10 → 29 of 43 |
| only the media data | 39 | 30 → 33 of 39 | 17 → 32 of 39 | 36 → 37 of 39 | 20 → 26 of 39 | 10 → 21 of 39 |
| zeros in the middle, no index | 38 | 13 → 6 of 38 | 6 → 31 of 38 | 29 → 34 of 38 | 13 → 22 of 38 | 2 → 3 of 38 |
| zeros in the middle | 38 | 5 → 5 of 38 | 35 → 35 of 38 | 36 → 36 of 38 | 2 → 2 of 38 | 2 → 2 of 38 |
| real broken files | 22 | — | 10 → 13 of 22 | 18 → 17 of 22 | — | — |
| **All** | **315** | **166 → 187 of 293** | **154 → 271 of 315** | **257 → 282 of 315** | **133 → 179 of 293** | **59 → 116 of 293** |

### All three samples, by camera family

| Family | Cases | Every frame | Clean decode | A/V ≤ 50 ms | Right rate | All four |
|---|---:|---|---|---|---|---|
| Apple | 56 | 35 → 33 of 56 | 22 → 49 of 56 | 44 → 48 of 56 | 32 → 31 of 56 | 4 → 12 of 56 |
| Canon | 56 | 29 → 37 of 56 | 34 → 50 of 56 | 43 → 54 of 56 | 25 → 41 of 56 | 20 → 29 of 56 |
| Sony | 49 | 22 → 36 of 49 | 20 → 46 of 49 | 39 → 48 of 49 | 19 → 21 of 49 | 8 → 17 of 49 |
| real broken files | 22 | — | 10 → 13 of 22 | 18 → 17 of 22 | — | — |
| DJI | 21 | 12 → 12 of 21 | 12 → 17 of 21 | 19 → 18 of 21 | 4 → 9 of 21 | 3 → 6 of 21 |
| GoPro | 21 | 14 → 13 of 21 | 7 → 18 of 21 | 19 → 19 of 21 | 9 → 14 of 21 | 4 → 12 of 21 |
| Insta360 | 21 | 13 → 12 of 21 | 13 → 20 of 21 | 21 → 21 of 21 | 12 → 12 of 21 | 7 → 10 of 21 |
| Apple (AVFoundation encodes) | 19 | 12 → 12 of 19 | 7 → 13 of 19 | 16 → 16 of 19 | 8 → 10 of 19 | 1 → 4 of 19 |
| Blackmagic | 14 | 8 → 8 of 14 | 8 → 14 of 14 | 13 → 13 of 14 | 4 → 10 of 14 | 3 → 7 of 14 |
| Panasonic | 11 | 8 → 8 of 11 | 6 → 11 of 11 | 8 → 8 of 11 | 9 → 10 of 11 | 2 → 6 of 11 |
| Nikon | 9 | 5 → 5 of 9 | 5 → 6 of 9 | 7 → 7 of 9 | 2 → 8 of 9 | 0 → 3 of 9 |
| Fragmented MP4 | 9 | 6 → 6 of 9 | 7 → 7 of 9 | 7 → 6 of 9 | 7 → 7 of 9 | 5 → 5 of 9 |
| Fujifilm | 7 | 2 → 5 of 7 | 3 → 7 of 7 | 3 → 7 of 7 | 2 → 6 of 7 | 2 → 5 of 7 |
| **All** | **315** | **166 → 187 of 293** | **154 → 271 of 315** | **257 → 282 of 315** | **133 → 179 of 293** | **59 → 116 of 293** |

### Sample A (used while fixing)

| Family | Cases | Every frame | Clean decode | A/V ≤ 50 ms | Right rate | All four |
|---|---:|---|---|---|---|---|
| Apple | 21 | 15 → 15 of 21 | 8 → 18 of 21 | 18 → 18 of 21 | 14 → 12 of 21 | 1 → 3 of 21 |
| Canon | 21 | 12 → 14 of 21 | 15 → 20 of 21 | 18 → 20 of 21 | 12 → 17 of 21 | 10 → 14 of 21 |
| Sony | 21 | 8 → 11 of 21 | 6 → 18 of 21 | 18 → 20 of 21 | 9 → 10 of 21 | 3 → 7 of 21 |
| real broken files | 11 | — | 5 → 7 of 11 | 9 → 9 of 11 | — | — |
| Blackmagic | 7 | 4 → 4 of 7 | 6 → 7 of 7 | 7 → 7 of 7 | 4 → 4 of 7 | 3 → 3 of 7 |
| DJI | 7 | 4 → 4 of 7 | 5 → 6 of 7 | 6 → 6 of 7 | 1 → 2 of 7 | 1 → 2 of 7 |
| Fujifilm | 7 | 2 → 5 of 7 | 3 → 7 of 7 | 3 → 7 of 7 | 2 → 6 of 7 | 2 → 5 of 7 |
| GoPro | 7 | 4 → 4 of 7 | 2 → 6 of 7 | 6 → 6 of 7 | 1 → 4 of 7 | 1 → 4 of 7 |
| Insta360 | 7 | 4 → 4 of 7 | 2 → 7 of 7 | 7 → 7 of 7 | 3 → 3 of 7 | 1 → 3 of 7 |
| Nikon | 7 | 3 → 3 of 7 | 3 → 4 of 7 | 5 → 5 of 7 | 2 → 6 of 7 | 0 → 1 of 7 |
| Panasonic | 7 | 6 → 5 of 7 | 3 → 7 of 7 | 6 → 6 of 7 | 6 → 6 of 7 | 1 → 4 of 7 |
| Apple (AVFoundation encodes) | 7 | 4 → 4 of 7 | 3 → 7 of 7 | 7 → 7 of 7 | 3 → 3 of 7 | 1 → 2 of 7 |
| Fragmented MP4 | 3 | 2 → 2 of 3 | 2 → 2 of 3 | 3 → 2 of 3 | 2 → 2 of 3 | 2 → 2 of 3 |
| **All** | **133** | **68 → 75 of 122** | **63 → 116 of 133** | **113 → 120 of 133** | **59 → 75 of 122** | **26 → 50 of 122** |

### Sample B (held back, then used for #121)

| Family | Cases | Every frame | Clean decode | A/V ≤ 50 ms | Right rate | All four |
|---|---:|---|---|---|---|---|
| Apple | 21 | 12 → 11 of 21 | 10 → 20 of 21 | 14 → 16 of 21 | 10 → 10 of 21 | 1 → 4 of 21 |
| Canon | 21 | 13 → 15 of 21 | 12 → 18 of 21 | 17 → 20 of 21 | 8 → 16 of 21 | 6 → 10 of 21 |
| Sony | 21 | 13 → 18 of 21 | 14 → 21 of 21 | 19 → 21 of 21 | 9 → 10 of 21 | 5 → 9 of 21 |
| real broken files | 11 | — | 5 → 6 of 11 | 9 → 8 of 11 | — | — |
| Blackmagic | 7 | 4 → 4 of 7 | 2 → 7 of 7 | 6 → 6 of 7 | 0 → 6 of 7 | 0 → 4 of 7 |
| DJI | 7 | 4 → 4 of 7 | 3 → 5 of 7 | 7 → 6 of 7 | 2 → 5 of 7 | 2 → 3 of 7 |
| GoPro | 7 | 5 → 5 of 7 | 4 → 7 of 7 | 7 → 7 of 7 | 5 → 5 of 7 | 3 → 4 of 7 |
| Insta360 | 7 | 4 → 4 of 7 | 5 → 7 of 7 | 7 → 7 of 7 | 4 → 4 of 7 | 2 → 3 of 7 |
| Apple (AVFoundation encodes) | 7 | 4 → 4 of 7 | 4 → 5 of 7 | 4 → 4 of 7 | 1 → 3 of 7 | 0 → 2 of 7 |
| Fragmented MP4 | 3 | 2 → 2 of 3 | 3 → 3 of 3 | 2 → 2 of 3 | 3 → 3 of 3 | 1 → 1 of 3 |
| Nikon | 2 | 2 → 2 of 2 | 2 → 2 of 2 | 2 → 2 of 2 | 0 → 2 of 2 | 0 → 2 of 2 |
| Panasonic | 2 | 0 → 1 of 2 | 1 → 2 of 2 | 1 → 1 of 2 | 1 → 2 of 2 | 0 → 1 of 2 |
| **All** | **116** | **63 → 70 of 105** | **65 → 103 of 116** | **95 → 100 of 116** | **43 → 66 of 105** | **20 → 43 of 105** |

The first, blind run, before #121 (0.1.1 → then): clean decode 65 → 87 of 116, every frame 63 → 56 of 105, all four 20 → 35 of 105. The
lost frames were nearly all in Sony files.

### Sample C (blind)

| Family | Cases | Every frame | Clean decode | A/V ≤ 50 ms | Right rate | All four |
|---|---:|---|---|---|---|---|
| Apple | 14 | 8 → 7 of 14 | 4 → 11 of 14 | 12 → 14 of 14 | 8 → 9 of 14 | 2 → 5 of 14 |
| Canon | 14 | 4 → 8 of 14 | 7 → 12 of 14 | 8 → 14 of 14 | 5 → 8 of 14 | 4 → 5 of 14 |
| DJI | 7 | 4 → 4 of 7 | 4 → 6 of 7 | 6 → 6 of 7 | 1 → 2 of 7 | 0 → 1 of 7 |
| GoPro | 7 | 5 → 4 of 7 | 1 → 5 of 7 | 6 → 6 of 7 | 3 → 5 of 7 | 0 → 4 of 7 |
| Insta360 | 7 | 5 → 4 of 7 | 6 → 6 of 7 | 7 → 7 of 7 | 5 → 5 of 7 | 4 → 4 of 7 |
| Sony | 7 | 1 → 7 of 7 | 0 → 7 of 7 | 2 → 7 of 7 | 1 → 1 of 7 | 0 → 1 of 7 |
| Apple (AVFoundation encodes) | 5 | 4 → 4 of 5 | 0 → 1 of 5 | 5 → 5 of 5 | 4 → 4 of 5 | 0 → 0 of 5 |
| Fragmented MP4 | 3 | 2 → 2 of 3 | 2 → 2 of 3 | 2 → 2 of 3 | 2 → 2 of 3 | 2 → 2 of 3 |
| Panasonic | 2 | 2 → 2 of 2 | 2 → 2 of 2 | 1 → 1 of 2 | 2 → 2 of 2 | 1 → 1 of 2 |
| **All** | **66** | **35 → 42 of 66** | **26 → 52 of 66** | **49 → 62 of 66** | **31 → 38 of 66** | **13 → 23 of 66** |

### Uncompressed sound

Length says nothing about content. In the cases with PCM sound, each stretch of 8,192 decoded bytes was compared with the same
place in the original, and the shares were added up: 8.4 → 35.3 of 51 cases in sample A, 6.5 → 24.3 of 38 in B and
2.1 → 11.7 of 19 in C. Stretches of silence are not counted. A cut file cannot reach a full share. Version 0.1.1 often
wrote the sound into the wrong track, with the wrong byte order, or moved by part of a sample, and nothing in its report said so.

### Check before 0.2.0 (2026-12-25)

A last comparison of 0.1.1 and the engine of 0.2.0, both with the built-in settings they ship with. Some of these settings
were made from the originals of the cases, so these numbers are higher than the ones above.

**Without a healthy clip:** 121 damaged copies. No copy came out worse in a way that a user would notice.

| 121 copies | 0.1.1 | 0.2.0 |
|---|---:|---:|
| File written | 110 | 115 |
| Clean decode | 81 | 114 |
| Pictures identical to the original | 90,811 | 93,102 |
| Wrong pictures | 4,204 | 2,891 |

- One copy no longer gets a file: 0.1.1 wrote one with 22 pictures, all of them wrong.
- Most of the wrong pictures that are left (2,459) come from one phone recording and are the same in both versions. The cause is not known.

**With a healthy clip from the same camera:** 101 cases: 71 damaged copies, 20 real broken files and 10 Canon `.DAT` files. None came out worse
than with 0.1.1.

The check found five faults that 0.1.1 did not have. They were fixed before the release, and the affected cases were measured again:
#127 (GoPro HERO6 with a hole), #128 and #131 (Sony A7 IV), #129 (a healthy download was "repaired") and #130 (settings of fast recordings).

### Android phones

The general corpus has no Android phones. 49 public clips were used, published by their authors on Zenodo under CC BY 4.0
or CC0: Samsung Galaxy, Google Pixel, Xiaomi Redmi, Motorola, and phones that state only their Android version (6 to 14).
They are not in this repository. The start of each clip (up to 48 MB) was damaged in three ways: cut off, first 3 % zero, 3 % in the
middle zero, always without the index. No case could use settings from a clip of the same Zenodo record.

| 147 copies, without a clip | 0.1.1 | #121 |
|---|---:|---:|
| Every frame that can be shown | 14 | 119 |
| Clean decode | 0 | 123 |
| A/V ≤ 50 ms | 61 | 143 |
| Right length (within 1 % or 0.1 s) | 3 | 119 |

- Ten of the misses under "every frame" are one frame short and decode cleanly.
- **Weak when no clip of the same model is known**: Pixel 10, Galaxy S24, Motorola edge 40 neo, Xiaomi 2412DPC0AG, one
  unnamed Samsung and one phone with Android 6. Their own settings are built in now, so the same mode should work better than
  measured here.
- **Built-in settings exist for** Galaxy S21 Ultra, S22 Ultra, S23, S23 FE, S23 Ultra, S24, S24 Ultra, S25, A06, A14, A14 5G,
  A35 and A54; Pixel 7, 8, 8 Pro, 9a and 10; Redmi Note 10 Pro, 11, 13 and 13 Pro 5G, Xiaomi 2412DPC0AG; Motorola edge 30,
  edge 40 neo, moto g8 plus, g play 2023 and g 5G 2024. Each covers the modes of the clips found, not every mode of the phone.
- **No free original was found for** OnePlus, Oppo, Huawei, Honor, Sony Xperia, Nothing, Pixel 1 to 6 and folding phones.

### What got worse

15 of the 315 cases lost at least one of the five marks.

- **No longer kept: damaged frames.** 0.1.1 kept pictures from inside a hole, which then showed as errors. The new engine
  leaves them out, so seven copies with zeros in the middle and no index have 2 to 35 frames fewer and decode without an error. In one of them, an
  Insta360 clip of 24 frames, ffmpeg had not complained about the two frames that are now left out.
- **Frame rate**: an iPad Pro clip (two cases) gets 30.46 instead of 29.98 frames per second, and a 1.4-second GoPro
  clip 59.94 instead of 23.98. All three reports say that the timing is estimated.
- **Sound length**: a 25-frame Canon EOS R5 Mark II clip, a DJI clip in which no picture decodes before or after, and one real
  file that is unusable before and after.
- **An honest failure** where 0.1.1 saved 22 of 871 frames with 63 errors (a fragmented web video).
- **A measuring fault**: the frames of one 8-minute iPhone file could not be counted in time on a busy computer. The
  repair itself reports all 14,063 frames. A second count is still to be done.
- Not in the count, because it was bad before too: an iPhone clip in sample C got 5 pictures from a wrong camera's
  settings, and none could be shown. 0.1.1 failed honestly there. #122 rejects such a result.

### What is left

- Canon EOS 5D Mark IV without an index: twice the right frame rate and wrong sound. The built-in settings of a
  similar mode state another chunk size.
- A Canon EOS R5 Mark II clip of 25 frames with zeros in the middle and no index still gives decode errors.
- Nikon Zf, one iPhone 13 Pro mode and some AVFoundation encodes: no other clip's settings fit. A healthy clip is needed.
- Four real broken files (`r05`, `r08`, `r10`, `r20`) match no built-in settings and come out full of decode errors.
- Fragmented and AV1 files with zeroed first bytes are not recognized.
- 30 of the damaged copies have an original whose frame rate is not on record. They count as a miss under "right rate" and
  "all four", before and after.
- **The search for picture settings stops after 120 s.** On a slow or busy computer the right ones may not be reached. One
  phone copy (Galaxy S22 Ultra, cut off) decoded cleanly with the build before and gave 384 errors in the final run, on an
  overloaded computer. The time limit is the likely cause; that is not proven.
- **Not measured**: the new engine with a healthy clip; the quality gate on private recordings (its first
  baseline waits for a quiet computer); and the engine with #122.

## First measurement (2026-12-02)

> **Two faults of this run, found on 2026-12-23.** Without a clip, a case could use built-in settings made from its
> own original. With a clip, the synthetic cases were given their own original as the clip, although this page
> said never. Both make the "after" numbers too good. They are kept as a record of what was run.

### What this measures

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

### The runs

| Run | Build | Clip | Cases |
|---|---|---|---:|
| before | `c4f0106` (main on 2026-12-01) | none | 705 (193 used here) |
| after | `2a738b8` (main with the M3-review fixes); the last 16 cases with `4621894`, whose output is byte-identical and only faster | none (built-in profiles, in-band settings) | 193 |
| after, with a clip | `2a738b8` | a healthy clip (synthetic cases: the case's own original) | 193 |

The after runs used a **stratified sample of 193 of the 705 cases**: up to three cases from
each of 78 strata (camera family × damage type), drawn with a fixed seed (20261202). The full
705-case runs at background priority would have taken more than a day of CI pauses. No
"before, with a clip" run exists, so the clip column has no before value.

The runs ran at background priority. They paused for CI gates and batch windows and then
resumed. A pause does not count against a case's time limit. If a run stops, it restarts and
skips every case that already has a result.

### By damage type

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

### By camera family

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

### What is left

- **Clean decode without a clip** is the largest gap (63 % against 78 % with a clip). Apple is
  the clearest case: 84 % have every frame but 49 % decode cleanly; with a clip, 84 %. The
  causes were found later: the ends of AAC frames were guessed, and settings that do not
  belong together were taken as one bundle (#97, #99, #102).
- **Sony** (33 % every frame without a clip, 67 % with one) and **Canon** (57 % and 79 %): the
  built-in profiles do not cover every recording mode these cases use.
- **`zero_header`** stays the hardest damage: 44 % usable without a clip.
- Before PR #19, a Sony 7S III file with four PCM tracks ran for over an hour while the
  scanner probed 50 built-in profiles. It now takes 81 s.

The raw results, per-case logs and the summary tools stay outside the repo with the corpus.
