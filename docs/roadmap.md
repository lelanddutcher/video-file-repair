# FootageFix — roadmap

Status and next steps as of 2026-11-27. `PLAN.md` holds the goal and the numbered open work;
this file orders that work into phases and records the baseline numbers each phase must beat.

## Where we are

- **Repo:** `lelanddutcher/video-file-repair`, private. It stays private until the public gate
  below is met.
- **Engine and CLI:** `footagefix fix` diagnoses a file and then runs the strategy pipeline:
  remux → canon_repi → builtin_profile → generic_scan → card_carve → salvage (not built). It
  scores each result out of 1000 and keeps the best.
- **App:** the Tauri app still has only DATfix's Canon `.DAT` and memory-card flows.
- **In progress:** branch `fix/scan-accuracy`.
  - The scorer now measures a result against the expected length.
  - DJI metadata is no longer read as audio.
  - Insta360 padded frames are found.
  - iPhone frame timing and in-mdat boxes are fixed.
  - A headerless payload now starts at the first keyframe.
- **Sibling project:** DATfix (`lelanddutcher/dat-file-repair`) went public on 2026-11-27 as
  v0.1.0, with a notarized Mac installer. FootageFix's `canon_repi` strategy is DATfix's engine.

## Baseline (commit a3e9dda, before `fix/scan-accuracy`)

The full general corpus: 1,088 cases.
- "Synthetic" cases are healthy camera clips that were damaged on purpose.
- "Real" cases are broken files collected from real cameras and editing apps.

No case crashed. One case timed out: a 2.9 GB HEVC file with no index, which needed more than 10
minutes.

A case passes only when it has all three:
- every frame,
- a clean decode,
- audio within 50 ms of video.

| Measure | Baseline | Target for a public beta |
|---|---:|---:|
| Synthetic cases that pass all three | 215 / 895 (24 %) | 70 % |
| Real broken files with any usable output | 14 / 37 (38 %) | 60 % |
| Cases that score ≥ 900 with < 95 % of frames | 34 | 0 |
| Timeouts at 10 minutes | 1 | 0 |

By damage type (median score; share with full frames):

| Damage | Median score | Full frames |
|---|---:|---:|
| no index (`no_moov`) | 900 | 78 % |
| bare media data (`mdat_only`) | 900 | 76 % |
| cut at 37 % / 91 % | 900 | 76 % / 71 % |
| zeroed header | 694 | 23 % |
| zeroed block, no index | 800 | 21 % |
| zeroed block, index intact | 0 | 0 % |
| fragmented MP4, cut in last fragment | 0 | 0 % |

The corpus lives outside the repo (`$FOOTAGEFIX_SCAN_GENERAL`). Re-run it at background priority
on shared machines (`taskpolicy -b` on macOS), and pause while CI gates run.

## Phase 1 — Engine correctness

Goal: the numbers above reach the beta targets on MP4/MOV.

1. **Merge `fix/scan-accuracy`.** Then re-run the corpus and replace the baseline table.
2. **Zeroed block with an intact index.** 100 of 105 such cases are called healthy and nothing
   is written.
   - Check the data that the index points to: sample-size sanity, the NAL/frame header at
     each offset, and zero runs.
   - Then write a file that drops or repairs the damaged GOPs and keeps A/V sync.
   - This is the most common real-world failure after a card error.
3. **Reference clips that fail to open.** 55 cases: mostly ProRes and AV1, plus some H.264.
   Parse their sample entries, even where the scanner cannot use them yet.
4. **Fragmented MP4 cut inside its last fragment.** Keep every complete fragment, and rebuild the
   last one from its `trun` or by scanning.
5. **Large files with no index.** Make the scanner linear-time, so the 2.9 GB case finishes in
   minutes, not more than 10.
6. **Messages.** Name the format the user gave. Today, one MP4 failure mentions ".DAT".

## Phase 2 — Format breadth

Ordered by how often people search for each format and how much real footage we hold.

1. **ProRes** (Apple, DJI, Atomos, iPhone). Frames are self-delimiting (`icpf`), so scanning is
   reliable.
2. **Audio codecs:** Opus, AC-3, and Apple `apac`.
3. **AV1** (OBUs are self-delimiting).
4. **AVCHD `.MTS`/`.M2TS`** (Sony, Panasonic, Canon camcorders). MPEG-TS can re-synchronise
   itself: drop the bad packets and remux. This is cheaper than MXF and covers the camcorder
   searches (for example, the Canon Vixia `.DAT` question).
5. **MXF** (Sony XAVC Intra, Canon XF). This needs its own container module. It is the largest
   item in this phase.
6. **Camera temp files:** Sony `.RSV`, Panasonic `.MDT`, Blackmagic `.BRAW`.
   - These wait for real broken samples. The README marks them **"Needs community samples"**,
     and the issue template asks for one broken file plus one healthy clip from the same camera.

## Phase 3 — The app

1. **One drop zone ("show me the broken file").** The user drops a file and the app does the
   rest:
   - It explains the diagnosis in plain words.
   - It asks for a healthy clip only when that helps.
   - It shows progress for each strategy, with Cancel.
   - It shows the result as preview frames from the middle and the end, the recovered duration
     against the expected duration, and a plain quality label.
   - Every strategy's score sits under "Details".
2. **Batch:** a folder or a whole card, for every brand. Today only Canon `.DAT` card recovery
   exists.
3. **Keep the DATfix flows** (Canon `.DAT`, memory card) reachable.

## Phase 4 — Ship

1. **Verification without a system ffmpeg.** The scorer calls `ffprobe`/`ffmpeg`, and users do
   not have them installed. **This needs a decision** (below).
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

- **How to verify on users' machines.**
  - Option 1: bundle an LGPL ffmpeg/ffprobe build as a sidecar. This is simple, but it adds about
    30–80 MB and brings license obligations.
  - Option 2: write a built-in verifier that parses frames and does a structural check without
    decoding. This is smaller, but weaker than a real decode.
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
