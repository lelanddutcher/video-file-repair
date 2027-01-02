# Repair pipeline (Phase 2.1)

Status: built in P2.1 (branch `feat/strategy-pipeline`), 2026-11-27. Spec: the maintainers' notes (private), §7.

## 1. What this is

FootageFix started as a Canon `.DAT` repair tool. A `.DAT` is a recording the camera did not finish:
the media bytes are there, but the index (`moov`) that players need is missing. Phase 2 grows
FootageFix into a tool for any broken camera, phone, drone or screen-recording file.

The pipeline is the new top-level entry point of the engine (`footagefix-core`). The CLI command
`footagefix fix <file|folder|image>` and, later, the desktop app call it. It runs automatically:

1. **Diagnose** the input. Read only; fast; no output file.
2. **Try strategies**, least invasive first. Each strategy writes a new candidate file.
3. **Score** each candidate with the same rules. Keep the best; delete the others.
4. **Report** what was recovered, what was lost and why, and which strategy won.

The old commands (`repair`, `inspect`, `scan`) keep working unchanged. The Canon engine becomes
two strategies inside the pipeline. The input is never opened for writing.

## 2. Modules

The Canon engine and the MP4 and H.264/HEVC code are not in this repository. They are the crate
`canon-dat` in [`lelanddutcher/dat-file-repair`](https://github.com/lelanddutcher/dat-file-repair), which
FootageFix shares with DATfix, pinned to one commit in the root `Cargo.toml`. `footagefix-core`
re-exports its modules under the old paths (`footagefix_core::repair`, `layout`, `mp4`, …).

- To change Canon repair: change it there, with its tests, then move `rev` here, run
  `cargo update -p canon-dat` and the tests. Its guide is `docs/dev/canon-dat.md` there.
- Every program calls `footagefix_core::init()` first. It gives the engine this app's name, links
  and ffmpeg lookup (`HOST` in `lib.rs`). Tests that use the engine directly call it too.

| Module (`crates/footagefix-core/src/`) | Holds |
|---|---|
| `diagnose/` | `Diagnosis` and `diagnose()`: container, vendor, bitstream, decode check, verdict, advice. |
| `diagnose/private.rs` | `PrivateDiagnosis` and `PrivateRepair` for `footagefix diagnose --private`: structure and numbers only, files named by a keyed hash. Diagnose with `DiagnoseOptions::structure_only`; the CLI also calls `ffmpeg::disable()`. The CLI passes `ReferenceSource::Dir(<folder given>)` or `Builtin` (one file), never `Auto`, so only the given paths are read. `PrivateDiagnosis::strict` (`--strict`) replaces makers' `ftyp` brand codes with a family label. |
| `pipeline/mod.rs` | `Strategy` trait, `Applicability`, `Candidate`, `PipelineEvent`, the runner `fix()`. |
| `pipeline/tests.rs` | Runner tests with fake strategies. |
| `ffmpeg.rs` | Optional decode checks through `ffmpeg` (never needed to repair). Finds it via `FOOTAGEFIX_FFMPEG`, then the app's bundled copy, then `PATH` (`docs/dev/ffmpeg-bundling.md`). |
| `pipeline/strategies.rs` | `Remux`, `CanonRepi`, `BuiltinProfile`, `CardCarve`. |
| `pipeline/salvage.rs` | The `Salvage` strategy (§4.5): finds the broken pictures and sounds of a file whose index is whole, and leaves them out. |
| `mp4/mend.rs` | Corrects flipped bits in an index (§3). |
| `codec/strict/` | Reads coded H.264, HEVC and AAC data to its last bit, to find damage that decoders do not report (§4.5). |
| `pipeline/generic.rs` | The scanner interface (§7) and the `GenericScan` strategy. |
| `pipeline/holes.rs` | Damage inside a scanned recording: which frames can still be shown and how much time is missing (§4.3). |
| `pipeline/picture.rs` | Finds H.264/HEVC picture settings that decode the frames (§4.1). |
| `pipeline/rate.rs` | Works out the frame rate from the sound, the recording and healthy clips (`generic-scan.md` §4.6). |
| `pipeline/rewrap.rs` | The `Rewrap` strategy, and the extension of the new file (MP4 or MOV). |
| `container/` | Containers other than MP4 and MOV: reading what is left of a damaged one and writing its streams into a new file. `ts.rs` reads AVCHD and transport streams ([format notes](../format/transport-streams.md)), `mxf.rs` MXF ([format notes](../format/mxf.md)), `mkv.rs` and `avi.rs` MKV, WebM and AVI ([format notes](../format/matroska-avi.md)). |
| `pipeline/score.rs` | `measure()` (reads a candidate with our own parser) and `score()` (pure). |
| `pipeline/report.rs` | `FixReport`: the honest loss report. |
| `lib.rs` | `HOST`, `init()` and the re-exports of the shared engine. |
| `mp4/remux.rs` | Truncates and re-points an existing `moov`'s sample tables. Uncompressed sound has a sample for each point in time, 173 million in an hour at 48 kHz: from a million on, 64 of them share one entry in memory (`TrackTables::grouped`), and the index written has the true count. |
| `scan/` | **Owned by another agent.** The generic unindexed-`mdat` scanner (implements §7). |

## 3. Diagnosis

`diagnose(path) -> Result<Diagnosis>`. Target: under 2 s on a 40 GB file. It reads the first
4 MiB, the last 1 MiB, the top-level box headers (16 bytes each), the `moov` when one exists
(at most 64 MiB), and a few 64 KiB probes. It never walks the whole file.

```rust
pub struct Diagnosis {
    pub path: PathBuf,
    pub file_size: u64,
    pub extension: Option<String>,
    pub container: Container,          // see below
    pub mp4: Option<Mp4Facts>,          // box tree, moov state, stco/co64, fragments, tracks
    pub canon: Option<CanonFacts>,      // repi groups sampled, family, body, est. duration
    pub vendors: Vec<VendorHit>,        // { vendor, evidence } — every signature found
    pub camera: Option<String>,         // best guess, e.g. "Canon EOS R5 Mark II"
    pub video: Option<VideoFacts>,      // codec, profile, size, fps, chroma, bit depth,
                                        // NAL length size, in-band VPS/SPS/PPS
    pub audio: Option<String>,          // "4 x 24-bit PCM 48 kHz", "AAC stereo"
    pub contents: Option<container::Facts>, // what a container other than MP4/MOV holds,
                                        // and what is wrong with it
    pub decode: DecodeSupport,          // ffmpeg found? first frame decodes? hardware note
    pub estimate: Option<Estimate>,     // { seconds, frames, basis } — what a full repair
                                        // should recover
    pub tail_zero_bytes: u64,           // zeros at the end (never written)
    pub verdict: Verdict,               // kind + one plain sentence
    pub advice: Vec<Advice>,            // in-camera fixes, "before you copy anything off"
    pub strategies: Vec<(StrategyId, Applicability)>,
    pub notes: Vec<String>,
}
```

`Container`: `Mp4`, `Mov`, `CanonDat`, `FragmentedMp4`, `Mxf`, `Avi`, `MpegTs`, `Matroska`,
`WebM`, `R3d`, `MpegPs`, `RawH264`, `RawHevc`, `Headerless` (media data with no file header:
zeroed head, payload-only piece), `CardImage`, `Image` (JPEG/PNG/HEIF/RAW/EXR), `Empty`,
`Unknown`. `payload_offset` says where media data starts when there is no usable index;
`head_zero_bytes`/`tail_zero_bytes` measure zeroed ends.

Headerless detection (no index, no `repi`): a run of length-prefixed H.264/HEVC NAL units
(four with a slice, or three large slices), eight one-NAL frames at most 16 KiB apart (DJI,
GoPro), or two ProRes `icpf` frames. NAL units must end inside the 4 MiB read.

- The frame walk tries up to 3 units in each 16 KiB window (a chance unit inside metadata can
  come before the real next frame), when it starts on a large keyframe. Consecutive HEVC
  frames repeat the first frame's NAL header bytes; only when no position passes that way, the layer id alone is enough (DJI
  alternates temporal sub-layers). A wider window would let random AV1 data pass.
- A confirmed run is extended backwards to a keyframe whose unit ends at most 64 KiB before
  it: the first frames of a recording are large and so is the audio after them (an Insta360
  4-channel chunk is ~30 KB), so the walk alone started at the third frame.
- When the data itself starts (after at most 64 zero bytes) with a keyframe unit of either
  codec, the payload starts there, with that codec. A recording starts with a keyframe, and
  at the start of the data a small one is not a chance match. Low-resolution proxies need
  this: an Insta360 `.lrv` has a 20 KB keyframe and then frames under 4 KiB, so no walk of
  its own codec succeeds and the first run found was a chance HEVC match 234 KB in.
- A parameter set of the other codec does not set the codec unless the frames also read as
  that codec (an H.264 SPS is any `0x67` byte that parses).
- When DJI protobuf records fill the bytes before the first frame, the payload starts at them
  (`generic-scan.md` §5.3).

On the corpus's 251 `mdat_only` and `zero_header` copies (AV1 copies included, which must
stay unrecognized) this finds 225 payloads (222 before); 178 of them start exactly on a
sample (176 before), 6 get the wrong codec label (41 before), and no AV1 payload is read as
H.264. More than one unit per window is tried only when the walk starts on a keyframe of at
least 64 KiB: from a chance unit inside PCM or timecode data, more tries bridged into the
real frames and started 5 Canon copies too early.

**Data check** (`diagnose/datacheck.rs`). An index can be complete while the data it points
to is not: a card error or a failed copy can zero a block in the middle of the media data.
When the `moov` is complete and not fragmented, the diagnosis reads a little of every sample
it lists:

- H.264/HEVC: the sample splits into length-prefixed NAL units that end exactly at the sample's
  end, each with a legal header. Three zero bytes in a row cannot occur inside a NAL unit
  (emulation prevention), so a 32-byte probe of zeros inside one is damage. Up to 2 GiB of
  samples, units under 256 KiB are probed every 4 KiB and larger ones every 64 KiB. Above
  2 GiB, probes are at least 256 KiB apart and at most 60 000 in all, each a 32-byte read. The
  last probe of each unit sits at its end.
- ProRes: the `size`/`icpf` frame header, then zero probes.
- Other video (AV1, VP9, DNxHD/DNxHR, DV, CineForm, raw formats) is not data-checked. Some of
  these codecs pad every frame to a fixed size with zeros, so a zero run proves nothing (a
  healthy DNxHR export was called damaged). The first-frame decode judges them.
- AAC: the first 16 or the last 8 bytes all zero. Every AAC frame ends with a non-zero `ID_END`
  byte.
- PCM and metadata are not checked: zeros there are silence or padding and play.

The reads are latency-bound, so 8 readers check blocks of 64 samples at once. A cold 4.5 GB
file takes about 8 s at background priority on the Mac Studio (1 s when cached); one reader
took 29 s and probes that pulled whole 32 KiB blocks did not finish in 30 s. The check stops
after 30 s (`DataCheck.complete` = false). Damaged samples make the verdict
`DamagedData` and are listed per track in `Mp4Facts.data_check` (runs of samples with their
time and byte range). On the corpus's 146 healthy MP4/MOV originals it finds no damage; it finds
the damage in 103 of 105 `zeroed_mid` copies (in the other two the zeros fall only on PCM
samples, which play as silence).

**First-frame decode** (`ffmpeg::first_frame`). For an MP4 or MOV with a complete index,
ffmpeg decodes the first video frame. Its error lines are sorted (`ffmpeg::classify_line`):
*cannot check* (no decoder for the codec, no reader for the container, a time limit),
*damage* (invalid NAL units, decode errors, a cut-off file), *harmless* (time stamps, side
data) and *unknown*. Only damage sets `first_frame_decodes = false` and so `DamagedData`.
Cannot check and unknown leave it `None`, fill `DecodeSupport.unchecked` with the reason and add
a note: a missing decoder says nothing about the file. Before this, every healthy Canon Cinema
RAW Light `.CRM` file (ffmpeg has no decoder) and every VP9, DV and CineForm file under the
app's reduced ffmpeg was "damaged data".

**Containers** (`diagnose/probe.rs::sniff`). A HEIC or AVIF photo (an MP4-style box with a
photo brand and no `moov`) is tested before the MP4 path, so it is a photo, never a video with
a missing index. Windows Media (ASF), Flash video (FLV) and Ogg are recognised. A transport
stream may start in the middle of a packet: the first sync byte within 192 bytes counts.

**Decode check for every container** (`playability/vlc.rs`). ffprobe lists the streams, then
ffmpeg decodes the first second and the last two seconds. This runs for every container except
Canon `.DAT`, headerless data, card images and photos. Its result is the `vlc_class` player
family, measured (`docs/design/playability.md`). Lines that a decoder prints when it starts at a
seek point that is not a keyframe (`ffmpeg::is_seek_noise`) are ignored in the last-seconds run.
A file is also cut short when its header states more than it holds: more frames than decode
(an AVI header counts every frame), or more bytes than the file has (`vlc::stated_len`: AVI,
ASF/WMV, Matroska/WebM). For a container FootageFix cannot repair (WMV, FLV,
Ogg), a clean result makes the file `Healthy`; damage, or a cut end, keeps it
`Unsupported` with the reason. MP4 and MOV keep their own checks above.

**Flipped bits in the index** (`mp4/mend.rs`). An index says many things twice: a box's length must lead to
the next box, the pieces of all tracks lie side by side, sample sizes add up to the length of a piece, and
the lengths of all pictures add up to the length of the track. When one value breaks such a rule and exactly
one change makes it hold again, the value is corrected. A value that breaks no rule is never touched, so a
healthy index comes back unchanged. `Mp4Facts.index_fixes` counts the corrections; the verdict is then
`DamagedIndex`, the other facts are those of the corrected index, and `remux` writes it. When the tables of
picture times still contradict each other, `index_times_in_doubt` adds a `timing` loss to the report, and
`index_places_in_doubt` one for pieces that overlap, lie outside the media data or leave a rare gap. A clock is corrected only when the length then
fits to the last tick: a camera may show a part of a track, so a length that disagrees proves nothing.
A flipped bit in the decoder settings shows only in a decoder; `salvage` looks for it.

Healthy files say some things twice and not in the same words: lengths rounded up here and down there, edits that play
at 1.5x, a display width for pixels that are not square, a moved or scaled picture, room between the pieces. Two values
that differ prove nothing there. Such a value is corrected only when a third one takes a side (the media length, the
size in the parameter sets, samples that start and end where their codec says), or when no camera or editor writes it
(a display width more than three times off). ffmpeg 6.1 makes a track
with B-frames longer than its pictures by the wait for the first one: up to 16 whole pictures more are no damage. A track may also show less than it holds: a cut without a new encoding keeps
the pictures from the keyframe before it. So a clock is in doubt only when a track would show more than it holds, or when
the clock is no round number. `tests/healthy_index.rs` holds these files.

Each fragment of a fragmented file has a small index of its own (`mp4/flatten.rs`). A start time that is later than that of the
next fragment is wrong and not used. When the samples of a header do not fill the media behind it, and with one bit changed
they do exactly, that bit was flipped. A header that stays unreadable is left out like a lost one. The length of a box can be
wrong too: the next fragment is then looked for from the start of that box, also when it claims to reach past the end of the file.
All of these count as `index_fixes`.

An index can also be made to cost much. Every step of the corrections is counted against a fixed amount of work
(`MOST_WORK`), not against a clock, so the answer is the same on every computer; tables of more than four million
samples are not expanded. `tests/hostile_index.rs` measures the memory (`docs/design/agent-privacy.md` treats the input as hostile).

**Minor faults.** A file whose index lists samples past its end is `Truncated`, unless every
track lost less than one second (`MINOR_SECONDS`) and the last-seconds decode put out pictures:
then it is `MinorFault`. It plays to its end; a repair stays on offer. A track other than video
that cannot be read (no sample-size table, for example) goes to `Mp4Facts.skipped_tracks` and a
note; players skip such a track, so it does not damage the index. An unreadable video track
still does. The largest index read is 1 GiB.

**Download names.** A browser names an unfinished download `clip.mp4.part` (or `.crdownload`,
`.download`, `.partial`, `.opdownload`). The diagnosis judges the extension under the suffix
and keeps the suffix in `Diagnosis.download_suffix`. A complete file says to rename it. The
app's folder walk keeps such names when the extension under the suffix is a video extension,
and also keeps `.ts`, `.m2t`, `.wmv`, `.asf`, `.flv`, `.f4v`, `.mpeg`, `.m2v`, `.ogv`, `.mod`,
`.tod` and `.dv`.

`Verdict.kind`: `Healthy`, `HealthyButHard` (not broken; measured on this Mac, the system
decodes it slower than real time, see `playability.md` section 6), `MissingIndex`, `Truncated`, `MinorFault`, `DamagedIndex`,
`Empty`, `NotAVideo`, `CardImage`, `Unsupported`.

`Empty` is a promise: every byte of the file was read, and there are none, only zeros, or a file header
of at most 4 KB and only zeros after it (`diagnose/empty.rs`). A file with an index is never `Empty`; when
the index names another file for its video (a reference movie), it is `Unsupported`. A header or a blank start with unknown data after it is
`Unsupported`: FootageFix cannot tell whether that is a damaged video.

Advice comes only from the research doc (§1–§4): Sony pro "Restore Media" (in camera, before
offload), Panasonic "Video Repair" (MOV/ProRes only), GoPro SOS, DJI power-cycle with the card
in, Atomos recovery prompt, Insta360 File Repair, RED REDUNDEAD, ARRI Reference Tool (ART).

## 4. Strategy trait and runner

```rust
pub enum Applicability {
    Applicable { why: String },
    NeedsReference { why: String },   // would apply with a healthy clip from the same camera
    NotApplicable { why: String },
}

pub trait Strategy: Send + Sync {
    fn id(&self) -> StrategyId;                       // "remux", "canon_repi", ...
    fn applies(&self, d: &Diagnosis, ctx: &Context) -> Applicability;
    fn run(&self, d: &Diagnosis, ctx: &Context, out: &Path,
           events: &mut dyn FnMut(&PipelineEvent)) -> Result<Outcome>;  // cancel: ctx.cancel
}

pub enum Outcome {
    Candidate(Candidate),             // a new file at `out`
    Expanded { items: Vec<ExpandedItem>, notes: Vec<String> },
                                      // card image → recordings { path, hint, reference }
}

pub struct Candidate {
    pub strategy: StrategyId,
    pub path: PathBuf,
    pub expected: Expectation,        // { frames, seconds, basis } the strategy's index promised;
                                      // without an index: { media_bytes, covered_bytes,
                                      // bitrate_seconds } for the scorer (§5)
    pub losses: Vec<Loss>,            // { kind, seconds, span, held, audio_only, message }
    pub dropped_bytes: u64,           // input bytes not placed in any track
    pub detail: Option<Box<RepairReport>>, // Canon engine's report, when it made the file
    pub notes: Vec<String>,
}
```

`Context` carries the user's reference (`File`/`Dir`/`Auto`/`Builtin`), `RepairOptions`
pass-through (rotation, read-error policy, recording hint), the work folder, the output folder,
the scanner (if built), the cancel flag, and the Canon index (walked once, shared by both
Canon strategies).

Order (least invasive first):

| # | Strategy | Applies when | Implementation |
|---|---|---|---|
| 1 | `remux` | MP4/MOV with a readable or partly readable `moov` that is damaged: samples past the end of the file, 32-bit `stco` offsets that wrapped in a file over 4 GiB, `moov` after `mdat`, samples whose data the data check found damaged, or a `moov` the file ends inside. The readable tracks and tables are used: a cut sample table keeps its complete entries, the tables of a cut `stbl` are cut to the samples all of them describe, a cut box of unknown layout is left out, and a half entry is never used. A `moov` whose size field claims more than 1 GiB is called damaged and not read. A fragmented MP4 cut inside its last fragment is also repaired. | Pure Rust (`mp4/remux.rs`, `mp4/fragment.rs`): keep the `moov`, cut each track's tables to the samples inside the file and leave out damaged ones, unwrap offsets, write `co64`, copy the payload. A fragmented file keeps its complete fragments and gets its last one rebuilt. No ffmpeg. |
| 2 | `canon_repi` | Canon `repi` index found. | Existing engine, `ReferenceSource` from the user (`File`, `Dir`) or `Auto`. |
| 3 | `builtin_profile` | Canon `repi` found and a built-in profile may fit. | Existing engine, `ReferenceSource::Builtin`. |
| 4 | `generic_scan` | MP4/MOV payload without a usable index, or a `Headerless` payload, and no `repi`; needs codec settings (§4.1) and the scanner (§8). Scans `payload_offset..` the end of the data (from byte 0 for a bare payload). | Scanner output → `TrackPlan`s → audio fit (§4.2) → existing `mp4::writer`. |
| 5 | `builtin_scan` | A person chose a healthy clip and `generic_scan` applies. Runs only when the clip is in doubt (below). | `generic_scan` without the clip: settings from the stream or a built-in profile. |
| 6 | `card_carve` | Input is a card image or device. | Existing `carve::scan` + `extract`; returns `Outcome::Expanded`. |
| 7 | `salvage` | MP4/MOV with a usable index and damaged pictures or sound. Needs ffmpeg. Skipped when `remux` made a file that decodes without a message, unless the codec hides damage. | §4.5. |
| 8 | `rewrap` | A container in `container::handles` (AVCHD, MPEG transport streams, MXF, MKV, WebM, AVI) whose `contents` show a problem and hold a picture stream FootageFix can write. Never together with 1 to 6. | Pure Rust (§4.4): packets → pictures and sound frames → timeline → a new MP4 or MOV. |

Damage inside one picture leaves the packets or the index in order, and the diagnosis decodes only
the start and the end. So before `fix` calls any file healthy, it plays all of it (up to 2 GB, or
with `--full-decode`; samples otherwise). Errors turn the verdict into `DamagedData`, and `rewrap`
runs for its containers; there, errors in the first second do not count. `diagnose` alone does not
do this.

For H.264 and HEVC in MP4 and MOV, no message from the decoder is not enough: most flipped bits in a small
H.264 picture give a wrong picture without one. When the whole file was played, `codec/strict` reads its coded data too.

**A clip never makes the result worse.** A chosen clip can be of another camera or mode. Before the scan,
its picture settings decode the first pictures of the recording (`Expectation::clip_decodes`, up to 40).
`builtin_scan` runs when the scan with the clip gave no result or one that no picture can be shown of;
when the clip does not decode the first pictures and the result has errors; when many pictures are
broken; or when less than 80 % of the data found a place. Errors alone are no reason: damaged data has them with
the right clip too. Its result wins only when it shows clearly more pictures without an error (over 1 %,
`pipeline::beats_the_clip`): the clip knows the speed, the sound and the orientation better. A result with much less
sound (under 90 %) needs a quarter more good pictures. The settings line of the report then says that the clip does
not fit. With "Use this clip anyway" the person's choice stands: `builtin_scan` runs only when the clip gives no file
that passes the gates, and the report says so. It does not run either when the folder for the results lacks room for a
second file of the input's size. Canon files with a recovery index have `builtin_profile` for the same.

"Reference graft" (spec row 4) is `canon_repi` with a user clip for Canon, and
`generic_scan` with a user clip for everything else.

### 4.1 Codec settings without a healthy clip

Status: built 2026-12-01 (`feat/cutoff-settings`). Module `pipeline/settings.rs`, bank
`bank.rs`.

Most cameras keep the decoder settings of a recording (H.264/HEVC parameter sets, the audio
configuration, the frame rate) only in the index, so a recording cut off before its index was
written needed a healthy clip from the same camera. `settings::resolve` now finds the
settings itself, in this order:

1. **The file's own provisional header.** It wins over a clip, except with "Use this clip anyway", when its picture
   settings decode the first pictures: the media data can hold the index of another video. With a chosen clip a header
   that does not show this is passed over; without one it becomes one candidate of step 3. iPhones (and other AVFoundation writers) put a full
   `moov` into the media data as a `hoov` box about 10 s into a recording. It describes this
   recording: settings, sample layout, rotation, creation date and place. The output keeps its
   metadata (`keep_reference_metadata`), its creation time, and its frame rate snapped to the
   nearest standard rate within 1 % (the header covers the first seconds only).
2. **The user's clip** (`--reference`): used as given, and checked (§4, `builtin_scan`). A clip that decodes the recording is
   also compared with the built-in settings of the same picture size (`settings::with_right_tones`, by the rules
   of "Which tones are right" below), because two cameras can differ only in tables that a decoder does not check. When
   others fit better, they replace the clip's picture settings; its sound, speed and orientation stay.
   In that case, and when recording and clip name different cameras in their data, the report has a loss of kind `tones`,
   so the app never says "Fully recovered". "Use this clip anyway" replaces nothing. No other picture size is looked
   for in this comparison (`picture::compare`). When several tables tie and the clip's are among them, the clip keeps
   "Fully recovered" only when it is proven to be of this camera: both files name the same model, or the recording
   carries the clip's very parameter sets. Else the report calls it a guess. Limit: a clip that decodes the recording,
   with no built-in profile of its size to compare and no camera name in either file, is trusted. Two modes of one model
   count as the same camera. A header in the media data that belongs to another recording of the same camera and mode
   decodes the pictures like the right one, so it can win over the clip.
3. **A healthy clip nearby** (automatic mode only): the input's folder, its sibling folders,
   and the card root (the folder above `DCIM`, `PRIVATE`, `M4ROOT`, `AVCHD`, ...), at most 400
   clips, one per distinct set of sample entries. Never the input, hidden files, or a
   FootageFix output (`_repaired` in the name, or inside a work folder).
4. **The stream's own settings.** In-band VPS/SPS/PPS (renders, some drones) become an
   `hev1`/`avc3` entry; the SPS's VUI gives the frame rate and
   its cropping the picture size. A ProRes frame header gives the size, chroma format and
   frame rate. Audio is guessed from a short list (AAC 48/44.1 kHz mono/stereo, 16-bit and
   24-bit PCM). Two rates can be missing then, the frame rate and the AAC sample rate; how they
   are settled is in `generic-scan.md` §4.6.
5. **The built-in profile bank** (`profiles/general.json`, 238 modes of iPhone, iPad, Mac,
   GoPro, DJI, Sony, Insta360, Panasonic, Canon, Nikon, Fujifilm, Blackmagic and Android phones
   from Samsung, Google, Xiaomi and Motorola). The Android modes come from openly licensed
   (CC BY, CC0) originals in research archives. A profile is
   a healthy original's `ftyp` and its `moov` stripped to one template per track: the sample
   entry, timescale, mean frame duration, and the first 120 video samples' table (offsets,
   sizes, chunks, keyframes: the camera's layout, no media). `udta`, `meta`, `uuid`, Apple
   `mebx` tracks, times and the display matrix are removed. Built with `footagefix profiles
   harvest-general <list.json> -o general.json`; `FOOTAGEFIX_PROFILE_BANK` names another bank
   file.

   Android phones do not keep a steady frame length. Their profiles say so (`varies`): the
   nominal rate (30, 60) is written, and the lengths the camera really used are gone with the
   index. The sound's length then sets the video's total time (`generic-scan.md` §4.6).

Candidates of steps 3–5 are ranked together. Each is scanned over the first 2 MiB (when there
are more than 12) and the best are scanned over 8 MiB (at least four frames' worth for large
ProRes frames). Every candidate that places as many video bytes as the best (within 1 %) stays,
up to 48. Those that also place the sound come first (sound is compared on its own: it is
often under 1 % of the bytes), then clip before in-band before profile, then the profile
whose mean frame size is closest.

**Picture settings are checked on their own** (`pipeline/picture.rs`). A profile bundles
picture settings, sound settings and a layout, and a recording can need the picture of one and
the sound of another, or a size no profile has. ffmpeg decodes the first keyframe and up to 39
frames after it as a raw stream (from memory, no temporary file):

1. every distinct set of candidate settings at its own size, in the order above;
2. then every distinct encoder (settings that differ only in size are one) with the size in the
   SPS replaced. For H.264 a wrong width always gives errors, and decoding into a picture that
   is too tall gives the number of missing blocks, so the height follows. For HEVC, known sizes
   are tried: widths from the most to the least common, and the tallest picture of a width first.

An HEVC decoder says nothing when a frame ends before the picture does, so a wrong size can
decode without an error. The keyframe must therefore fill the picture down to its last row: where
no block was written, both colour planes are still zero, which no camera writes. This needs the
`rawvideo` encoder in ffmpeg; without it, HEVC sizes are not replaced.

Without an error more than one set can fit, because a decoder does not notice every wrong setting; when
the run itself is damaged, the sets with the fewest errors fit. Six frames decide first and the longer run confirms: a wrong HEVC size passes six frames now and
then. If the winner is not the first candidate, the first candidate keeps its sound, layout and
timing and takes the winner's sample entry. The report names both sources.

**Which tones are right** (`settings::right_tones`). A wrong table for the picture detail (scaling list) or
a wrong colour offset gives no error, only wrong tones, up to 30 of 255 steps. An iPhone 11 Pro
recording came out wrong in every picture with the table of an iPhone XS. When several sets fit:

1. Settings from the stream itself are the recording's own.
2. `picture::tell_apart` decodes the frames from one keyframe to a little after the next ones (at most 100,
   two keyframes) into small pictures. Between two keyframes each picture builds on the last one, so with wrong settings the error grows,
   and the next keyframe starts afresh: the picture jumps there. The set with the smallest jump, against the contrast, wins
   when every other one has 1.2 times as much. On 31 camera recordings of 5 makers, each with
   3 to 13 tables, no wrong table won clearly. Tables that differ much jumped 1.3 to 11 times more, but for
   three recordings (fast motion, little contrast) without a clear answer. Tables of one maker can be nearly equal (one step of 255 apart): these tie. The strength of block
   edges was tried too and does not tell them apart.
   A set that lets a picture build on fewer others than the recording does (H.264, `max_num_ref_frames`) makes the
   decoder take the wrong ones, without an error and too shortly for a jump. Room for more than needed never changed a picture
   (x264 with 1 to 5 references). So of two sets that differ in nothing else and give different pictures, the one with less room is out.
3. Of sets that tie, those of the camera that the recording names: Sony and DJI write the model beside every picture.
4. Else it is a guess: a chosen or nearby clip first, then the set that most camera models share. The report has a loss of kind `tones`
   and the app says "Recovered (the tones may be a little off)", never "Fully recovered".

Tones say little about the frame rate and the sound. Those stay with the first candidate that decodes and has room for enough references, unless the recording
names the camera or one clip is the only one that fits.

Sets with equal pictures can still say to show them differently: the whole colour description counts (black at 0 or at
16, matrix, primaries, brightness curve such as HDR, field order) and the shape of a pixel. Nothing in the pictures
tells which is right: the camera's name decides, then a clip. Else the likeliest candidate stays, as a guess. In the bank this concerns 64 of the 141 H.264 profiles.

**How a size is found.** An H.264 keyframe says how wide it is: decoded into a picture 8192 points wide, its
first row is read as it was written up to the true width, and there the decoder loses its place, at once or up to five
blocks later. Settings of another encoder break after a few blocks. So one decode for each encoder gives
the width, for any size (`picture::widths`). The widths up to ten blocks before the break are tried first, then the
widths cameras use that lie further before the break, for every encoder (a decoder never breaks before the edge, so a
wider picture is impossible). The search ends after a number of tries, never after a time: a busy computer
gives the same result as an idle one. It reports its progress after each batch of tries (stage `picture_size`) and
stops after the batch that runs when a person cancels.

Known limits, left for later: the pictures are compared at 320 points wide, so two sets whose pictures differ only in
finer detail count as equal; and a set whose decode of the compared frames takes more than 60 s is not compared, so the
choice among the rest stays a guess.

Without ffmpeg, the first candidate is used as it is. ProRes and AV1 carry their own picture
settings: there the candidate with the fewest errors in a small rebuilt file wins.

**Sound no candidate has.** When the winner finds no AAC in the recording, plain AAC (AAC-LC,
stereo and mono) is tried in place of its sound. It is taken when at least 12 frames can be read
to their last bit and the picture is found as before. Many phones record in mono, and a
candidate with uncompressed sound "finds" it in any bytes. The sample rate is then worked out
with the frame rate (`generic-scan.md` §4.6).

The winner's source is the candidate's `settings` and the report's `settings_source`
(`kind`: `own_index`, `user_clip`, `auto_clip`, `in_file_header`, `in_band`,
`builtin_profile`; `detail`; `description`). `FOOTAGEFIX_SETTINGS_DEBUG` prints every
candidate's probe to stderr.

`applies()` stays cheap: `generic_scan` is applicable without a clip when a provisional header,
in-band settings, ProRes frames or a bank profile of the payload's codec exists
(`settings::clipless_possible`); the probing happens in `run()`.

### 4.2 Sound in step with the picture

`pipeline/audiofit.rs`, called by `generic::build_output`. A scan finds samples, not times:
each rebuilt audio track starts at 0. Two things then break sync in a cut-off file:

- **Sound lost at the start.** Writers keep the sound ahead of the picture in the file (an
  iPhone writes the first 2 s of sound before the first frame, then stays about 1.5 s ahead).
  When the start is damaged, that sound is gone and the rest plays early.
- **Uneven ends.** At a cut, sound written ahead runs past the last frame, or the picture runs
  past the last sound written.

`fit_audio` measures the lead: for every sound chunk but the first, its time minus the time of
the next picture chunk in the file; the median when at least three chunks agree within 0.25 s.
It compares the reference's lead (the camera's habit, from its sample table) with the scan's.
A difference of 0.1–30 s is sound lost at the start: silence takes its place (a loss in the
report), or, when the picture lost more, the sound before the first frame is left out. Then
every audio track ends at the last frame: cut, or filled with silence (PCM zeros after the
payload, or a silent AAC-LC frame for one or two channels; a loss in the report).

Frames before the first keyframe need a picture that is gone (a damaged start): they are left
out (`generic::drop_before_first_keyframe`) instead of decoding with errors.

### 4.3 Damage inside a recording

A zeroed or overwritten block takes some frames away. The frames after it are intact, but many are
drawn from a picture that is gone. `pipeline/holes.rs` runs after the scan and:

1. **leaves out damaged frames**: a run of zeros inside a NAL unit or a ProRes picture (the check
   that also reads indexed files, `diagnose/datacheck.rs`);
2. **leaves out frames that need a lost picture, and no others.** An HEVC frame lists the pictures
   it needs (the short-term reference picture set of its first slice). H.264 reference frames are
   numbered (`frame_num`), so a missing one shows as a jump; then everything up to the next IDR
   picture, or the next I picture with a recovery point, is left out. An I picture without such a mark
   (GoPro HERO6 writes one between two IDR pictures) will do when every frame up to the next mark
   names one reference picture, the one before it. ProRes frames stand alone.
   Without a trace of damage (zeros in a frame, or unclaimed bytes between two frames) nothing is
   left out. When the references do not add up away from any damage (2 % of the frames or more),
   the settings do not describe them well enough; then only the simple rule holds: after 64 KiB of
   zeros or more, go on at the next keyframe;
3. **works out the lost time.** The unclaimed bytes at the file's own rate give a rough number of
   frames. Where every undamaged group of pictures has the same length, the frames between the
   two keyframes around the hole must fill whole groups, which makes the number exact.

The last good picture then stands still over that time, so everything after the hole keeps its place.
Pictures are not shown in decode order: the places the lost ones leave empty are found with the
pictures' own count (`generic::held_places`).

**The sound** loses another length than the picture. `audiofit::missing_sound` measures how far the
sound runs ahead of the picture on both sides of the hole (up to 16 chunks each). Less lead after it
means sound is gone: silence takes its place at the point where the data stops. More lead means the
hold is too short: it is made longer. Sound found inside the hole is kept.

The report has one loss per hole with `held` set and its span. Tests: `tests/damage_inside.rs`
(every picture is compared with the whole clip by checksum and time).

### 4.4 Other containers (`container/`)

An MP4 without its index has to be searched for frames. The containers here were made to be
written while the recording goes on: every packet says which stream it belongs to and, mostly,
when it plays. The repair reads the packets it can trust and writes a new file.

1. **Read** (one module per container): packets, streams, time stamps, and the places where data
   is missing.
2. **Cut** (`video.rs`, `audio.rs`): the bytes of a stream become pictures and sound frames.
   Each picture knows whether decoding can start at it, whether others are built on it, and
   whether the pictures it is built on are there.
3. **Plan** (`build.rs`): stretches of continuous time follow each other. Pictures that cannot
   be decoded are left out; the last good one holds. Missing sound becomes silence. Losses get
   their place and length.
4. **Write**: the media data is written while reading, and the index at the end, so memory use
   does not grow with the file's media.
5. **Check** (`check.rs`): with ffmpeg, the new file is decoded, frames with errors are left out,
   and the file is written again. At most 6 rounds and 10 minutes, for files up to 2 GB.

The new file is an MP4 when all its streams are at home there, else a MOV (PCM sound, MPEG-2 and
editing codecs). `pipeline::output_name` and the app's output planning ask
`rewrap::output_extension` for the extension.

Problems in `contents` map to the verdict: `damaged_data` → `DamagedData`, `damaged_index` →
`DamagedIndex`, `unfinished` → `MissingIndex`, `cut_off` → `Truncated`. A file with no problem
whose first second or last two do not decode gets `DamagedData` or `Truncated` from that check.

Runner rules:

- Every strategy writes into a hidden work folder next to the output
  (`.<stem>.footagefix-work/<strategy>.mp4`). The input is opened read-only.
- After each candidate, the runner scores it. If it is **complete** (all gates pass, frames
  equal the index and all decode, duration within 2 % of the expectation, no decode errors,
  A/V in sync), the
  runner stops: later strategies are more invasive and cannot do better. `--try-all` runs every
  applicable strategy anyway.
- The winner is renamed to the output path. Losers are deleted, or moved next to the output as
  `<stem>_repaired.<strategy>.MP4` with `--keep-candidates`. The work folder is removed.
  With `FixOptions::keep_dir` the losers that passed the gates go to that folder instead, and
  `FixReport::alternatives` reports each one as if it had won. The app uses this to let a person
  compare results; the caller deletes the files.
- A strategy error is recorded as a failed attempt; the next strategy runs. Cancel deletes
  everything the run wrote.

**Sony `.RSV`.** `generic_scan` reads these files block by block (`scan/rsv.rs`,
[format notes](../format/unfinished-camera-files.md)) when they start with Sony's camera data. The
layout says how many pictures each block has, so losses are counted, not estimated
(`ScanOutput::lost_pictures`). `Diagnosis.unfinished` names the kind of an unfinished camera file.

### 4.5 Broken pictures under a whole index (`pipeline/salvage.rs`)

A flipped bit in a picture leaves no sign in the index and seldom one in the structure of the data. Three
witnesses name the broken samples of an MP4 or MOV:

1. **`codec/strict`** reads the coded data of H.264, HEVC and AAC LC to its last bit, without making a
   picture. The arithmetic coding gives a value for any bits, so a decoder goes on after a wrong one and
   shows nonsense. The slice then does not end where the encoder ended it, and that is the test. A check that calls more
   than half of a track broken does not understand the recording, and its answer counts for nothing, unless the decoder
   complains too: then the decoder settings are in doubt. They are also in doubt when every picture reads well, the decoder
   complains about most, and with one other bit in the settings it does not. (ffmpeg 6.1 shows blank pictures then.)
2. **`salvage/locate.rs`** decodes with ffmpeg, one thread, in parts of 30 s cut at keyframes. `-debug_ts` prints each
   frame in step with the decoder's messages, so a message names a picture. The parts depend on the recording
   only, so the answer is the same on every computer. Sound messages come from another thread, so for sound
   ffprobe lists the frames: a packet that gives none is broken.
3. The new file is decoded again. What the decoder still reports is left out too, up to 5 rounds. After the recording was
   played once from start to end, only the parts beside new gaps are played again. A file made of fragments is not played
   itself, only the new file: its times can start anywhere.

A broken picture is left out with the pictures that build on it, up to the next keyframe (`plan_remux_dropping`). An
H.264 picture that no other one refers to goes alone, when the number of the next picture confirms it: the bit that says
so can be the flipped one. The picture holds still there, the sound plays on, and the report
gives the time as a loss. Nothing is concealed: every picture in the new file is one the camera recorded.

**Decoder settings** (`salvage/settings.rs`). When none of the first keyframes decodes, one flipped bit in `avcC` or `hvcC`
may be the reason. Only bits that a decoder uses are tried: the head and the parameter sets, not what an encoder adds beside
them (x265 stores 2 kB of its options). The strict check reads the pictures with each of them, and with a wrong one they do not
end where they must. ffmpeg judges only what is left. How many bits it may judge depends on the size of the picture only
(`MOST_WORK`), so a busy computer gives the same answer. When a decoder does not answer within a minute, or the whole search
takes ten, `salvage` fails and says that the decoder took too long. The search runs once for each file. Some settings matter only between keyframes: when the keyframes decode but the strict check calls
most pictures between them broken, it chooses the bit alone. Several bits can give a picture. Those that disagree with the
picture size stated elsewhere drop out. When the rest show different pictures, or nobody could compare them, or not every bit
could be tried, the report says that the picture may be wrong. A clip with one keyframe has no second one to compare: there
the pictures behind it must read well too.

**Measured** with single flipped bits in clips of x264, x265 and Apple's encoder: of 119 wrong H.264 pictures ffmpeg reported
79 and the strict check named 118; of 40 wrong HEVC pictures, 4 and 40. No whole picture of 35 encoder settings was called
broken.

H.264 with variable-length codes (CAVLC) has its own reader (`h264_vlc.rs`). A wrong sign there leaves a slice that ends
right, so single flipped bits stay hard to see: of 360 wrong pictures ffmpeg reported 230 and the reader named 237.
Overwritten stretches do not: ffmpeg reported 242 of 360, the reader 360. No whole picture of 55 encoder settings was called broken.

**Not seen:** H.264 with 4:4:4 or with mixed frame and field blocks (MBAFF), and ProRes, AV1 and VP9, get witness 2 only. When
the new file holds one picture that witness 1 did not prove whole, which is every picture of CAVLC, the report says that others
may be broken too.

**Limits.** The strict check holds at most 256 MiB of picture state at a time, whatever size the parameter sets claim, and reads
no sample above 16 MiB. A small sample that claims a picture far larger than 8K is not read. Above 2 GB `remux` looks at parts
only, as every other check does, and the report says so. A decoder in `locate` that prints nothing for five minutes is stopped,
and `salvage` fails with that reason. It reads 256 samples spread over the track first; when none is whole, it does not know the
recording and skips the rest.

## 5. Scorer

`measure(path, opts) -> Measurements` parses the candidate with our own box parser and, when
ffmpeg is found (`ffmpeg::find_ffmpeg`), decodes it. `score(&Measurements, &Expectation, &Diagnosis) -> Score` is pure
and deterministic.

Hard gates (fail = rejected):

1. The file opens with our parser (`ftyp`, `moov`, every track's sample table).
2. Every sample lies inside the file.
3. A file over 4 GiB uses `co64` (a 32-bit `stco` there silently corrupts the file).
4. No track has zero samples; there is a video track.
5. At least one picture can be shown. Only a full decode that reports damage and outputs no picture
   fails this; a sampled, missing or impossible check does not.

Points (max 1000):

| Points | Measure |
|---|---|
| 400 | Recovered video duration ÷ expected duration (below). ≥ 98 % counts as full. |
| 200 | Video frames ÷ frames the index promised (or the expected duration × frame rate). More frames than promised also loses points; frames the decoder does not output (full decode, `-progress` count) count as missing. |
| 250 | Decode damage: `ffmpeg -v error -f null -` over the whole file when it is under 2 GB, else 3 × 2 s samples (10 %, 50 %, 90 %) and the last 2 s. Only lines that mean damage (or that nobody has sorted yet, `ffmpeg::classify_line`) count; harmless lines do not. Each counted line has a place in the file (the decoder's position from `-progress`, merged into `DecodeCheck.spans`). 0 = 250, 20 or more = 0. Damage only in the last second, with every picture decoded, is an end that stops early, not damage. Unchecked, or a candidate this ffmpeg has no decoder for, = 125 (not a rejection). |
| 100 | Every audio track's duration within one video frame of the video. Compressed audio (AAC) may run up to 3 packets longer (encoder priming and the last packet's padding: a healthy iPhone file's AAC table is 44 ms longer than its video); priming that the edit list skips is subtracted first. |
| 50  | First video sample is a keyframe and no two keyframes are more than 10 s apart. |

**Expected duration.** A strategy that read an index (`remux`, the Canon strategies) promises
its length. `generic_scan` reads no index, so the scorer estimates what a full recovery holds
and takes the **largest** of the estimates that exist:

1. the diagnosis estimate (file size ÷ data rate; Canon);
2. **coverage**: recovered seconds ÷ the share of the media data placed in a track. The
   strategy reports the bytes it searched (zero bytes left out: padding and never-written
   space are not media) and the bytes it placed. A scan that placed 9 % of the bytes recovered
   about 9 % of the recording;
3. **reference data rate**: half the seconds the media bytes hold at the reference clip's
   data rate (all tracks' sample bytes ÷ the video duration). A clip's rate varies with the
   picture, but not by half, so a recovery below this floor is short whatever it placed.

For one file, estimate 1 and 3 are fixed and estimate 2 grows more slowly than the recovery,
so recovering more never lowers the score (`pipeline::score` tests
`a_fuller_recovery_never_scores_lower`, `short_recovery_without_an_index_scores_low`). Before
this, a scan with no estimate got the full 400 for any length: an Insta360 copy with 4 of 106
frames scored 800. `Score.expected_seconds` and `expected_basis` record the estimate; the
report adds a loss for the gap between it and the recovered length ("About 3.4 s less than the
file's size suggests …").

Ties: fewer dropped bytes, then more tracks, then the earlier strategy. `Score.explain` lists one
plain sentence per line, for example "frames 7 205 of 7 205 (index)".

## 6. Report

```rust
pub struct FixReport {
    pub input: PathBuf,
    pub diagnosis: Diagnosis,
    pub result: FixResult,            // Repaired | NothingToRepair | Failed | Expanded
    pub output: Option<PathBuf>,
    pub winner: Option<StrategyId>,
    pub attempts: Vec<Attempt>,       // every strategy: skipped/failed/scored + kept/deleted
    pub recovered: Option<Recovered>, // duration, frames, tracks in plain words
    pub lost: Vec<Loss>,              // "The last 0.40 s (12 frames) were never completely written"
    pub summary: Vec<String>,         // plain sentences, first one answers "did it work?"
    pub repair: Option<RepairReport>, // Canon engine detail when it made the winner
    pub children: Vec<FixReport>,     // card image: one per recovered recording
}
```

Losses come from the winning strategy (truncated tail, damaged regions, unreadable sectors,
samples past the end of the file) and from the estimate (recovered vs expected, only when the
strategy had no index of its own). Trimmed audio, empty tail space and dropped boxes are notes,
not losses.

Each loss has a `kind`: `cutoff` (the end was never saved in this file), `damaged` (recorded data
inside the file is lost), `track` (a whole track left out) or `other` (data no track claimed, a
shortfall no other loss explains). A loss whose place in the recording is known carries
`span: [from, to]` in seconds of the recording; `audio_only` marks sound lost under a picture
that is there. The app draws spans on a timeline and labels a file Partly only for a loss
inside the file. Where each strategy places its losses:

| Strategy | Cut-off end | Inside the file |
|---|---|---|
| `remux` | Samples the index lists past the end of the file | Damaged stretches left out (held picture) |
| `remux` (fragmented) | The cut part of the last fragment | — |
| `canon_repi` | The group the camera stopped in | Each timeline gap at its frame position (held picture) |
| `rewrap` | The unfinished last picture | Lost or damaged pictures (held picture) and sound, each with its place |
| `generic_scan` | `mdat` declares more bytes than the file holds (missing bytes at this file's data rate); data after the last frame that holds no whole frame; sound never written at the end | Frames before the first keyframe; stretches of 256 KiB of zeros or 1 MiB of unreadable data between frames (`find_gaps`), placed after the frames before them; sound lost at the start |

More than 12 unreadable stretches that are not zeros are a track the scan does not know (spatial
audio, a second angle), not damage, and are not drawn.

`--no-decode` turns ffmpeg off everywhere (diagnosis and scoring).

Messages name the format the user gave. The engine's error texts were written for Canon `.DAT`
files; `Error::user_message_for(kind)` rewords them for the input's format (`pipeline::file_kind`:
the extension in capitals), so a failed MP4 says "This MP4 file can't be repaired yet", not
".DAT".

Remux details learned while building it:

- **Damaged samples** (`remux::plan_remux_dropping`). A damaged video frame takes the rest of
  its GOP with it: every frame up to the next keyframe (`stss`), and the leading pictures after
  that keyframe (shown before it, so they refer to the frames before it). A damaged AAC packet
  goes alone. Each left-out sample's duration is added to the kept sample before it, so every
  kept sample keeps its time: the picture holds still over the gap and the sound plays on, in
  sync, and the length does not change. Samples left out at the very start become an empty edit
  (`elst` media time -1). Chunks are split where a left-out sample breaks them; `ctts`, `stss`,
  `sdtp` and `sbgp` keep the kept samples' entries. The loss is reported with its time span
  ("1.62 s of video from 16.40 s to 18.02 s (72 frames) was damaged and was left out"); such a
  loss is `held`, so it does not add to the expected length in the summary.
- **Fragmented MP4 cut inside its last fragment** (`fragment::plan_trim`). Every complete
  `moof`+`mdat` is copied unchanged. The last `moof` is rebuilt with each `trun` cut to the
  samples whose bytes are in the file, then padded with a `free` box to its old size, so every
  data offset (relative to the `moof` or absolute) still points to the same bytes; its `mdat`
  header gets the new size. Sound that would play past the video's end is cut too. `sidx`,
  `mfra` and `mehd` (which describe the uncut file) become `free` boxes of the same size, and
  the `mvhd`, `tkhd`, `mdhd` and single-edit `elst` durations are capped at the kept length.
  When the cut falls inside the last `moof`, the file ends before it. The scorer counts a
  fragmented file's samples from its fragments.

- Cut B-frame video at a **display-closed** point: the largest prefix whose display times all
  come before every later frame's. Otherwise players drop the frames shown after missing ones.
- Shorten an existing single edit (`elst`) by exactly the media removed. Recomputing it from
  the media time breaks the writer's convention (B-frame shift vs AAC priming).

## 7. Event stream (for the app)

`PipelineEvent`, JSON with `#[serde(tag = "event", rename_all = "snake_case")]`, one per line
with `--json`:

`input {path}` (each folder member or card recording), `diagnosed {diagnosis}`,
`strategy_skipped {strategy, reason}`,
`strategy_started {strategy, message}`, `phase {strategy, message}`,
`progress {strategy, stage, done, total}`, `note {strategy, message}`,
`strategy_failed {strategy, reason}`, `scored {strategy, score}`,
`chosen {strategy, output}`, then the CLI prints `result {fix: FixReport}`.

Canon engine events are translated into `phase`/`progress`/`note`. Before it scores a
candidate, the runner sends `phase {strategy, message: "Checking that the result plays"}`; the
decode check stops when the run is cancelled (`score::measure_until`), and the run then deletes
every candidate and ends with `Cancelled`.

The desktop app's general flow (`app/src-tauri/src/engine/general.rs`) calls
`pipeline::diagnose_and_plan` and `pipeline::fix` directly and turns these events into one
progress line per strategy and stage.

## 8. Interface for the unindexed scanner (`src/scan/`, other agent)

Defined in `pipeline/generic.rs` (`footagefix_core::pipeline::generic`). This is the final text;
an oracle scanner in `tests/pipeline.rs` proves the moov build decodes every frame:

```rust
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use crate::{FourCC, Result};
use crate::read_at::ReadAt;

/// One output track the scanner may assign bytes to. Built from a reference clip's `trak`
/// (or, later, from in-band parameter sets).
#[derive(Clone, Debug)]
pub struct TrackTemplate {
    pub handler: FourCC,              // b"vide", b"soun", b"tmcd", b"meta", ...
    pub codec: FourCC,                // sample entry type: avc1, hvc1, mp4a, ipcm, twos, ...
    pub sample_entry: Vec<u8>,        // the raw stsd entry, its 8-byte header included
    pub timescale: u32,
    pub sample_duration: Option<u32>, // constant duration in `timescale` ticks, if known
    pub pcm_frame_bytes: Option<u32>, // PCM: bytes per audio frame (all channels)
}

pub struct ScanInput<'a> {
    pub src: &'a (dyn ReadAt + Sync),
    pub range: Range<u64>,            // the unindexed mdat payload
    pub tracks: &'a [TrackTemplate],
    pub nal_length_size: u8,          // from the video template's avcC/hvcC (1, 2 or 4)
    pub reference: Option<&'a Reference>, // the healthy clip, for the scanner's layout model
}

pub struct ScannedSample {
    pub track: usize,                 // index into ScanInput::tracks
    pub offset: u64,
    pub size: u32,
    pub keyframe: bool,
    pub time_hint: Option<i64>,       // decode time in the track timescale, when known
}

pub struct ScanOutput {
    /// Sorted by offset. Samples of one track are in decode order. A PCM sample is a run of
    /// whole audio frames (size % pcm_frame_bytes == 0); every other sample is one access unit.
    pub samples: Vec<ScannedSample>,
    pub unassigned: Vec<Range<u64>>,  // bytes no track claimed
    pub notes: Vec<String>,           // plain sentences for the report
}

#[derive(Clone, Copy, Debug)]
pub struct ScanProgress { pub done: u64, pub total: u64 }  // bytes of `range`

pub trait UnindexedScanner: Send + Sync {
    fn name(&self) -> &'static str;
    fn scan(&self, input: &ScanInput, events: &mut dyn FnMut(ScanProgress),
            cancel: &AtomicBool) -> Result<ScanOutput>;
}
```

Wiring: `pipeline::default_scanner()` returns `scan::Scanner`, an adapter in `src/scan/mod.rs`.
It converts the templates, learns the chunk layout from `reference` (`scan::learn_layout_from`),
runs `scan::scan_with`, and drops the scanner's `pts_hint` (the pipeline derives display order
from the frames itself). Both sides take a PCM track's frame size from its sample entry first
(`scan::entry::pcm_frame_bytes`), so the pipeline cuts PCM runs at the size the scanner used.
`GenericScan` turns the output into one `TrackPlan` per track (contiguous samples share a
chunk; PCM runs become `size / pcm_frame_bytes` samples), computes keyframes and `ctts` with
the existing `FrameAnalyzer`, and writes `ftyp + moov + mdat` with `mp4::writer`.

ProRes and AV1 (`generic::self_delimiting`) skip the `FrameAnalyzer`: their frames need no
parameter sets, display order is decode order (no `ctts`), and the keyframe flags come from the
scan (every ProRes frame; AV1 samples with a sequence header and a shown key frame). A ProRes
frame header holds the picture size. When it differs from the healthy clip's (a clip recorded in
another mode), the output's `tkhd` and sample entry take the frames' size
(`MoovOptions::picture_size`) and a note says so. The reference's data rate then says nothing
about this recording's length, so the scorer does not use it as an estimate. A last ProRes
frame whose coded picture ends in 1 KiB or more of zeros was only partly written (the camera or
encoder stopped mid-frame): it is left out (`generic::prores_unfinished`), because it decodes
with its lower part missing. Audio that would play past the last frame is cut at the video's
end (`generic::trim_audio_to`): writers that put audio ahead of the frames (Adobe renders,
AVFoundation) leave up to a few seconds of sound with no picture when a recording is cut off.
This applies to ProRes and AV1 only for now; the H.264 and HEVC paths keep that audio. A
reference audio track that the scan could
not fill (Apple `apac`, variable-rate Opus) is left out of the output with a loss that names the
codec; the video and the other tracks are still written.

Every rebuilt video frame gets one duration. It is the reference's **mean** frame duration,
not its most common one: iPhones record 29.97 fps in 1/600 s ticks (most frames 20 ticks, some
21), and 20 ticks for every frame ran the video 0.1 % fast (0.23 s short after 4 minutes, so
the audio drifted by that much). `generic::exact_rate` snaps the mean rate to the nearest
standard rate (NTSC `n × 1000/1001` or whole, within 0.02 %) and gives the track a timescale
that holds it exactly (30000 and 1001 for 29.97); the writer writes that timescale into
`mdhd`. Other rates keep the reference's timing.

That rate is a guess when nothing in the file says how long each frame lasted
(`FrameTiming::Constant`). `pipeline/rate.rs` makes the best of it (`generic-scan.md` §4.6) and
lists every rate that something speaks for in `FixReport::likely_rates`. A person who knows the rate can give it (`FixOptions::frame_rate`);
the rebuild then uses it and reports `FrameTiming::Chosen`. When the recording's own fragment
headers survived, they win over the given rate.

## 9. How the Canon code maps in

| Existing | In the pipeline |
|---|---|
| `repair::classify_input`, `repi::walk_window`, `layout::analyze` | Diagnosis (`CanonDat`, camera, family, estimate) — sampled, not a full walk. |
| `repair::repair` with `File`/`Dir`/`Auto` | `canon_repi`. |
| `repair::repair` with `Builtin` | `builtin_profile`. |
| `RepairReport` (truncation, gaps, unreadable, trimmed) | `Candidate.losses`, `FixReport.repair`. |
| `carve::scan_path` + `extract` | `card_carve` (`Outcome::Expanded`). |
| `ffmpeg::ffmpeg_path` | Decode check in diagnosis and scorer. |
| `mp4::writer::build_moov_with` + `write_file` | `generic_scan` output. |

## 10. Verification (2026-11-27)

- Canon: `footagefix fix` and `footagefix repair` on 2 `.DAT`s per family (A: ABC37708, ABC39659;
  B: ABC12203, ABC33743; C: B_0004C544…, A_0037C773…): frames = index, full decode clean,
  every audio track within one frame. `fix` picks `canon_repi` and stops (complete). A 32 GB
  R3 `.DAT` (ABC33835): diagnosis 0.98 s, `fix` 123 s, 16,383 frames = index, sampled decode
  clean.
- Card image: a FAT32 image holding a `.DAT` → carved, repaired with `builtin_profile`.
- General corpus (`corpus-general`, 1,395 files, < 1 s each): all healthy MP4/MOV originals
  judged healthy; MXF and MTS reported unsupported; moov-less and truncated variants judged
  missing-index or truncated; 221 of 232 headerless H.264/HEVC/ProRes payloads recognized; no
  AV1 payload misread as H.264. Known gap: mid-file damage under a healthy index is not seen
  without a full decode. Fixed in round 2 by the data check (§3).
  Flipped bits inside pictures: `salvage` (§4.5).
- Remux of a cut ffmpeg MP4 (B-frames, AAC): every frame left in the index decodes.
- `generic_scan` with an oracle scanner: the rebuilt file decodes every frame.

