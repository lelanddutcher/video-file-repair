# FootageFix — plan

Status (2026-11-28): **bootstrap; Phase 1 round 2 done** (corpus numbers in `docs/testing/`).
The engine and CLI repair MP4/MOV files with no index or a
cut-short index, and Canon `.DAT` files. The desktop app's main screen takes any video
(`feat/app-general-repair`); the Canon `.DAT` and memory-card flows stay reachable from it.
Branding: "Stitched tear" icon set (2026-11-30).
Interface (2026-12-02): M1 of concept E is built: a Rust (Leptos) List view over a Rust job model
with recursive ingest, a repair queue, crash resume and reports (`docs/design/job-model.md`,
`docs/testing/ui-m1.md`). The Canon `.DAT` and memory-card screens of the old TypeScript page are
gone from the interface until M2/M4; `.DAT` files repair through the list.

## Goal

A free, open-source app (macOS and Windows) and CLI that repairs broken camera video on the
user's own computer: MP4 and MOV with a missing or damaged index, Canon `.DAT`, GoPro, DJI,
iPhone, and other cameras as real samples arrive. Nothing is uploaded. The original file is
only read; every repair is a new file. No re-encoding.

## Where it came from

FootageFix began as DATfix, which rebuilds Canon `.DAT` files from the recovery index (`repi`)
Canon writes into the media stream (`docs/format/canon-dat-format.md`). That engine is
the `canon_repi` and `builtin_profile` strategies here. Since December 2026 both apps use one copy
of it, the crate `canon-dat` in `lelanddutcher/dat-file-repair` (`docs/design/pipeline.md` §2). Its corpus result (36 real `.DAT` files from
the R5 Mark II, R5 and R3, 72 of 72 repairs passed) is in `docs/testing/corpus-results.md`.

## How a repair works

`footagefix fix <file>` (`pipeline::fix`, `docs/design/pipeline.md`):

1. **Diagnose.** Read the box structure, find the `mdat`, look for an index, a Canon `repi`
   stream or a card image. About a second; reads only.
2. **Try each strategy that applies**, in order:
   `remux` (index present but lists data past the end, points at damaged data, or a fragmented
   file cut in its last fragment) → `canon_repi` → `builtin_profile` →
   `generic_scan` (no index: `scan/` finds every frame and audio packet; a healthy clip from the
   same camera gives the codec settings and the chunk layout, `docs/design/generic-scan.md`) →
   `card_carve` → `salvage` (not built).
3. **Score** each candidate out of 1000 with ffprobe/ffmpeg (decode, duration, frames, A/V sync,
   keyframes) and keep the best.

## Status by format

The README's "Supported formats" table is the public view. Only a real broken file that passes
every check in `AGENTS.md` moves a format to "Works".

| Format | Engine | Evidence |
|---|---|---|
| Canon `.DAT` (R5 II, R5, R3) | `canon_repi` | 36 real files, 72/72 |
| MP4/MOV cut short, index at the front | `remux` | 1 real cut-off copy (score 1000); damaged copies of iPhone, Canon, Panasonic originals |
| MP4/MOV with a zeroed block under an intact index | `remux` (data check, damaged GOPs left out) | Damaged copies (`zeroed_mid`) of 103 originals |
| Fragmented MP4 cut in its last fragment | `remux` (`mp4/fragment.rs`) | Damaged copies of 3 fragmented originals |
| MP4/MOV without index, H.264/HEVC + AAC/PCM | `generic_scan` | Damaged copies of 150+ originals; ffmpeg fixtures at 100 %; real: 2 Insta360 (872, 749), 1 DJI (899), 2 unfinished renders (900, 600) |
| MP4/MOV without index, ProRes + PCM/AAC | `generic_scan` (self-delimiting `icpf` frames) | Damaged copies of 4 DJI and Apple originals (21 of 22 cases score 900–1000, every frame found); real: 4 pass every check (999–1000), 1 iPhone ProRes copy at 836 (AAC timing) |
| MP4 without index, AV1 + AAC | `generic_scan` (OBU walk) | Damaged copies of 9 GoPro, DJI and Apple originals: every `no_moov` copy 950–1000, every frame; real: 1 encode at 999, 1 transcoder temp file fails (settings differ from the reference) |
| AC-3, E-AC-3, constant-bit-rate Opus audio | `generic_scan` | ffmpeg fixtures only; no corpus file has them |
| AVCHD, HDV and other MPEG transport streams | `rewrap` (`container/`) | Lab: 50 of 50 damaged copies of 5 ffmpeg recordings, every recovered picture identical; field-coded H.264 with public conformance streams; no real broken file yet |
| MXF (OP1a and OPAtom) | `rewrap` (`container/mxf.rs`) | Lab: 96 of 96 damaged copies of 11 ffmpeg recordings, every recovered picture identical; no real broken file yet |
| MKV and WebM | `rewrap` (`container/mkv.rs`) | Lab: 81 of 81 damaged copies of 9 ffmpeg recordings, every recovered picture identical; no real broken file yet |
| AVI | `rewrap` (`container/avi.rs`) | Lab: 40 of 40 damaged copies of 5 ffmpeg recordings, every recovered picture identical; no real broken file yet |
| Sony `.RSV` | `generic_scan` (`scan/rsv.rs`) | Lab: 21 of 21 files built from a published description; no real file yet |
| Panasonic `.MDT` | `generic_scan` | Treated as an MP4 or MOV without an index; no real file yet |
| Lost recordings on a card image (deleted, 0 bytes, no entry): MP4, MOV, `.RSV` | `card_carve` (`card/`) | Lab: exFAT and FAT32 cards built in tests, main and preview copy in turn included, and 26 healthy clips of 8 makers on scratch images; no real card yet |
| BRAW, ProRes RAW | — | Not repaired yet; an unfinished BRAW is recognized |

## Open work

1. **App: general repair.** Built (`feat/app-general-repair`): one drop zone for any file or
   folder, the diagnosis in plain words, a healthy clip asked for only when needed, progress per
   strategy with Cancel, and a result with preview frames, lost time on a timeline and every
   strategy's score under "Details". Open: a screen for the card search. The command line finds the
   lost recordings of every camera on a card image (`docs/format/card-carving.md` §9).
2. **AAC boundaries without full parsing.** A chance frame boundary inside an AAC frame
   (end bits and a plausible next frame) still splits or merges a few frames: 3 of 10 637 on
   the iPhone XS copy (13 decode errors), 2 decode errors each on the DJI modes whose frame
   sizes vary (3K, 1080p, 2.7K; score 975), and 10 and 92 decode errors on the two real
   Insta360 files. Full AAC parsing (Huffman decoding of scale factors and spectra) would make
   every end exact (`docs/design/generic-scan.md` §5.1).
3. **Several video tracks in one file.** The scanner follows one video track; a reference with
   two (one per lens or angle) rebuilds only the first and says so. Needs a real sample.
   Insta360 X-series files hold one lens each and are not affected.
4. **MXF, AVCHD, MKV, WebM and AVI** repair only in the lab so far: real broken files are needed.
5. **Audio the scan cannot split, and AV1 after damage.**
   - Apple APAC (spatial audio on recent iPhones) is blocked: Apple publishes no
     specification, and its packets carry no sync word or length. The track is left out and
     the report says so.
   - Variable-bit-rate Opus is left out the same way; an Opus packet carries no length.
   - After a zeroed block, the AV1 walk finds frames again only at the next keyframe; the
     audio in between is lost (`zeroed_mid_no_moov` copies score 501–786).
6. **Sony `.RSV`, Panasonic `.MDT`, Blackmagic `.BRAW`**: need real broken samples first.
7. **Branding.** Done: icon, banners and social preview (`assets/README.md`). A Pages site is TODO.
8. Carried over from DATfix: real-Windows run, Windows code signing, Premiere Pro test
   (maintainer notes, private).

## Workspace

- Media lives outside the repo (`$FOOTAGEFIX_SCAN_GENERAL`, `$FOOTAGEFIX_SCAN_CORPUS`,
  `$FOOTAGEFIX_SAMPLES`). Test copies are read only.
- Originals are never written to. We copy, then work on the copy.
- Research scripts live under `tools/`; media never enters git.

## License

MIT. untrunc (GPL-2.0) pioneered index rebuilding from a reference clip; FootageFix is its own
code and cites it.
