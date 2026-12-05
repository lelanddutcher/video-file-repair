# Playability: which players play a file

Status: the model, the rule table and the decision are being built in steps. This page says
what exists now and what each step adds.

## 1. The question

FootageFix answers two questions for each file:

1. **Does it play, and where?** This page.
2. **Can FootageFix repair it?** The repair strategies (`pipeline.md`).

Before this work, one verdict answered both. A healthy file in a format that FootageFix cannot
repair (MXF, MKV) was shown as a problem. A file that ffmpeg could not decode because ffmpeg
had no decoder was shown as damaged. A file that QuickTime Player refuses was shown as "should
play as it is". The playability model keeps the questions apart.

## 2. The words

- **Player family**: a group of players that share one engine. `apple` is QuickTime Player,
  Finder and Photos (AVFoundation). `apple_pro` is Final Cut Pro (AVFoundation with the
  professional format readers). `windows_media` is Media Player, Photos and Films & TV (Media
  Foundation). `vlc_class` is VLC and other players with their own decoders. The others are
  `chromium`, `safari`, `firefox`, `resolve_free`, `resolve_studio`, `premiere`, `ios` and
  `android`.
- **Plays**: `yes`, `with_issues` (a list of issues: no sound, stops early, needs a system
  extension, not smooth, …), `no` (with a reason), or `unknown` (with why).
- **Reason**: `damage` (the file is broken), `unfinished` (the recording was never finished:
  it has no index), or a compatibility reason: `codec_not_supported`,
  `container_not_supported`, `label_not_accepted`. Only damage and `unfinished` are about the
  file. No repair can add a codec to a player.
- **Source**: how the result is known. `measured`: the family's own engine ran on this computer
  (with the probe, how much it decoded, the system and the probe version). `rule`: a row of the
  rule table (with the row ids, a confidence and the date the source was read).

The types are in `crates/footagefix-core/src/playability/mod.rs`. Each `Diagnosis` carries a
`playability` with one `FamilyResult` per family.

## 3. The rule table

The rules are a data file, `crates/footagefix-core/data/playability_rules.json`, built into the
program. A row can be corrected without a code change. It came from the compatibility matrix of
the research note of 2026-12-02 (sources: Apple, Microsoft, Chromium, MDN, Android, Blackmagic,
Adobe and VideoLAN pages, read that day; reports where marked `reported`).

One row:

```json
{ "id": "hevc.hev1.apple", "family": "apple",
  "when": { "video": ["hevc"], "label": ["hev1", "dvhe"] },
  "plays": "no", "reason": "label",
  "confidence": "reported", "source": "https://…", "checked": "2026-12-02" }
```

- `when` holds the conditions. All must hold. The keys are `container`, `video` (the
  normalised codec: `h264`, `hevc`, `prores`, `dnxhd`, …), `label` (the sample label as written:
  `hvc1`, `hev1`), `chroma`, `min_bit_depth`, `max_bit_depth` and `audio` (any sound track's
  label).
- A row is about the container, the video or the sound. For each family the evaluator takes
  the most specific matching container row and video row, and every matching sound row. It
  combines them worst first: no, then unknown, then issues, then yes. A file whose video no row
  knows is unknown.
- A sound codec that a player lacks gives "plays, no sound", never "won't play".
- A rule never says "damage".

The tests check that every row parses and is complete, that no two rows of one family with the
same conditions disagree, and that a rule never reports damage.

## 4. Rules and measurements

- A rule is never shown as a fact. The interface says "expected to play".
- A measurement replaces a rule. A rule never replaces a measurement
  (`Playability::set`).
- A measured result needs a probe. The probes come in later steps: ffmpeg as the `vlc_class`
  check, AVFoundation on macOS, Media Foundation on Windows.

## 5. The VLC-class check

VLC, mpv, IINA and most media-server apps decode with ffmpeg's decoders. So FootageFix
measures the `vlc_class` family with ffmpeg (`playability/vlc.rs`):

1. ffprobe lists the streams: codec, sample label, chroma, bit depth, sound codecs, and the
   length the header states.
2. ffmpeg decodes the first second, then the last two seconds.
3. The error lines are sorted (cannot check, damage, harmless, unknown). In the last-seconds
   run, lines about missing reference frames after a seek are ignored.

| Found | `vlc_class` |
|---|---|
| No video stream | with issues: no picture |
| The start cannot be checked (no decoder or reader) | unknown: tool cannot check |
| Damage at the start, or no picture decodes | no: damage |
| Damage at the end | with issues: glitches |
| The header states more frames or bytes than there are | with issues: stops early |
| Clean | yes |

It is not proof that VLC plays the file. VLC's own readers for MP4, MKV and transport streams
differ from ffmpeg's. The app's bundled ffmpeg reads MKV, WebM, AVI, MPEG-TS, MPEG-PS, ASF/WMV,
FLV, Ogg and DV as well as MP4, MOV and MXF; the release script checks that it does.

## 6. The Apple check (macOS)

AVFoundation is the system library that QuickTime Player, Finder, Photos and Final Cut Pro
use. FootageFix asks it directly (`playability/apple.rs`), in two modes:

- **plain** (`apple`): AVFoundation as any app gets it.
- **pro** (`apple_pro`): after the calls that add the professional format readers (MXF) and
  decoders (DNxHD, DNxHR, camera codecs, VP9, AV1). Final Cut Pro makes these calls.

For each mode, AVFoundation opens the file, lists its tracks and decodes the first and the last
second of the video and the sound. It runs in a helper process: the program starts itself
again with the argument `__footagefix_avprobe plain|pro`. A malformed file can crash or hang a
system decoder. The helper is killed after 30 seconds. A helper that times out or dies is
asked once more with a fresh helper; a second failure gives "unknown". One helper serves many
files.

An AVFoundation failure is damage only when ffmpeg agrees:

| AVFoundation | ffmpeg | Result |
|---|---|---|
| Opens; start and end decode | any | yes |
| Cannot open | damage at the start | no: damage |
| Cannot open | decodes | no: container not supported |
| Opens; lists no video track | any | with issues: no picture |
| Track not decodable, label `hev1` | decodes | no: label not accepted |
| Track not decodable | decodes | no: codec not supported |
| Start does not decode | damage at the start | no: damage |
| Start does not decode | decodes | unknown |
| End does not decode | damage at the end | with issues: stops early |
| End does not decode | decodes | unknown |
| A sound track not decodable | any | adds: no sound |
| No hardware decoder for the codec on this Mac, a long-GOP codec (H.264, HEVC, AV1, VP9), and width × height × frame rate above 3840 × 2160 × 30 | any | adds: may not play smoothly |

AVFoundation picks its reader by the file's extension. A complete MP4 named `clip.mp4.part`
does not open. The check then opens it through a link named `.mp4` in a temporary folder and
adds "needs rename". It never renames the file.

"May not play smoothly" comes from properties only: the codec, the picture size and frame rate
the file states, and whether this Mac has a hardware decoder for the codec
(`VTIsHardwareDecodeSupported`). It never comes from how long a decode took. An earlier
version flagged a file when its first second took more than a second to decode; while
hundreds of files were read at once, one of several byte-identical clips was labelled
"healthy, hard to play" and its twins were not. Identical bytes on the same computer must get
the same verdict. The report still records each decode's time, for reference only.

## 7. The Windows check

Media Foundation is the Windows library that Media Player, Photos and Films & TV use. The same
helper process serves it (`__footagefix_avprobe mf`; `playability/media_foundation.rs`):

1. A source reader opens the file. "Unsupported byte stream type" means Windows cannot read
   the container.
2. For the first video and the first sound stream, the reader is asked for decoded output
   (NV12 pictures, PCM sound). This makes Windows find a decoder. When it has none, the track
   is not decodable.
3. It reads the first second, then the last second.

The answer goes through the same table as the Apple check (section 6), for `windows_media`.
Windows decodes HEVC, AV1 and VP9 only with a Store extension ("HEVC Video Extensions", "AV1
Video Extension", "VP9 Video Extensions"). A file in one of these codecs that Windows cannot
decode gives "needs the … extension", not "won't play".

A measured "unknown" does not replace a rule that knows (`Playability::set`). For example,
Microsoft's H.264 decoder does not decode 4:2:2 or 10-bit video: the decode fails, the
measurement cannot tell why, and the rule's "not expected to play" stays.

Measured on the Windows build host (Windows 11 26200, with the HEVC, AV1 and VP9 extensions
installed): a program that is not from the Store does use the Store's HEVC extension through
Media Foundation; HEVC with both the `hvc1` and the `hev1` label plays. AC-3 and E-AC-3 sound
has no decoder ("no sound"). MXF, FLV and raw H.264 or HEVC streams do not open. ProRes, DNxHR,
CineForm and DV in MOV have no decoder. Media Foundation hides damage that ffmpeg reports (it
conceals broken frames), so "needs repair" on Windows rests on the VLC-class check.

## 8. The decision

`playability/decision.rs` turns the results into one decision per file. It reads two things:

- **Likely players**: the families a person on this system probably uses. On macOS:
  QuickTime Player (`apple`) and VLC (`vlc_class`). On Windows: Windows Media Player
  (`windows_media`) and VLC.
- **Integrity**: what FootageFix's own structure checks say: intact, minor loss, damaged, or
  unknown (a format they do not cover).

| Decision | When | Example line |
|---|---|---|
| Healthy | Every likely player plays it, and at least one was measured. | "Healthy. Plays in QuickTime Player and VLC." |
| Healthy, limited | No damage. A measured player plays it; another lacks a codec, container reader or label. | "Healthy. Plays in VLC. Won't open in QuickTime Player (it refuses the HEVC label hev1)." |
| Plays, minor fault | Integrity is minor loss, and the measured players play it to the end. | "Plays. Only the last 0.06 s of sound is missing." |
| Needs repair | A measured player fails because of damage; or the structure found damage that the first-and-last checks did not reach; or no player can open this kind of file (no index, a Canon `.DAT`). | "Needs repair. QuickTime Player can't play it. VLC can't play it." |
| Probably broken | The structure says damaged, but no player could be checked. | "Probably broken: the index is damaged. Not confirmed by a player." |
| Can't check | No player could be checked, and the structure shows no damage. | "Not checked: this ffmpeg has no decoder for this video. The structure is complete." |

Rules:

- A codec, container or label that a player lacks never gives "needs repair". A repair cannot
  add a codec.
- A rule alone never gives "needs repair".
- "Needs repair" names the players that fail.
- **Repair ability** is a separate field in the app (`FileDetail.repair`): not needed,
  available, needs a clip, or not yet for this format. A healthy MKV is healthy; a damaged MKV
  needs repair, and FootageFix says it cannot repair MKV yet.

The app shows the decision's line in the file list. The inspector's **Players** section lists
each family with a mark: solid when measured on this computer, an outline when expected from a
rule. A rule's sentence always says "expected". The CLI prints the same lines
(`decision:` and `player:`).

**Unfinished recordings.** No player opens a file without its index: a Canon `.DAT`, an MP4,
MOV or `.insv` that was cut off before its index (moov) was written, or media data without a
file header. For these, every family is `no` with the reason `unfinished` ("unfinished
recording: no index"), as a rule (`unfinished.no_index`), not a measurement. A family measured
on this computer keeps its measured "won't play". The inspector shows each one as "Won't play
in VLC: unfinished recording: no index (expected)."

**After a repair**, the app diagnoses the repaired file and the Players section shows its
players, measured on this computer, the same way as for any file. A failed repair keeps the
diagnosis's players.

The measured results on the test fixtures are in `docs/testing/playability-matrix.md`.

## 9. Steps

| Step | Adds |
|---|---|
| 1 | ffmpeg failures sorted into cannot check, damage, harmless, unknown. Only damage makes a file damaged. |
| 2 | This model and the rule table. No interface change. |
| 3 | ffprobe stream list and first-and-last decode for every container (`vlc_class`, measured, section 5). |
| 4 | Minor faults: a file missing under one second at its end that still plays. |
| 5 | AVFoundation probe on macOS (`apple`, `apple_pro`, measured, section 6). |
| 6 | The decision (section 8) and the interface: list lines, the Players section, repair ability. |
| 7 | Media Foundation probe on Windows (`windows_media`, measured, section 7). |
| 8 | The scorer counts classed damage with its place. "Fully recovered" needs the repaired file to play in the likely players, measured (the app; the CLI prints the player lines). |
