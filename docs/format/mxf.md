# MXF

This page says how FootageFix reads and repairs MXF recordings: Sony XDCAM and XAVC, Canon
XF-AVC, Panasonic P2, Avid media and ProRes recorders. The code is
`crates/footagefix-core/src/container/mxf.rs`. The format is public: SMPTE ST 377-1 (the file),
ST 379 (the generic container), ST 378 (OP1a), ST 390 (OPAtom) and ST 326 (the system item).

## 1. What the file looks like

An MXF file is a row of **units**. Each unit has a 16-byte key that starts with `06 0e 2b 34`, a
length, and a value.

| Term | Meaning |
|---|---|
| Partition pack | Starts a part of the file. The *header* partition holds the description, *body* partitions hold pictures and sound, the *footer* partition holds the index and is written last. |
| Open, closed | A header is open while the camera records. Its lengths are not known yet. The camera closes it at the end. |
| Metadata set | A list of properties: frame rate, picture coding, sound format, start timecode. |
| Essence | The pictures and the sound. |
| Content package | Everything for one frame: a system item, one picture, the sound of that frame. |
| System item | A small unit at the start of a package. It holds a frame counter and the timecode. |
| Frame-wrapped (OP1a) | One content package per frame. Most cameras write this. |
| Clip-wrapped (OPAtom) | One unit holds a whole stream. Panasonic P2 and Avid write this. Picture and sound are in separate files. |

When a camera loses power, the file has an open header, no index and no footer. The pictures and
the sound are there, each in its own unit. Many editors do not open such a file.

## 2. What can be wrong, and what happens

| Damage | How it is seen | What FootageFix does |
|---|---|---|
| Recording never finished | Header open, no footer | Reads everything and writes a complete file. |
| End missing | No footer, but the header is closed; or the last unit is not complete | Leaves out the unfinished picture. A closed header says how long the recording was, so the report says how much is missing. |
| Index missing or damaged | The partitions promise an index, but there is none | Does not need it. The new file gets its own index. |
| Header damaged | No metadata sets | Recognises the streams by their content. Works out the frame rate and the sound format from the sizes, and says that this is a guess. |
| Block zeroed or overwritten | No key where a unit should start | Searches for the next key. The frame counter says how many frames are gone. Without a counter, the usual size of a package tells it. |
| Bytes missing | A key comes too early | Leaves out the damaged picture. The counter puts what follows in its place. |
| Zeros inside a picture | A run of zeros that the picture format does not allow | Leaves out the picture. |
| Other damage inside a picture | Only a decoder sees it | Decodes the new file, leaves out what does not decode, and writes it again (files up to 2 GB). |

In a clip-wrapped file there are no keys between the pictures. DNxHD and AVC-Intra pictures all
have the same size there, so each has a known place. ProRes and DV pictures say their own size.

## 3. Pictures and sound

What a stream is comes from its own bytes. The metadata is used for the frame rate, the sound
format, the kind of ProRes and the start timecode.

| In the recording | In the new MOV |
|---|---|
| MPEG-2 4:2:2 and 4:2:0 (XDCAM, XF, IMX) | `xd5*`, `xdv*`, `hdv*`, or `m2v1` |
| H.264 (XAVC, XF-AVC, AVC-Intra), HEVC | `avc1`, `hvc1` |
| DNxHD, DNxHR | `AVdn`, `AVdh` |
| ProRes | `apco`, `apcs`, `apcn`, `apch`, `ap4h`, `ap4x` |
| DV, DVCPRO, DVCPRO HD | `dvcp`, `dv5p`, `dvh5` and the like |
| PCM sound, one stream per channel or more | PCM, the same bytes, the same number of tracks |
| Sound in 32-bit words (XDCAM IMX) | 24-bit PCM with the channels in use |
| Start timecode | A timecode track |

**Why a MOV.** Editing formats and PCM sound belong in a MOV. Editors read them there, and most
players do not play them in an MP4.

**AVC-Intra without settings.** Panasonic P2 leaves the H.264 decoder settings out of the stream,
because the class and the picture size fix them. FootageFix adds them (`container/avci.rs`). The
sets were made with x264's `avcintra-class` option. Where the last slice of a picture starts
tells the size and whether the picture is interlaced.

**Order.** MXF often gives no display times. Pictures are stored in decoding order, and the
stream's own position numbers give the display order.

**Left out.** Captions and other data streams, compressed sound, JPEG 2000 and camera RAW
pictures. The report says so. A file that holds only sound is not repaired: FootageFix needs
a picture. On a P2 card the picture is in the `VIDEO` folder.

## 4. The diagnosis

`container::examine` reads the keys of the whole file and looks inside the pictures for blocks
of zeros, for at most 8 seconds. The notes say so when it did not reach everything.

A closed file with a complete footer is healthy. An open header is allowed when the footer
repeats the metadata, so it is no damage alone.

## 5. Tests

`crates/footagefix-core/tests/mxf.rs` makes 11 recordings with FFmpeg: MPEG-2 4:2:2 long GOP,
H.264 4:2:2 long GOP, AVC-Intra 100, AVC-Intra 100 interlaced and 50 without settings, DNxHD,
DNxHR and ProRes (all OP1a), DNxHD and AVC-Intra as OPAtom, and XDCAM IMX. Each is damaged in
eight or nine ways: never finished, never finished and cut, cut, zeroed, overwritten with noise,
header lost, index lost, bytes lost, whole packages lost. All 96 repairs pass these checks:

- every picture is bit for bit a picture of the original, at its original time;
- the sound equals the original sample by sample wherever it is not silent;
- FFmpeg decodes the new file without an error;
- sound and picture have the same length within one frame.

A recording that was never finished, or that lost its header or its index, gives back every
picture. One damaged place costs 2 % to 15 % of the pictures of these short clips.

Outside the repo, the same damage was tried on four short public files from FFmpeg's test suite
(`fate-suite/mxf`), written by Sony, Avid, Omneon and Apple ProRes software. Every recovered
picture was identical and nearly all were in their place. In a five-frame ProRes file without a
frame counter, some pictures were one frame off after the damage.

**Not tested yet:** a real broken file from a camera. MXF is "Lab" in the README until one is
repaired.
