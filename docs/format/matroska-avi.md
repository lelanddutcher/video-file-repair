# MKV, WebM and AVI

This page says how FootageFix reads and repairs `.mkv` (OBS and other screen recorders), `.webm`
(web browsers) and `.avi` (older cameras, dash cameras, capture cards). The code is in
`crates/footagefix-core/src/container/`: `mkv.rs`, `avi.rs`, and `codecs.rs` for what both hold.
The formats are public: RFC 8794 (EBML) and RFC 9559 (Matroska), Microsoft's AVI RIFF reference
and the OpenDML extension.

## 1. What the files look like

**Matroska and WebM.** The file is a tree of **elements**: an id, a length, a value.

| Element | Meaning |
|---|---|
| Info, Tracks | At the start: how time is counted, and the decoder settings of every stream. |
| Cluster | A few seconds of the recording, with a start time. |
| Block | One picture or a few sound frames, with its time counted from its cluster. |
| Cues | The seek table. Written when the recording stops, with the total length. |

A program that crashes leaves out the length and the cues, and the last block is cut. Many
players play such a file, but they cannot jump in it, and many editors refuse it. Web browsers never
write the length or the cues.

**AVI.** The file is a row of **chunks**: a code, a length, data. The header names the streams.
`00dc` is a picture, `01wb` sound. The index (`idx1`, or `ix00` in files over 1 GB) and the
lengths are written when the recording stops. Chunks have no times: a picture's time is its place
in the row.

## 2. What can be wrong, and what happens

| Damage | What FootageFix does |
|---|---|
| Never finished: no length, no seek table or index | Reads every block or chunk, leaves out the cut one at the end, and writes an MP4 or MOV with an index. |
| End missing | The same. |
| Index or seek table damaged | The same; nothing is lost. |
| Data overwritten or missing | Looks for the next cluster, or for a row of blocks or chunks that fit together. Leaves out the damaged pictures and what builds on them. |
| Start of a cluster lost (MKV) | Its blocks do not know their time. They are placed so that their last sound block ends where the next cluster's first one starts. When bytes are gone, the cluster no longer ends where it says; a block that steps back in time then belongs to the next one. |
| Chunks lost (AVI) | The index tells how many: the lengths of the next chunks are looked up in it. |
| Chunks lost and no index (AVI) | The lost time is estimated from the number of lost bytes. The report says that this is a guess. |
| First bytes damaged | Finds the stream descriptions behind them. |
| Two recordings in one file (MKV) | Plays them one after another. |

### When the start is gone

The stream descriptions stand only at the start. When it is empty or overwritten, nothing at the start says
what the file is. FootageFix then looks for what the format repeats all through the file: a cluster with its
time and a row of blocks (the first 64 MiB are searched), or a row of AVI chunks, whose index at the end
must agree with them when it is there. A few letters by chance are not enough, and neither are rows
without a picture in them.

The packets say which stream they belong to, and most of them say what they are (`lost.rs`):

| Stream | Without a healthy file |
|---|---|
| AV1, VP9, VP8, Motion JPEG, ProRes, DNxHD, DNxHR, DV | Named by the pictures themselves |
| MPEG-4, MPEG-2, H.264, HEVC | When the settings are repeated in the pictures. That is usual in AVI. Most programs that write MKV store the settings of H.264, HEVC and MPEG-4 only at the start |
| AC-3, E-AC-3, MP3, FLAC, Opus | Named by the frames |
| AAC with one or two channels, 16-bit PCM | Worked out from the shape of the frames and the time from one to the next, or from the bytes for each picture (AVI) |
| Vorbis, ADPCM, and anything else | Left out, and named in the report |

At least half of a stream's keyframes must agree: plain sound looks like a picture now and then. The
first keyframe can be many seconds away; up to 60,000 packets are looked at for it. Sound counts as PCM
only when its samples follow each other as sound does: packed sound read as PCM is loud noise.

When the picture settings are nowhere in the file, a healthy file from the same program, recorded with the
same settings, gives them. FootageFix looks for one beside the damaged file, or takes the one it is given.
Its streams are used only as far as the packets agree with them. Without one, FootageFix says what it needs
and writes nothing. An AVI file does not repeat its frame rate: it comes from the healthy file or
from the length of the sound, and the report says when it is a guess.

A picture is left out when a picture it is built on is lost, as for
[transport streams](transport-streams.md). VP8, VP9 and AV1 do not say which pictures others
need, so the repair goes on at the next keyframe. Browser recordings often have few keyframes:
damage in the middle can cost a long stretch.

## 3. What goes into the new file

Nothing is encoded again.

| In the recording | In the new file |
|---|---|
| H.264, HEVC, AV1, VP9, VP8, MPEG-4 (DivX, Xvid) | MP4 |
| MPEG-2, Motion JPEG, ProRes, DNxHD, DNxHR, DV | MOV |
| AAC, Opus, FLAC, Vorbis, Apple Lossless, AC-3, E-AC-3, MP3, MP2 | The same, in either |
| PCM | MOV, whatever the picture is |

**Why these.** H.264, HEVC and AV1 with AAC are at home in an MP4. The formats in the second row
and PCM are at home in a MOV, and editors expect them there. AV1, VP9, VP8, MPEG-4 and Vorbis are
allowed in an MP4, but not every player reads them; the report says so and names VLC.

**Small changes to the wrapping.**

- DivX files may put two pictures into one chunk, followed by an empty one. The new file has one
  picture in each sample.
- Motion JPEG in AVI often leaves out the usual Huffman tables. They are put back in front of the
  picture data.

**Sound.** Missing sound becomes silence for AAC, Opus (one or two channels), AC-3, MP2, MP3 and
PCM. For FLAC, Vorbis, Apple Lossless and E-AC-3 the last frame before the gap lasts longer.

**Left out, and named in the report:** DTS, TrueHD, WavPack and other sound that has no place in an
MP4, subtitles and attachments, a second picture stream. FFV1, HuffYUV, uncompressed and other
rare picture formats cannot be written yet: FootageFix says which format it found.

## 4. Tests

`tests/matroska.rs` makes nine recordings with FFmpeg (H.264, HEVC and AV1 as OBS writes them, VP9
and VP8 as browsers do, MPEG-4, MPEG-2, ProRes, Motion JPEG; with AAC, Opus, Vorbis, MP3, AC-3, PCM
and FLAC) and damages each in nine ways: never finished, cut off, seek table lost, zeroed,
overwritten, bytes lost, a cluster's start lost, first bytes lost, two recordings in one file.
81 of 81 repairs pass.

`tests/avi.rs` makes five (DivX with MP3 and with AC-3, Motion JPEG, H.264 and DV with PCM) and
damages each in eight ways: never finished, cut off, index lost, zeroed, overwritten, bytes lost,
overwritten with the index lost, first bytes lost. 40 of 40 repairs pass.

The checks are the ones in [transport-streams.md](transport-streams.md#5-tests), with two
differences. MKV counts in milliseconds, so its sound may be 1.25 ms off its place. After damage in
an AVI without an index the places in time are a guess, so only the pictures, the clean decode and
the equal lengths are checked there.

A finished file, a lost index and lost first bytes cost no picture. One damaged place in a
6-second recording cost 0 % to 20 % of the pictures, two places up to 23 %.

`tests/container_noise.rs` damages files at random and checks that nothing panics or hangs.

`tests/lost_start.rs` removes the first 64 KiB of MKV, WebM, AVI, MP4 and MOV recordings, once with zeros and once with
other data, and checks that noise and archives that hold a recording are not taken for one. When only the
description is gone and the first picture is there, nothing counts as lost.

Known limits: no real broken camera or OBS file was tested yet. Damage inside a block that leaves
its structure whole is only found by the test decode, which runs for files up to 2 GB.
