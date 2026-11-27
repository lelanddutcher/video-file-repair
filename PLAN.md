# FootageFix — plan

Status (2026-11-27): **bootstrap.** The engine and CLI repair MP4/MOV files with no index or a
cut-short index, and Canon `.DAT` files. The desktop app still has only the Canon `.DAT` flow.
Branding is a placeholder (DATfix's icons).

## Goal

A free, open-source app (macOS and Windows) and CLI that repairs broken camera video on the
user's own computer: MP4 and MOV with a missing or damaged index, Canon `.DAT`, GoPro, DJI,
iPhone, and other cameras as real samples arrive. Nothing is uploaded. The original file is
only read; every repair is a new file. No re-encoding.

## Where it came from

FootageFix began as DATfix, which rebuilds Canon `.DAT` files from the recovery index (`repi`)
Canon writes into the media stream (`docs/format/canon-dat-format.md`). DATfix's engine is the
`canon_repi` and `builtin_profile` strategies here. Its corpus result (36 real `.DAT` files from
the R5 Mark II, R5 and R3, 72 of 72 repairs passed) is in `docs/testing/corpus-results.md`.

## How a repair works

`footagefix fix <file>` (`pipeline::fix`, `docs/design/pipeline.md`):

1. **Diagnose.** Read the box structure, find the `mdat`, look for an index, a Canon `repi`
   stream or a card image. About a second; reads only.
2. **Try each strategy that applies**, in order:
   `remux` (index present but lists data past the end) → `canon_repi` → `builtin_profile` →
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
| MP4/MOV without index, H.264/HEVC + AAC/PCM | `generic_scan` | Damaged copies of 150+ originals; ffmpeg fixtures at 100 %; real: 1 Insta360 (849), 2 unfinished renders (900, 600), 1 DJI (rejected: audio) |
| ProRes, AV1, MXF, BRAW, Sony `.RSV`, Panasonic `.MDT` | — | Not repaired yet |

## Open work

1. **App: general repair.** Add an MP4/MOV flow to the desktop app on top of `pipeline::fix`
   (drop any file, show the diagnosis and the scored candidates).
2. **Scorer without an expectation.** A file with no index has no expected length, so a scan
   that finds 3 of 106 frames (Insta360 `.insv` copies) can still score 750. Estimate the
   length from the payload size and the reference's bitrate, and score against it.
3. **DJI audio.** On a real interrupted DJI recording and on DJI Osmo Pocket 3 copies without an index, the scan finds every video
   frame but gives some bytes of the protobuf metadata track to AAC; ffmpeg then refuses the
   file. Recognize DJI's `dvtm` metadata samples.
4. **Insta360 dual-lens `.insv`.** Lab copies without an index recover only 2–3 frames.
5. **Duplicate AAC packets.** On long iPhone XS clips the scan repeats a few audio packets
   (non-monotonic DTS, +0.29 s drift), so the score drops to 650.
6. **Headerless payloads that start with metadata.** A bare `mdat` payload that begins with a
   metadata sample (DJI) is diagnosed as "unknown file", so `generic_scan` does not run.
7. **MXF** (Sony XAVC Intra, Canon XF, broadcast cameras) is diagnosed but not repaired.
8. **ProRes and AV1 scanning** (frame headers are self-delimiting: `icpf`, OBUs).
9. **Sony `.RSV`, Panasonic `.MDT`, Blackmagic `.BRAW`/ProRes**: need real broken samples first.
10. **Branding.** Name chosen; icon, banner and site are TODO. The app icons are DATfix's
   placeholders.
11. Carried over from DATfix: real-Windows run, Windows code signing, Premiere Pro test
   (`docs/backlog/next.md`).

## Workspace

- Media lives outside the repo (`$FOOTAGEFIX_CORPUS`, `$FOOTAGEFIX_SCAN_GENERAL`,
  `$FOOTAGEFIX_SAMPLES`). Test copies are read only.
- Originals are never written to. We copy, then work on the copy.
- Research scripts live under `tools/`; media never enters git.

## License

MIT. untrunc (GPL-2.0) pioneered index rebuilding from a reference clip; FootageFix is its own
code and cites it.
