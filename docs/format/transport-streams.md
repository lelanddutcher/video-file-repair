# AVCHD and MPEG transport streams

This page says how FootageFix reads and repairs `.MTS` and `.M2TS` (AVCHD camcorders), `.m2t`
(HDV) and `.ts` files. The code is `crates/footagefix-core/src/container/ts.rs`. The format is
public: ISO/IEC 13818-1 (the stream), ETSI TS 102 366 (AC-3), and the AVCHD and Blu-ray uses of
both, which FFmpeg's `mpegts` reader also documents.

## 1. What the file looks like

A transport stream is a row of **packets** of 188 bytes. It has no index at the end. That is why
a cut-off copy is mostly fine and a damaged one can be put right.

| Term | Meaning |
|---|---|
| Sync byte | The first byte of every packet, always `0x47`. |
| PID | The number of the stream a packet belongs to (picture, sound, tables). |
| Continuity counter | Counts 0 to 15 per PID. A jump means that packets are missing. |
| PES packet | A piece of one stream, one picture or some sound frames, spread over many packets. It carries the time stamps. |
| PTS and DTS | When a picture is shown, and when it is decoded. 90 000 ticks a second, 33 bits, so the clock starts again after 26.5 hours. |
| PAT and PMT | Two small tables, repeated all the time. They say which PID holds what. |

AVCHD puts a 4-byte arrival time in front of every packet: 192 bytes. Broadcast recorders may
add 16 bytes of error correction: 204 bytes.

## 2. What can be wrong, and what happens

| Damage | How it is seen | What FootageFix does |
|---|---|---|
| End missing | The last picture is not complete | Leaves out the unfinished picture. |
| Block zeroed or overwritten | No sync bytes where packets should start | Skips to the next five packets in a row. Every stream may have lost data there. |
| Single packets lost | A counter jumps | Leaves out the damaged picture and what builds on it. Other streams are not touched. |
| Packet size changes (188 and 192 mixed) | The next packet is not where it should be | Finds the packet size again at every such place. |
| PAT and PMT missing | None is found | Tells the streams apart by their content. |
| Start of the file damaged | The usual first bytes are gone | Looks for rows of packets behind it. |
| Clock wraps | The time stamps fall by 2^33 | Counts on. |
| Clock jumps, or two recordings in one file | The time stamps move by more than a pause can explain | Plays the parts one after another. |
| Damage inside a packet | Nothing in the file shows it | Decodes the new file, leaves out what does not decode, and writes it again (up to six rounds; files up to 2 GB). |

A picture is left out when a picture it is built on is lost. H.264 numbers its reference
pictures, so FootageFix knows when only a picture that no other one needs is gone, and then goes
on at once. Otherwise it goes on at the next picture that decoding can start at. In the new file
the last good picture holds over the gap and the sound plays on. The report lists each gap with
its place and length.

Some streams do not mark where decoding can start again. FootageFix then uses the next complete
still picture (an I picture) and says in the report that this is a guess.

After a gap, a decoder can take the next pictures for older ones and drop them without a word:
H.264 stores only the low bits of the display position. FootageFix follows the position the way a
decoder does. When it would go wrong, a few more pictures before the gap are left out (at most
16), or the picture goes on a little later.

## 3. What goes into the new file

Nothing is encoded again. The pictures and the sound frames are copied.

| In the recording | In the new file |
|---|---|
| H.264, HEVC | `avc1`, `hvc1`; start codes become lengths |
| MPEG-2 (HDV, broadcast) | In a MOV, with the QuickTime name of the mode (`hdv2`, `xdvc`, …) or `m2v1` |
| AC-3, E-AC-3 | `ac-3`, `ec-3` |
| AAC with ADTS headers | `mp4a`; the headers are dropped |
| MPEG layer I to III | `mp4a` in an MP4, `.mp2` or `.mp3` in a MOV |
| LPCM (Blu-ray and AVCHD) | 16-bit or 24-bit PCM, channels in the usual order |

**MP4 or MOV.** The new file is an MP4 when all its streams are at home there: nearly every
player and editor opens it. It is a MOV when the sound is uncompressed (PCM) or the picture is
MPEG-2. Many players do not play PCM or MPEG-2 in an MP4, and editors expect both in a MOV.

**Sound.** Missing sound becomes silence, so that sound and picture stay together. AAC, AC-3 and
MPEG layers II and III have silent frames that FootageFix writes. E-AC-3 has none here: sound
missing at the start makes the track start late, and sound missing in the middle keeps its last
frame longer.

**Left out.** Subtitles, GPS and other data streams, and sound formats FootageFix cannot write
into MP4 or MOV (DTS, TrueHD). The report names each one.

## 4. The diagnosis

`container::examine` reads the file for at most 8 seconds. When it reads all of it, it counts
every counter jump and every unreadable place. A larger file is judged from the parts it read,
and the notes say so. A file whose packets are all in order is healthy, unless its first second
or its last two do not decode.

Known limit: a few flipped bits in the middle of a large file change no counter, so the file
looks healthy.

## 5. Tests

`crates/footagefix-core/tests/transport_stream.rs` makes five recordings with FFmpeg (H.264 with
AC-3, H.264 with LPCM, H.264 with open groups and AAC, HEVC with AAC, MPEG-2 with MPEG layer II)
and damages each in ten ways. All 50 repairs pass these checks:

- every picture is bit for bit a picture of the original, at its original time;
- the sound equals the original sample by sample wherever it is not silent;
- FFmpeg decodes the new file without an error. One message is allowed after a gap, `mmco: unref
  short failure`: the stream tells the decoder to forget a picture that is already gone;
- sound and picture have the same length within one frame.

A clean cut, a lost table, a mixed packet size or a clock jump costs no picture that is in the
file. One damaged place in a 6-second recording cost 5 % to 25 % of the pictures: the rest of
its group.

`tests/container_noise.rs` damages files at random and checks that nothing panics or hangs.

Pictures coded as separate fields, which many AVCHD camcorders write, cannot be made with FFmpeg.
They were checked by hand with public ITU-T H.264 conformance streams, put into a transport
stream and damaged the same way.

**Not tested yet:** a real broken file from a camcorder. The format is "Lab" in the README until
one is repaired.
