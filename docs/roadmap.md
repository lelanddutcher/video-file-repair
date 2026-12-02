# FootageFix — roadmap

Status and next steps as of 2026-11-28. `PLAN.md` holds the goal and the numbered open work;
this file orders that work into phases and records the baseline numbers each phase must beat.

## Where we are

- **Repo:** `lelanddutcher/video-file-repair`, private. It stays private until the public gate
  below is met.
- **Engine and CLI:** `footagefix fix` diagnoses a file and then runs the strategy pipeline:
  remux → canon_repi → builtin_profile → generic_scan → card_carve → salvage (not built). It
  scores each result out of 1000 and keeps the best.
- **App:** the main screen repairs any video with the pipeline (Phase 3, `feat/app-general-repair`);
  DATfix's Canon `.DAT` and memory-card flows are one click away.
- **Merged:** `fix/scan-accuracy` (scan fixes).
- **Merged:** `fix/engine-round2` (Phase 1 round 2).
- **This branch:** `feat/prores-av1-audio`, Phase 2 items 1–3: ProRes and AV1 scanning; AC-3,
  E-AC-3 and Opus audio; APAC and variable-bit-rate Opus are left out and reported.
- **Cut-off recordings:** 61 % of a 193-case sample are usable without a healthy clip, up
  from 12 %; 74 % with one (`docs/testing/cutoff-results.md`, 2026-12-02).
- **Sibling project:** DATfix (`lelanddutcher/dat-file-repair`) went public on 2026-11-27 as
  v0.1.0, with a notarized Mac installer. FootageFix's `canon_repi` strategy is DATfix's engine.

## Current numbers (round 2 measured; Phase 2 projected, 2026-11-28)

The full general corpus: 1,088 cases.
- "Synthetic" cases are healthy camera clips that were damaged on purpose.
- "Real" cases are broken files collected from real cameras and editing apps.

A case passes only when it has all three:
- every frame,
- a clean decode,
- audio within 50 ms of video.

"Every frame" means the truth's count of intact video samples. For a zeroed block under an
intact index (`zeroed_mid`), some intact frames cannot decode: they refer to a damaged frame
until the next keyframe. The second figure counts those cases against the frames that can
decode (intact frames minus the rest of each damaged GOP).

| Measure | Baseline | Round 2 | Now (Phase 2) | Target for a public beta |
|---|---:|---:|---:|---:|
| Synthetic cases that pass all three | 215 / 895 (24 %) | 260 / 895 (29 %); 339 (38 %) with the decodable count for `zeroed_mid` | 287 / 895 (32 %); 366 (41 %) with the decodable count | 70 % |
| Real broken files with any usable output | 14 / 37 (38 %) | 15 / 37 (41 %) | 21 / 37 (57 %) | 60 % |
| Cases that score ≥ 900 with < 95 % of frames | 34 | 17 | 17 | 0 |
| Timeouts at 10 minutes | 1 | 0 | 0 | 0 |

"Now (Phase 2)" is round 2 plus a re-run of every case Phase 2 changes: the 27 ProRes cases,
the 18 AV1 cases and the 8 iPhone cases with APAC audio (commit 4abe5ff). A full re-run of all
1,088 cases at background priority was started and had not finished when this was written; CI
gates paused it for most of the day. Its results replace this column when they land.

Phase 2 cases, round 2 → now (all 45 ProRes and AV1 cases failed in round 2: the scan could not
read their frames):

| Group | Repaired | Every frame | Pass all three | Notes |
|---|---:|---:|---:|---|
| ProRes, damaged copies (4 originals) | 22 / 22 | 22 / 22 | 18 / 22 | The 4 misses are `zero_header` and `mdat_only` copies whose audio is 0.2–2 s off. |
| ProRes, real | 5 / 5 | — | — | 4 pass every check in `AGENTS.md` (scores 999–1000); an iPhone ProRes copy scores 836 (5 AAC timing errors). |
| AV1, damaged copies (9 originals) | 16 / 16 | 9 / 16 | 9 / 16 | Every `no_moov` copy is whole (950–1000). The 7 `zeroed_mid_no_moov` copies find frames again only at the next keyframe (501–786). |
| AV1, real | 1 / 2 | — | — | An encode: 3,600 frames, score 999. A transcoder's temp file finds no frames: its encoder settings differ from the reference. |
| iPhone with APAC audio (7 damaged copies) | 7 / 7 | 4 / 7 | 0 / 7 | Same as round 2, but scores rose from 565–1000 to 628–1000: A/V offsets fell from 0.2–0.65 s to 0–0.14 s and decode errors from 7–85 to 3–75. APAC is left out and reported; the errors left are AAC timestamp warnings. |

By damage type (median score; share with full frames):

| Damage | Baseline median | Now | Baseline full frames | Now |
|---|---:|---:|---:|---:|
| no index (`no_moov`) | 900 | 1000 | 79 % | 85 % |
| bare media data (`mdat_only`) | 900 | 900 | 76 % | 84 % |
| cut at 37 % | 900 | 979 | 75 % | 85 % |
| cut at 91 % | 900 | 937 | 72 % | 76 % |
| zeroed header | 694 | 811 | 23 % | 23 % |
| zeroed block, no index | 800 | 821 | 21 % | 23 % |
| zeroed block, index intact | 0 | 1000 | 0 % | 87 % (decodable count) |
| fragmented MP4, cut in last fragment | 0 | 1000 | 0 % | 100 % |

Notes on the comparison:
- The baseline ran at commit a3e9dda, before `fix/scan-accuracy` merged. Part of the gain on
  `no_moov`, `mdat_only` and the cuts comes from that branch, not from round 2. Round 2 owns the
  `zeroed_mid`, fragmented and reference-clip changes.
- `zeroed_mid`: 103 of 105 are now repaired (101 decode cleanly); 2 are correctly left alone
  (the zeros fall only on PCM audio, which plays as silence).
- The 17 high-score, low-frame cases are now all `zero_header`, `zeroed_mid_no_moov` and four
  `remux` cuts of very short clips (3–20 frames). The scorer has no index to compare against for
  the first two; the scan finds 77–94 % of frames there.
- Timeouts: the run used 8 jobs at background priority on a busy CI machine, and 8 cases hit the
  10-minute limit from CPU starvation. Run alone (2 jobs, same priority), all 8 finished in
  16–175 s; those results are in the table. r27 (2.9 GB HEVC, no index) took 51 s and scores 899.
- Wall times are not comparable with the baseline (18 jobs at normal priority).

## Cut-off recordings (measured 2026-12-02)

Recordings that stopped before the file was finished are the founder's first priority.
`docs/testing/cutoff-results.md` holds the full tables: a stratified sample of 193 of the 705
cut-off cases, main on 2026-12-01 (`c4f0106`) against main after the M3-review fixes.

| Measure | Before, no clip | After, no clip | After, with a clip | Target for a public beta |
|---|---:|---:|---:|---:|
| Every frame (synthetic) | 13 % | 77 % | 84 % | — |
| Clean decode | 14 % | 63 % | 78 % | — |
| Audio within 50 ms | 9 % | 79 % | 84 % | — |
| Usable (every frame and clean) | 12 % | 61 % | 74 % | 70 % |
| Usable only with a clip | — | — | 26 of 193 | — |

Next for cut-off files: clean decode without a clip (Apple: 84 % every frame, 49 % clean),
Sony and Canon recording modes without a built-in profile, and `zero_header` (44 % usable
without a clip).

## Baseline (commit a3e9dda, before `fix/scan-accuracy`)

No case crashed. One case timed out: a 2.9 GB HEVC file with no index, which needed more than 10
minutes. Its numbers are the "Baseline" columns above.

The corpus lives outside the repo (`$FOOTAGEFIX_SCAN_GENERAL`). Re-run it at background priority
on shared machines (`taskpolicy -b` on macOS), and pause while CI gates run. Pause the whole
process tree (the runner's children run in their own sessions) and count the per-case limit
only while not paused.

## Phase 1 — Engine correctness

Goal: the numbers above reach the beta targets on MP4/MOV.

Round 2 (`fix/engine-round2`) did items 1–6; the table above has the results. What is left for
the beta targets: zeroed headers and zeroed blocks without an index (scan accuracy, 23 % full
frames), ProRes and AV1 scanning (Phase 2), and MXF/MTS.

1. **Merge `fix/scan-accuracy`.** Done.
2. **Zeroed block with an intact index.** Done: the diagnosis checks the data the index points
   to; `remux` leaves out the damaged GOPs and holds the picture, in sync. 100 of 105 such cases are called healthy and nothing
   is written.
   - Check the data that the index points to: sample-size sanity, the NAL/frame header at
     each offset, and zero runs.
   - Then write a file that drops or repairs the damaged GOPs and keeps A/V sync.
   - This is the most common real-world failure after a card error.
3. **Reference clips that fail to open.** Done: ProRes, AV1 and fragmented clips open; the
   scan fails with a message that names the codec (27 ProRes, 18 AV1 cases) or the container
   (6 MXF references). The 3 fragmented `zero_header` cases now repair (score 884–940).
4. **Fragmented MP4 cut inside its last fragment.** Done (`mp4/fragment.rs`): 12 of 12
   fragmented copies repaired (`fragmented_cut`, cuts at 37 % and 91 %).
5. **Large files with no index.** Done: the 2.9 GB case takes 51 s at background priority
   (the scan and write about 10 s, the scoring the rest).
6. **Messages.** Done: failures name the input's format (`Error::user_message_for`).

## Phase 2 — Format breadth

Ordered by how often people search for each format and how much real footage we hold.

1. **ProRes** (Apple, DJI, Atomos, iPhone). Done (`feat/prores-av1-audio`): `icpf` frames,
   PCM in both writer orders, the frames' own picture size, a half-written last frame left out.
2. **Audio codecs.** Done: AC-3 and E-AC-3 (sync word, size, CRC) and constant-bit-rate Opus.
   Blocked: Apple `apac` (no published specification; packets have no sync word or length)
   and variable-bit-rate Opus (no packet length). Both tracks are left out and reported.
3. **AV1.** Done: OBU and temporal-unit walk with sequence and frame header checks. Open:
   resync after a zeroed block happens only at the next keyframe.
4. **AVCHD `.MTS`/`.M2TS`** (Sony, Panasonic, Canon camcorders). MPEG-TS can re-synchronise
   itself: drop the bad packets and remux. This is cheaper than MXF and covers the camcorder
   searches (for example, the Canon Vixia `.DAT` question).
5. **MXF** (Sony XAVC Intra, Canon XF). This needs its own container module. It is the largest
   item in this phase.
6. **Camera temp files:** Sony `.RSV`, Panasonic `.MDT`, Blackmagic `.BRAW`.
   - These wait for real broken samples. The README marks them **"Needs community samples"**,
     and the issue template asks for one broken file plus one healthy clip from the same camera.

## Phase 3 — The app

Status: items 1 and 3 built, item 2 in part (`feat/app-general-repair`, 2026-11-28).

1. **One drop zone ("show me the broken file").** Built. The user drops a file and the app does the
   rest:
   - It explains the diagnosis in plain words.
   - It asks for a healthy clip only when that helps.
   - It shows progress for each strategy, with Cancel.
   - It shows the result as preview frames from the middle and the end, the recovered duration
     against the expected duration, and a plain quality label.
   - Every strategy's score sits under "Details".
2. **Batch:** a folder or a whole card, for every brand. A dropped folder works (every video in
   it, a few folders deep, with a summary list). A whole card image still goes to the Canon card
   recovery.
3. **Keep the DATfix flows** (Canon `.DAT`, memory card) reachable.

## Phase 4 — Ship

1. **Verification without a system ffmpeg.** Decided 2026-11-27: the desktop app bundles a
   decode-only LGPL ffmpeg/ffprobe as sidecars (`docs/dev/ffmpeg-bundling.md`). The CLI keeps
   using `PATH` or `FOOTAGEFIX_FFMPEG`.
2. **Signing:**
   - macOS: Developer ID and notarization, as for DATfix.
   - Windows: unsigned, like DATfix, unless code signing is bought.
3. **Private beta:**
   - Invite people who report broken files (DATfix issues, the community-samples template).
   - Every real file that passes the `AGENTS.md` checks moves its format to "Works".
4. **Public gate.** All must hold:
   - the beta targets above,
   - a gitleaks scan with no findings,
   - no personal names or paths in the history,
   - real brand assets in place of DATfix's placeholder icons.
5. **Launch:**
   - The webmaster runs the same search pass as for DATfix: Pages site, sitemap, Bing and
     IndexNow, and the Search Console steps.
   - Search terms to target, with US monthly searches: "untrunc" (1,600), "mp4 repair" (480),
     "fix corrupted video file" (390), "repair corrupted video" (390), "moov atom not found"
     (170), "video repair tool free" (90).
   - DATfix's README then links to FootageFix for non-Canon files.

## Decisions needed (human)

- **Windows code signing:** costs money.
- **Beta testers:** who to invite, and when.
- **Branding:** a FootageFix icon and banner, from the creative desk.

## While DATfix circulates

- **Google Search Console:** verifying the DATfix site needs the founder's login. The webmaster
  adds the verification tag once the founder has it.
- **Watch DATfix issues:** camera reports and unreadable recordings. Each real broken file is a
  test case for both projects.
- **Launch posts:** the posts listed in DATfix's `docs/launch/checklist.md` are the founder's
  call. None has been posted. One comment was posted on a community `.DAT` guide.
