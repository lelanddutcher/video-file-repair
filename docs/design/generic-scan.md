# Generic scan: recovering an MP4/MOV with no index

Status: implemented in `footagefix-core` (`scan` module), Phase 2.2. This document explains what
the scanner does and why. It is written for a reader who knows nothing about the code.

## 1. The problem

An MP4 or MOV file has two parts:

- **`mdat`** ("media data"): the video frames, audio packets and metadata records, written one
  after another while the camera records.
- **`moov`** ("movie"): the index. For every track it lists the codec settings (the *sample
  entry*) and the exact byte offset and size of every sample. Players read only through it.

Most cameras, phones, drones, dashcams and screen recorders write `moov` when recording stops.
When the battery dies, the card is pulled or the app crashes, `moov` is never written. The
`mdat` is usually complete up to the moment of failure, but nothing says where one sample ends
and the next begins. This is the most common kind of broken video by far.

The scanner reads such an `mdat` and finds every sample again. It runs automatically as one
strategy of the repair pipeline; the user only supplies the broken file. The track templates
(the *reference*) come from the user's healthy clip, the recording's own provisional header,
a clip found nearby, the stream's own parameter sets, or a built-in profile
(`pipeline.md` §4.1). A built-in profile carries the start of its clip's sample table, so the
scanner learns the camera's layout from it as from a clip.

What should happen: every sample of every track is found with its exact offset and size, no
byte of one track is given to another, and bytes that belong to no track are reported.

## 2. Inputs and outputs

- **Track templates** (`TrackTemplate`): per track, the handler (`vide`, `soun`, `meta`,
  `tmcd`), the raw sample entry (with `avcC`/`hvcC`/`esds`/...), the timescale, the sample
  duration and, for PCM, the bytes per frame. `templates_from_reference` builds them from a
  healthy clip.
- **Layout model** (`LayoutModel`, optional): learned from the reference's own sample table by
  `learn_layout`/`learn_layout_from`. Section 6.
- **Output** (`ScanOutput`): samples in file order (`track`, `offset`, `size`, `keyframe`,
  `pts_hint`), byte ranges no track claims (`unassigned`) and plain-language notes.
  - For PCM tracks one sample is one *chunk* (a run of PCM frames). A one-hour 48 kHz track has
    172 million frames; listing each would cost gigabytes.
  - `pts_hint` (video only) is the frame's place in display order, from the picture order
    count. Composition offset of frame *i* = `(pts_hint − i + shift) × sample_duration`.

## 3. The scan loop

The scanner walks the `mdat` once, front to back, through an 8 MiB read buffer (`Window`).
At each position it asks, in order:

1. **Does a video frame start here?** If yes, walk the run of frames (section 4).
2. **Does a chunk of another track start here, or a little later?** Candidates come from the
   layout model ("after video comes timecode, 7 700 bytes later") and, without one, from every
   track at distance 0. Each candidate proposes a chunk (section 5). A proposal is accepted
   when its end is confirmed: a frame start follows it, the data ends there, or the chunks
   after it can be explained too (up to 8 chunks ahead).
3. **Otherwise, resynchronize**: search forward byte by byte for the next frame start that
   passes the strict threshold (section 4.3). Between here and there, a chunk of sound that
   confirms itself is still looked for: two AAC frames in a row within 4 KB, or eight in a row
   within 512 KB, each read to its last bit. Pixel phones, for one, put 14 KB of their own
   metadata before each second of sound. The other bytes are reported as unassigned.

Cancellation is checked at every step and inside long searches. Progress is reported at least
every 4 MiB. Nothing is ever written to the source.

## 4. Video

### 4.1 Chains of NAL units

H.264 and HEVC samples in MP4 are sequences of NAL units, each preceded by its length (1, 2
or 4 bytes; the length size comes from `avcC`/`hvcC`). A run of frames written back to back is
a chain: read a length, check the NAL header, jump to the end, repeat. The chain breaks where
the video chunk ends.

### 4.2 What makes a NAL unit valid

A unit is accepted only when all of these hold:

- The length is at least 1 (H.264) or 2 (HEVC) and below a limit. The limit starts at 4× the
  largest frame of the reference (or 64 MiB) and tightens to 4× the largest frame seen once 16
  frames are known. For H.264 it is also at most the raw picture size (1536 bytes per
  macroblock, plus 1 MiB).
- The header is legal: forbidden bit 0; a NAL type that exists (reserved and unspecified types
  are rejected); HEVC layer 0 (layer 1 only when the entry has `lhvC`), temporal id ≥ 1, and
  temporal id 0 for IRAP pictures and parameter sets; H.264 `nal_ref_idc` consistent with the
  type (non-zero for IDR, zero for SEI, AUD, end of sequence/stream, filler). H.264 data
  partitions (types 2–4) only in the Extended profile. HEVC type 62 (Dolby Vision RPU, starting
  `0x19`) only when the entry has `dvcC`/`dvvC`/`dvwC`.
- The unit ends with a non-zero byte, or with at most 7 zero bytes after one (Canon pads its
  units with up to 3). More are allowed when the unit, its length prefix included, fills whole
  blocks: up to 15 zero bytes for blocks of 16 (the encoder of many Android phones, 17 of 98
  public clips; without this rule only one frame in ten was found), up to 31 for blocks of 32
  (Ambarella encoders in Insta360 cameras). 32 or more zero bytes always mean a wrong length that
  ran into padding or empty space.
- The body fits the type:
  - **Slices**: the *complete* slice header parses against the known parameter sets. HEVC:
    `check_slice` up to the byte-alignment bit, with slice address, entry points and slice
    type checked. H.264 (`avc_check`): every field in range (slice type, PPS, frame number,
    IDR rules, reference list modification, weights, reference marking, QP, deblocking) and,
    with CABAC, the alignment one-bits.
  - **AUD**: exact length and bit pattern. **End of sequence/stream**: exact length.
  - **SEI**: the message list fills the payload exactly, no message is empty, then the stop
    byte `0x80` (trailing zero bytes after it are ignored).
  - **Filler**: `0xFF` bytes, then `0x80`.
  - **Parameter sets** (VPS/SPS/PPS): they parse and have a plausible size. When the reference
    supplied parameter sets, an in-band one with the same id must agree with them.

### 4.3 Frame starts and how strongly they are believed

A frame starts with optional prefix units (AUD, SEI, parameter sets) and then the first slice
of a picture (`first_slice_segment_in_pic_flag` / `first_mb_in_slice == 0`). The probe adds up
evidence:

| Evidence | Points |
|---|---|
| Complete strong slice header (HEVC full parse; H.264 CABAC or IDR) | 3 |
| Complete H.264 CAVLC slice header | 2 |
| Partial header (parameter sets incomplete) | 1 |
| A strongly checked prefix unit | +1 |
| Continuity with the last frame (H.264 `frame_num` = last reference or +1; HEVC POC within 16) | +1 |
| Continuity contradicted | −2 (0 after a resync, when frames may be missing) |
| The next unit after the slice is valid | +2 |
| The slice ends exactly at the end of the data | +1 |

A position that comes from structure (the end of a chunk or of an audio frame) needs 3. A
position found by blind byte search needs 4, or 3 when a sample of a known kind (an AAC frame
start, audio-like bytes, a GPMF record) follows the frame.

**Alignment padding.** Some cameras (Canon 1D X II, 5D IV) pad each frame with zero bytes to an
8-byte boundary. Up to 7 zero bytes that end on a multiple of 8, followed by a valid unit, count
as "the next unit is valid", and are left unassigned between frames.

**Stale padding.** Canon pads frames with stale buffer bytes, which can be an exact copy of a
frame's first bytes (length, NAL header, 5-byte slice header). Such a copy parses exactly like
the real frame but its length leads nowhere. So a start whose chain does not continue gives way
to a start up to 16 bytes later whose chain does.

### 4.4 Grouping into frames

A new access unit begins at an AUD, SEI (H.264 SEI; HEVC prefix SEI) or parameter set that
follows a slice, or at a first slice that follows a slice. Suffix SEI, filler and end-of-
sequence units stay with the frame before them. In-band parameter sets are learned (and used to
check the slices that follow), so streams with `avc3`/`hev1` or repeated headers need no
reference for video.

### 4.5 Keyframes and display order

- Keyframes: H.264 IDR; HEVC IDR and BLA. HEVC CRA counts when the reference marks CRA pictures
  as sync samples (learned by `learn_layout_from`). Without a reference: when no IDR or BLA
  picture follows the first frame, every CRA counts, with or without RASL pictures (Apple and
  Nikon encode this way and list each CRA in `stss`; without them a 15-minute iPhone file had
  one keyframe). When IDR pictures recur (Canon, Panasonic), a CRA counts only when no RASL
  picture follows it. `timing::video_timing` applies the same rule to the rebuilt index.
- Display order: the picture order count from the existing slice parsers and POC trackers
  (`codec::hevc::PocTracker`, `codec::avc::PocTracker`). H.264 `pic_order_cnt_type` 1 is not
  supported: then `pts_hint` is empty and a note says so.

### 4.6 How long each frame lasts

A file with no index has lost its sample table, and with it the length of each frame. Phones
and screen recorders do not give every frame the same length: an iPhone lowers its rate in low
light, and a screen recorder writes a frame only when the screen changes. A rebuild that gives
every frame the same length then lets the sound drift from the picture inside the clip, while
the start and the end still agree.

The rebuild (`generic::build_output`) uses each frame's own length when the file still holds
it, and says so in the report (`FixReport::frame_timing`):

1. **Headers the file still holds** (`FrameTiming::Headers`). iPhones write a provisional
   movie header (`hoov`, with the sample tables so far and the fragment defaults in
   `mvex/trex`) and a fragment header (`moof`) every few seconds while they record. A copy
   whose first bytes were wiped can also keep its whole `moov`, which the scan steps over.
   `generic::fragment_durations` looks for these boxes where the scan found no sample. It
   reads a `hoov` or `moov` with `remux::read_tracks` and each `moof` with the `trex` defaults,
   and keys each listed sample by its file offset and size.
2. A frame whose offset and size match a listed sample takes its duration
   (`generic::video_ticks`); a frame not listed takes the clip's frame length. The durations
   are used only when at least half the frames are listed, and when the short frames (the
   10th percentile) are within 0.75 to 1.5 times the clip's frame length. Otherwise the
   headers are in another timescale or another rate. The output keeps the clip's timescale,
   and `stts` lists each frame's length (`TrackPlan::ticks`).
3. **Otherwise** every frame gets the same length. `pipeline/rate.rs` picks the rate, in this
   order of trust:
   - *The sound.* Cameras write sound and picture side by side. The number of frames before each
     piece of sound, against the length of the sound before it, is a line; its slope is the frame
     rate. It needs 4 pieces over 3 s. A clip's or profile's
     rate that lies within the error stays. One that is more than 1 % outside it is replaced by
     the standard rate that fits; so is 30 by 29.97 when the error is under 0.04 % (about two
     minutes of sound). When the camera varies its frame length, no standard rate fits and the
     error is under 2 %, the measured mean is used: it keeps picture and sound together.

     Android phones write a second of each track in turn, in whole frames: 31 frames (1.033 s) and
     47 AAC frames (1.003 s). The picture runs ahead by 3 % until the writer adds one more stretch of
     sound, so a recording of 20 s looks like 30.9 frames per second, on a perfectly straight line.
     Unless the line hits a standard rate, its error therefore includes the smaller of two bounds:
     one stretch of sound over the whole length, or one frame and one AAC frame in each stretch. An
     added stretch bends the line; then the usual slope of a single stretch counts, when three in
     four stretches agree with it.

     A recording of a few seconds has too few pieces for a line. There the number of frames is
     divided by the length of the sound, over the longest part without lost frames; the error is
     one stretch of either. An error above 10 % speaks only against a rate that is 1.5 times off,
     such as 30 for 60, and the rate that is half or double the known one is tried first. A rate
     chosen with more than 2 % error is reported as open.
   - *What the recording says itself*: the rate in ProRes frame headers or in parameter sets
     repeated in the stream. When the clip's own stream states the same rate, the clip's index
     decides (it knows how slow motion was meant to play).
   - *Healthy clips* beside the recording with the same codec and picture size, then the
     built-in profile.

   Two guesses never rest on each other. When neither the frame rate nor the sample rate of AAC
   sound is known, the sound counts only if one pair of standard rates fits (24, 25, 30, 50 or 60
   frames with 48 or 44.1 kHz do not collide). `FixReport::likely_rates` lists each rate that
   something speaks for, with the reason, and the app asks with them.

   *Uneven frames.* When the camera varies its frame length, a steady rate can drift from the
   sound inside the clip. `rate::knots` compares the two along the whole file. If they stay
   within 0.1 s, the steady rate is good enough. If they do not, and the writer mixes sound and
   picture finely (0.1 s or less between two pieces of sound, as ffmpeg and screen recorders do),
   the sound beside each frame gives its time (`FrameTiming::Sound`). Phones write a second of
   sound at a time; on 136 public phone recordings their sound places a frame only to within
   half a second, and a steady rate was closer. There the timing stays open.

   *What stays open is a loss.* When the timing is neither measured nor known, the report lists a
   loss of kind `Timing`, and the app does not say "Fully recovered".

   The report still says the timing is estimated (`FrameTiming::Constant`), and so does the app's inspector. It
   adds that the clip itself varies its frame length when it does (`reference_varies`).

Measured on an iPhone 14 Pro Max copy with no index (7 min 48 s, 14,063 frames): all 14,063
frame lengths and presentation times equal the original's, with no drift. Before this change,
the same file was rebuilt at a constant 29.997 fps. On 172 cut-off lab cases, 14 rebuilds take
their frame lengths from headers, 120 are marked estimated and 22 keep their own index; the
outcome counts and the every-frame, clean-decode and A/V shares did not change. ffmpeg's `null`
muxer reports "non monotonically increasing dts" once on that iPhone file. It reports the same
on the healthy original, whose frames really last 19, 20 or 21 ticks.

With frames of different lengths, a reordered frame's composition offset is the decode time
of the slot it is shown in, minus its own (`writer::composition_ticks`), not a number of frames
times one length; the edit list skips the decode time of the shifted frames.

A remux keeps the file's own sample table (`FrameTiming::OwnIndex`). The Canon engine does
not report a frame timing: Canon cameras record a constant rate.

### 4.7 The end of the data

When the last unit runs past the end, the frame it belongs to is incomplete and dropped. A
long "length" near the end proves nothing by itself (any byte near the end can look like the
start of a long unit), so the data counts as cut inside a frame only when the cut unit's header
checks as the first slice of a frame, or as another slice of the current frame.

### 4.8 Video whose frames delimit themselves: ProRes and AV1

`scan/framed.rs` walks these codecs. The scan loop treats them like the NAL unit walker: the
same frame-start probe, the same score thresholds (3 at a structural position, 4 in a blind
search) and the same "the next frame is valid" bonus (+2, or +1 at the end of the data).

**ProRes** (`apch`, `apcn`, `apcs`, `apco`, `ap4h`, `ap4x`). A sample is one frame. It starts
with its size (4 bytes) and `icpf`, then the frame header and the picture header.

| Check | Points |
|---|---|
| Frame header legal: header size 20–1024 bytes and room for both quantization matrices it declares, version 0 or 1, width and height not zero, chroma format 4:2:2 or 4:4:4, interlace mode 0–2, alpha type 0–2, reserved bits zero; frame size below the limit | 2 |
| Picture header: its size (top 5 bits) at least 8, its data size inside the frame | +1 |
| Picture size equals the frames found so far, or before any, the sample entry's | +1 |

The frame-size limit is not taken from the healthy clip: a 1080p reference capped frames at
4 MiB and lost every frame of a 5K recording. Until 16 frames are seen, the limit is 256 MiB;
after that, four times the largest frame found (at least 4 MiB). A frame of another size than the frames before
it ends the run. The healthy clip may have
another size (a different recording mode): its size only adds a point, it does not decide.
Every ProRes frame is a keyframe. The PCM chunks between frames are found as in section 5.2:
both writer orders (DJI writes video then audio, Apple writes audio first) recover every
sample in the tests.

**AV1** (`av01` with `av1C`). A sample is one temporal unit: OBUs with a header and a LEB128
size (temporal delimiters are removed in MP4). The walker reads a unit OBU by OBU:

- every header is legal (forbidden and reserved bits zero, a type that exists, the size field
  present, extension reserved bits zero), and every size fits;
- a unit starts with a sequence header, metadata, a frame header or a frame OBU;
- a sequence header parses completely and ends with its trailing bits. With `av1C` it must
  equal the configuration OBU (3 points; 2 when it parses but differs). Without `av1C`, the
  first in-band one is learned (3 points);
- a frame or frame header parses up to `order_hint` (`codec/av1.rs`). A header that shows an
  existing frame must end exactly with its trailing bits (3 points: 21 fixed bits). A shown
  frame whose `order_hint` is the next one expected scores 3; other frames score 1. Expected
  hints count shown frames: each shown frame or shown existing frame advances by one;
- tile groups only follow a frame header OBU; padding only when another OBU follows it;
  metadata needs a known type and its trailing bits;
- the unit ends where a shown frame is followed by the next sequence header, metadata or
  frame. A unit without a shown frame is rejected.

A keyframe is a unit with a sequence header and a shown key frame. Display order is decode
order. A unit with a weak score (under 3) continues a run only when another valid unit follows
it.



### 5.1 AAC

MP4 stores AAC as bare `raw_data_block()`s: no ADTS header, nothing marks the boundaries.

**AAC LC with 1024-sample frames** (every camera and phone in the corpus, and the core of
HE-AAC): `scan/aac_frame.rs` reads the frame's whole syntax, from the first element to
`ID_END`: sections, scale factors, pulses, noise shaping and every spectral code word. It
decodes no sound; it counts bits. The end of a frame is then known, not searched. On 196,962
frames of 76 healthy tracks (nine makes, mono and stereo) it reads every frame to exactly the size its
index states. A chunk is a chain of such frames; it ends before a frame that cannot be read
to its end (damaged, or cut by the end of the data). The code tables are the standard's; a test
checks that each is a complete code.

Before this, the end of a frame was searched by its last bits and by what followed. Both occur by
chance inside a frame. With a healthy clip its exact frame sizes hid most of the wrong cuts;
without one, a few frames per file were cut wrong and the decoder reported errors. That was the
whole difference between the two on the iPhone cases whose picture settings were right.

**Other AAC** (Main profile, 960-sample frames, channels defined by a program config element)
still uses the search. The rules below describe it. The scanner recognizes such frames by:

- **Start**: the first syntax element must be the one the channel configuration demands (SCE
  for mono, CPE for stereo, SCE first for 3–8 channels) with instance tag 0; then a valid
  `ics_info()` (reserved bit 0, `max_sfb` within the band count of the sampling rate, no
  predictor in AAC LC); for a CPE with a common window, a legal `ms_mask_present`; then
  `section_data()` whose sections add up exactly to `max_sfb` in every window group with legal
  codebooks. A fill element may come first (ffmpeg writes its name in one every few hundred
  frames); its extension type is checked. Data stream elements first are allowed only when the
  reference's frames start that way.
- **End**: every frame ends with `ID_END` (`111`) and 0–7 zero bits, so the last byte is not
  zero and its lowest set bit closes a run of three ones.
- **Consistency** between neighbouring frames: the same first element; a legal window
  sequence transition; the same `max_sfb` for long windows; a close `global_gain`. A
  candidate boundary is taken at once when the next frame continues the stream this well
  (score ≥ 3); otherwise the first weaker candidate is kept as a fallback.

A chunk is a chain of frames. Its end is where a frame start (checked strictly, section 4.3)
follows, another track's signature starts (section 5.3), or the data ends. A DJI protobuf
record or a box written into the media data (section 5.3) ends a frame at once: no later
boundary is searched, because those bytes are never AAC. If the chain dies (a chance match
led nowhere), the last boundary is re-chosen further on (up to 16 times); when a chain of four
or more frames reached further than every re-chosen one, it is kept (junk after good frames is
a dead end too). A chain of two or more frames that confirm each other is accepted even when
what follows it is unknown. With a layout, a frame start after the layout's usual
audio-to-video gap is only a fallback: the gap's bytes are unknown and can hide the true end.
After junk, the search for an audio chunk stops at the next frame the blind search finds, so a
chain can never start inside a frame. A last frame that ends exactly at the end of the data is
kept only if its size is ordinary for the stream.

Frame sizes from the reference:

- **Constant bit rate.** This needs a reference layout. When the reference's frames vary by
  at most 1/32 of their size, that range is tried first. Otherwise, when the `esds` declares
  equal maximum and average bit rates, the size `avg × 1024 / 8 / rate` (±2 for rounding) is
  tried, but only when the reference's mean frame is within 2 % of it and its frames spread
  by at most 10 % of the mean. The `esds` alone is never trusted: Apple declares a constant
  rate for variable-rate AAC (frames of 6 to 895 bytes), DJI declares one in every mode while
  some modes vary by up to 60 %, and Canon declares 682 bytes while it writes 675 to 676. The
  end at that size is taken when what follows confirms it: another frame, video, a protobuf
  record, another track's start, the reference's gap before video, or a chunk of a track
  without a signature that the layout places there (Canon's 4-byte `tmcd`).
- **Smallest frame.** When even the reference's smallest frame is at least half its mean (a
  rate-controlled encoder that never writes small frames: DJI), no frame shorter than half
  that smallest frame is accepted. This removes chance boundaries early inside a frame.
  Variable-rate encoders (Apple) write tiny frames for silence, so they get no bound.
- **Closest to the mean.** For the same rate-controlled streams, every confirmed end of a frame
  (another frame that continues it, a frame start, a protobuf record, the end of the data) is
  collected, and the one whose frame size is closest to the reference's mean wins. Elsewhere
  the first confirmed end wins.
- **A repeated frame.** A confirmed end that the same bytes follow again (16 bytes or more,
  the whole frame) ends the frame at once, before the rule above. An iPhone starts its sound
  with two identical priming frames of about half the mean (257 + 257 bytes against a mean
  of about 450). "Closest to the mean" made them one 514-byte sample. The decoder made two
  frames from that packet, and `ffmpeg -v error` printed "non monotonically increasing dts
  ... 1024 >= 1024" (test `aac_repeated_frames`).
- **Running median.** For every stream, the median size of the last 64 accepted frames is kept.
  A confirmed end below a quarter of it is held back: the search goes on to twice the median,
  and an end that is also confirmed, at half to twice the median, wins. After a chunk's chain
  is built, a frame over 1.5 times the median is split again together with the frame before
  it: every split at a valid end that a valid, continuing frame start follows is scored by
  the squared log ratio of each size to the median, and a split that costs less than half of
  the found one replaces it. On a 15-minute iPhone 8 file this cut the misplaced boundaries
  from 5 to 2. The 2 left split one frame into two ordinary-sized ones (169 + 138 bytes for
  307); only full parsing can tell those apart.

**One frame per sample, checked by the decoder.** The rules above still leave a sample with
two or more frames now and then. ffmpeg's AAC decoder decodes the first frame of a packet,
then decodes the bytes left over as a packet without a time of its own. Each extra frame is
sound the timestamps do not allow for, so the next packet's time lies before the end of the
sound already decoded. `ffmpeg -v error` prints "non monotonically increasing dts". Cases
seen:

- an iPhone-made clip whose last frame is 4 bytes: the scanner kept it with the 166-byte
  frame before it, because a frame that small does not continue the stream (`1508224 >=
  1508224`);
- a cut-off ProRes clip whose sound chunk ends in six small frames that the scanner took
  for one 422-byte frame (`118371 >= 114275`: five extra frames).

Before the rebuilt file is written, every AAC track goes to ffprobe once as ADTS (each sample
behind a 7-byte ADTS header), and ffprobe lists the frames each sample decodes to. A sample
with `k > 1` frames is split into `k` at valid frame boundaries (a valid end, then a valid
start; sizes closest to the track's median), and the split is kept when each piece decodes to
exactly one frame. Otherwise one silent frame takes the sample's place: the scan counted it
as one frame, so the sound stays in step with the picture, and no timestamp overlaps another.
The report's notes say how many samples were split or silenced. Without ffprobe nothing
changes. Code: `pipeline/aacframes.rs`; test `aac_merged_frames`.

### 5.2 PCM

PCM has no syntax. With a layout, chunk sizes come from the reference (Canon: 96 096 bytes;
R5 Mark II: four mono chunks of 72 072 bytes in a row). A chunk of such a size with a frame right
after it goes before any end found by looking at every byte. Without one:

- the chunk must start with audio-like bytes (section 5.4), searched a few kilobytes ahead
  past vendor headers and timecode counters;
- its end is found by walking 8 KiB blocks until the statistics stop looking like audio, then
  testing every byte around that point for a frame start. The chunk ends at the last whole PCM
  frame before it; any remainder is unassigned;
- inside blocks that still look like audio, a frame start that passes the blind test (score 4),
  eight timecode counters, or a run of at least 64 bytes of `mebx` items also ends the chunk
  (small screen-recording frames and Canon timecode hide in audio-like blocks).

Sixteen-bit sound holds four bytes and a slice header that read as a frame start now and then, with
a length of a megabyte or more that ends at something valid by chance. One such match took 55 of 200
frames. A start whose frame would be more than twice as long as the longest one seen is therefore
the last choice. If one gets through all the same, `drop_impossible_frames` takes a frame that needs
others and is over four times as large as every other one out again, so the report says that the
stretch is lost. Test: `honest_results`.

The scan asks for a chunk end from many nearby starts while it looks ahead, and every walk
crosses the same blocks. The answer for one block (audio-like or not, and where the chunk ends
inside it) and for one byte-by-byte window depends only on the bytes, the block's place and the
samples kept so far. Both are remembered until the next sample is kept. Without this, a 2 MiB
settings probe with four PCM tracks on 4K H.264 took up to 85 s, and 50 built-in profiles made
one Sony file run for over an hour; with it the whole file takes 81 s, with the same output.

Without a layout, a recording with several PCM tracks cannot be split (chunks of two mono
tracks look the same), so no PCM is claimed rather than claiming it wrongly.

A Canon recording with `repi` headers says where each chunk ends and what it holds. There the headers
decide (`Engine::canon_group`): the first `lpcm` group of a row belongs to the first sound track, and
what lies between the groups is never sound. The amount of sound per picture in these groups also
gives the frame rate, even for a clip of one second.

When the settings do not come from a clip, three steps follow the scan:

1. **Whole rows** (`pipeline/pcm_rows.rs`). What lies between two pictures and sounds like one piece is
   one piece, whatever chunk length the profile names. Several mono tracks get equal shares of a row
   when the scan gave them unequal ones. When nothing is known about the camera's chunks, padding of
   up to 512 bytes and the timecode between two paddings are cut off at both ends.
   A first row over four times as long as the others keeps only its end: what lies before is a table
   of the camera.
2. **Byte order** (`pipeline/pcm_order.rs`). Read the right way, neighbouring samples are close to each
   other. When the other order is four times as smooth, the sample entry is changed.
3. **Another kind of sound** (`settings::other_pcm`). The best picture settings can come with AAC while
   the recording holds none. When the bytes left over are clearly 16- or 24-bit stereo, they become the
   sound track. Stereo at 48 kHz is an assumption.

### 5.3 Metadata tracks

| Track | Recognized by |
|---|---|
| `tmcd` | 4-byte big-endian frame counters that count up (within and across chunks), by one or by one every second value (29.97 timecode on 59.94 video); trailing zero entries belong to the run. Without a layout, one counter at the very start of the payload is accepted when what follows is recognized |
| GoPro `gpmd` | GPMF KLV records: `DEVC`, type 0, a valid first child; the length comes from the record |
| GoPro `fdsc` | 16-byte records: `GP`, a type, a zero byte, the size of the next sample. That size is used as an exact hint for the next sample |
| Sony `rtmd` | every sample starts `00 1c 01 00`; size from the layout |
| Apple `mebx` | items (`size`, local key id, value) whose key ids the entry's `keys` box declares; a well-known data type fixes the value size. A sample ends where a key repeats. Key ids restart at 1 in every `mebx` track, so a sample that another `mebx` track reads as at least as long is not claimed (with a layout, unless the tracks' size ranges tell them apart); it is left unassigned rather than given to audio |
| Pixel phones, `mett` (`application/meta`) | two or three records with rising numbers from 1 or 2: the number, the length of the rest, the length of the message, the message. About 200 bytes before each frame. They give their own length, so they are stepped over also when the settings name no such track (`meta::phone_records`; all 3,601 samples checked, from a Pixel 7, 8 Pro, 9a and 10, end exactly there) |
| DJI `djmd`, `dbgi` | protobuf records: a run of length-delimited top-level fields (key byte with wire type 2, field 1–15) whose content parses exactly as protobuf fields. A video length prefix (`00`) or an AAC frame (`00`–`01` mono, `20`–`21` stereo) can never start one. Where a record run ends an AAC frame or stops an AAC search, the check is strict: a complete record, then another record or the end of the bytes read (`meta::dji_records_at`); a record's inner fields look like records too, and a lone match inside AAC bytes is a chance. Both tracks' records are written back to back, so the run is split at a field end whose size fits the layout's range for the track. Without a layout, a lone protobuf track takes the whole run; with two, the run is skipped (left unassigned), never given to audio |
| anything else (Canon `cndm`, ...) | fixed or typical sizes from the layout |

Headers that belong to no track are skipped: Canon `repi` group headers (`repi`, length, `0x83`,
type, fixed size, count), the QuickTime `wide` box, and boxes some writers put inside the media
data:

- `hoov` or `moov` holding an `mvhd`, and `moof` holding an `mfhd`: iPhones write a provisional
  movie header and fragment headers every few seconds so that a cut recording can be
  recovered. The whole box is skipped.
- `free`/`skip`: skipped whole.
- `mdat`: only its 8- or 16-byte header is skipped; its payload is scanned.

Without a layout they are skipped first; with one, only when no predicted chunk explains the
bytes (the layout's gaps already count them). An AAC frame always ends before one.

**Files that start with metadata.** DJI writes its first `djmd` and `dbgi` records and the
timecode sample before the first frame. The diagnosis therefore starts a headerless payload
at the protobuf records when they fill the bytes before the first frame (up to 16 bytes left
for the timecode), not at the frame.

### 5.4 "Looks like audio"

Compressed video and AAC are close to uniformly random bytes. PCM is not: neighbouring samples
of a channel are close (mean step < 0.6 × mean level), or the signal is quiet (more than half
the samples below 1/16 of full scale). Both byte orders and 16/24-bit samples are tried. Loud
noise-like audio can fail; a failure is treated as "unknown", never as proof of video.

### 5.5 AC-3, E-AC-3, Opus and APAC

`scan/audio.rs`:

- **AC-3** (`ac-3`, `dac3`). Each frame starts with `0B 77`; the sample rate code and frame
  size code give its size; `bsid` is at most 8; sample rate and channel mode must match
  `dac3`. The CRC over the frame after the sync word must be zero, so a chain of frames
  confirms itself. One frame is one sample.
- **E-AC-3** (`ec-3`, `dec3`). The same sync word and CRC, an 11-bit frame size, `bsid` 11–16.
  Frames are grouped into samples of six blocks of substream 0 (one, two, three or six frames)
  with the dependent substreams that follow them.
- **Opus** (`Opus`, `dOps`). A packet starts with a TOC byte and carries no length; even a
  decoder needs the length (CELT reads bits from both ends of the packet). Packets are split
  only when every packet of the reference has one size (constant bit rate, `-vbr off`): each
  packet must start with a TOC byte the reference's packets use. Variable-rate Opus chunks are
  recognized (the first two bytes are ones the reference's chunks start with) and left out.
- **APAC** (Apple Positional Audio, iPhone 16 and later). Apple does not publish the format.
  The packets show no sync word or length field (the first two bytes of most packets are
  `4B 18` or `4B 19`, but not of all). Packet boundaries are therefore not recovered: a chunk
  is recognized by the bytes the reference's chunks start with, ends at the next frame or
  another track's signature, and is left out. This keeps its bytes from the AAC search. The
  output has no APAC track; the AAC track (stereo, recorded beside APAC) carries the sound.

`learn_layout_from` reads the first two bytes of the reference's chunks and the first byte of
its samples for Opus and APAC tracks (`TrackLayout::chunk_lead`, `sample_lead`). Without a
layout, Opus and APAC chunks are not claimed.

## 6. The layout model

`learn_layout` reads the reference's sample tables (no media bytes) and records:

- per track: contiguous runs of samples (chunks, merged when adjacent), their most common byte
  sizes and sample counts, the GCD of run sizes, sample size range and mean;
- per pair of tracks: how often one follows the other and the gaps between them (most common
  values and the range). Canon's `repi` headers and per-frame records appear here as fixed gaps.

Two AAC tracks with the same settings (voice and game sound of a screen recorder) look the same in
the data, and the walk gives all their frames to one track. `LayoutModel::turns` reads from the
transitions how the writer alternates: one frame each, a fixed number each, or one turn of each per
stretch of sound. `share_among_twins` then deals the frames out in that order. When a turn is one
frame longer than the other and the stretch does not say which, one frame can land in the wrong
track. A writer without a steady order, or no layout, leaves them together. Test: `honest_results`.

`learn_layout_from` also reads a few media bytes of the reference: whether HEVC CRA pictures
are marked as sync samples, whether AAC frames start with data stream elements, and where the
first chunk sits relative to the `mdat` payload start.

## 7. Robustness

- No panics on any input: a randomized test mutates synthetic streams and sample entries
  (bit flips, cuts, duplicated blocks, inserted zeros and junk) and checks that samples stay
  in range, in order and non-overlapping (`scan::tests::survives_mutated_streams`; 5 000
  iterations clean in a debug build).
- Every length read from the file is bounded before use; sample and unassigned lists are
  capped; the read buffer has a fixed size.
- I/O errors are returned, not hidden. Failing cards are handled by wrapping the source in
  `read_at::Tolerant` (bad blocks read as zeros), as the Canon path does.

- After a blanked start the first readable frame is searched in the 32 MB behind the zeros. When
  there is none but Canon's `repi` groups are, the file is treated as a Canon recording.
- A Canon MP4 without its index goes to the Canon engine first, because `repi` is exact. The scan
  runs only when that engine has no settings for the camera mode and the person chose no clip.

## 8. Results

### Synthetic ffmpeg fixtures (`tests/generic_scan_fixtures.rs`)

Nine fixtures (20 s each; reference = a separate 6 s clip with the same settings), each with
`moov` removed and also cut at 73 %. "layout" uses the reference's layout; "templates" only
its sample entries.

| Fixture | layout: video / audio exact | templates: video / audio exact |
|---|---|---|
| H.264 B-frames + AAC (MP4) | 100 % / 100 % | 100 % / 100 % |
| H.264 no B + AAC (MOV) | 100 % / 100 % | 100 % / 100 % |
| H.264 baseline (CAVLC) + mono AAC | 100 % / 100 % | 100 % / 100 % |
| HEVC B-frames + AAC | 100 % / 100 % | 100 % / 100 % (CRA keyframe flags differ) |
| HEVC no B + AAC | 100 % / 100 % | 100 % / 100 % |
| H.264 + PCM s16le (MOV) | 100 % / 100 % | 100 % / 100 % |
| H.264 + PCM s24le (MOV) | 100 % / 100 % | 100 % / ≥ 99.99 % |
| HEVC 10-bit 4:2:2 + PCM s24le | 100 % / 100 % | 100 % / 100 % (CRA keyframe flags differ) |
| H.264 in-band SPS/PPS, no `avcC` + AAC | 100 % / 100 % | 100 % / 100 % |

No byte was given to the wrong track in any run.

### Canon corpus (`tests/generic_scan_corpus.rs`)

Each `.DAT` scanned as an unindexed `mdat`, **without** `repi`, and compared with the samples
the `repi` walk finds (36 files, first 1.5 GB of each). "User" = a healthy clip from the same
camera gives a layout; "Profile" = only the built-in profile's sample entries.

| Family | Reference | Files | Video exact | Audio exact | Misassigned |
|---|---|---|---|---|---|
| A (R3) | User | 9 | 100 % | — | 0 |
| A | Profile | 1 | 100 % | — | 0 |
| B | Profile | 11 | 97.0 % | 98.3 % | 22 video samples |
| C (R5 II) | User | 11 | 100 % | 100 % (4 PCM tracks, tmcd, cndm 100 %) | 0 |
| C | Profile | 4 | 100 % | 0 % (several PCM tracks: none claimed) | 1 video sample |

The `repi` walk remains the repair path for these files; the scan is the fallback when the
`repi` headers are damaged.

### General corpus (`tests/generic_scan_general.rs`)

Templates come from each original's sample entries; "self-layout" learns the layout from the
same clip's truth (optimistic). Mean per-file exact rate, and misassigned samples summed. The
last full run reached Apple and Canon only (it stopped at the 2-hour limit); GoPro numbers are
from targeted runs of the same code.

| Make | Variant | Mode | Video | Audio | Misassigned audio |
|---|---|---|---|---|---|
| Apple (31 clips) | no `moov` | templates | 100 % | 99.4 % | 2 (iPhone 18: AAC frames that take `apac` bytes) |
| Apple | cut at 37 % | templates | 100 % | 99.4 % | 1 |
| Apple | zeroed middle | templates | 99.2 % | 98.5 % | 2 |
| Canon MOV/MP4 (14–17) | no `moov` | templates | 86.5 % | 66.0 % | 119 |
| Canon | no `moov` | self-layout | 100 % | 97.8 % | 1 |
| GoPro HERO6 + others (12) | no `moov` | templates | 100 % | 97–100 % | 0 |
| GoPro | no `moov` | self-layout | 100 % | 99–100 % | 0 |

Before and after the scan-accuracy fixes (no `moov`, 143 clips, same code otherwise; exact
samples / misassigned samples):

| Make, track | Mode | Before | After |
|---|---|---|---|
| Insta360 video | templates | 0.8 % | 100 % |
| Insta360 AAC | templates | 0.1 % | 100 % |
| DJI video (Osmo, drones) | templates | 77.8 % | 94.6 % |
| DJI AAC (Osmo Pocket 3, 9 clips) | templates | 25.5 % / 10,786 | 99.94 % / 0 |
| DJI AAC | self-layout | 53.9 % / 798 | 99.95 % / 1 |
| DJI `djmd`/`dbgi` | self-layout | 29.9 % / 8,971 | 99.7 % / 11 |
| Apple, Canon, GoPro, others | all | unchanged in total | unchanged in total |

Nine single tracks lose 0.5–1.7 % in self-layout mode (Canon R6 II 23.976p AAC 99.95 → 98.2 %,
DJI drone `djmd`/`dbgi` 100 → 98.6 %, two GoPro clips, two Canon clips); 120 tracks gain.

Apple `mebx` and GoPro `fdsc`/`tmcd` are mostly left unassigned in templates mode by design
(section 5.3). Canon DSLR MOVs (5D III, 6D, 70D) are 100 % on every track in both modes; the
Canon misassignments come from MP4 bodies with `repi` groups and from the 1D X II / 5D IV.

## 9. Known limits

- Codecs: H.264, HEVC, ProRes and AV1 video; AAC (LC; HE-AAC frames are found by their core
  syntax), PCM, AC-3, E-AC-3 and constant-rate Opus audio, and the metadata kinds above. VP9
  and MJPEG are not scanned. Variable-rate Opus and APAC chunks are recognized and left out
  (section 5.5).
- AV1: an OBU without a size field (allowed for the last OBU of a sample) ends the walk; such
  streams are not followed. A frame OBU followed by more tile groups (a frame split into
  several tile groups) is not followed either. Spatial layers (several shown frames in one
  unit) are not supported.
- H.264 interlaced streams that store each field as its own access unit, FMO (slice groups),
  and `pic_order_cnt_type` 1 get weaker checks or no display order.
- Without a layout: PCM chunk starts can include a short vendor header (Canon: 20 bytes);
  recordings with several PCM tracks give no PCM; metadata with variable sizes and no
  signature is not found.
- Fragmented MP4 (`moof`) is a different repair (`mp4/fragment.rs`, through `remux`); the
  scanner skips `moof` boxes it meets in the data. The rebuild reads them only for frame
  lengths (section 4.6).
- Frame lengths survive only in headers inside the media data (iPhone). Other phones, screen
  recorders and Macs keep none in the data, so their rebuilds use a constant rate (the mean the
  sound shows) and are marked as estimated. Inside the clip the sound can still drift a little.
- Audio codecs with no known structure (ALAC, MP3 in MP4, ...) are not scanned; their bytes
  can end up next to AAC chunks.
- Canon family B without a layout: stale buffer copies of a frame start, a few KiB before the
  real one, still win sometimes (22 misassigned video samples over 11 files).
- Canon MP4 bodies with `repi` groups in templates mode: AAC and `cndm` are partly
  misassigned; use the `repi` walk for them.
- `mebx` tracks that share key ids cannot be told apart without a layout; their samples are
  left unassigned. The same holds for DJI's two protobuf tracks (`djmd`, `dbgi`).
- **One video track.** The scanner follows one video track. A recording whose reference has
  two video tracks in one index (one per lens or angle) gets only the first; the frames of
  the others stay unassigned, the report says so, and the scorer's coverage term
  (`pipeline.md` §5) lowers the score. Telling two streams with the same parameter sets apart
  needs the reference's chunk order and a real broken sample to test it on; the corpus has
  none. Insta360 X-series cameras do not need it: they write each lens to its own file
  (`_00_` and `_10_`), each with one video track, and each file is repaired with a healthy
  clip of the same lens.
- `Reference::open` (outside this module) reports 16 bits for `in24` QuickTime v1 entries; the
  scan reads the entry itself for PCM frame size, and the general test takes templates from the
  truth.
- **Reference clips.** `Reference::open` reads ProRes and AV1 clips, and fragmented clips (their
  `moov` lists no samples; the sample durations come from `trex` or the first `moof`). MXF and
  MPEG-TS clips are refused with a message that names the format. When the clip's video is a
  codec the scanner cannot follow yet (VP9, MJPEG, ...), `generic_scan` fails with a message
  that names the codec ("The video is VP9. Rebuilding a file without an index works for H.264,
  HEVC, Apple ProRes and AV1 video so far ..."), not with "the healthy clip can't be read".
- A layout learned from the same clip that is being repaired is optimistic; the general-corpus
  report marks such runs `self-layout`.
