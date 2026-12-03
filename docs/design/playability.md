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
- **Reason**: `damage` (the file is broken) or a compatibility reason: `codec_not_supported`,
  `container_not_supported`, `label_not_accepted`. Only damage is about the file. No repair can
  add a codec to a player.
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

## 6. Steps

| Step | Adds |
|---|---|
| 1 | ffmpeg failures sorted into cannot check, damage, harmless, unknown. Only damage makes a file damaged. |
| 2 | This model and the rule table. No interface change. |
| 3 | ffprobe stream list and first-and-last decode for every container (`vlc_class`, measured, section 5). |
| 4 | Minor faults: a file missing under one second at its end that still plays. |
| 5 | AVFoundation probe on macOS (`apple`, `apple_pro`, measured). |
| 6 | The decision (healthy, healthy limited, plays with a minor fault, needs repair, cannot check) and the interface. |
| 7 | Media Foundation probe on Windows (`windows_media`, measured). |
| 8 | The scorer uses the same results after a repair. |
