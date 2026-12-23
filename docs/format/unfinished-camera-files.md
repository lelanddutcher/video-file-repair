# Unfinished recordings: Sony `.RSV`, Panasonic `.MDT`, Blackmagic `.braw`

Some cameras leave a working copy with its own name when a recording stops too early. This page
says what is publicly known about three of them, what FootageFix does with each today, and
exactly which samples are missing. The research is from December 2026. The code is
`crates/footagefix-core/src/diagnose/unfinished.rs` (recognizing them) and
`crates/footagefix-core/src/scan/rsv.rs` (Sony).

We have no real file of any of the three. What is written here comes from the sources named in
each section. We read their descriptions, not their program code: some of the tools are under the
GPL, and FootageFix is under the MIT license.

| File | Recognized by | Today |
|---|---|---|
| Sony `.RSV` | Content | Repaired with a healthy clip, tested only on files we built from the description |
| Panasonic `.MDT` | Extension, with H.264 or HEVC pictures inside | Repaired with a healthy clip like any MP4 or MOV without an index; no test on a real one |
| Blackmagic `.braw` without an index | Content | Recognized and explained, not repaired |

First advice for all three: put the card back into the camera with a full battery. Many models
offer to finish the recording themselves. Make a copy of the card before that.

## 1. Sony `.RSV`

### What is known

The most complete description is
[RSV_FILE_FORMAT.md](https://github.com/macmixing/repair-rsv/blob/main/source/untrunc-rsv/RSV_FILE_FORMAT.md)
in the project *repair-rsv*. Its authors worked it out from files of the FX3, FX30 and A7S III. A
[second project](https://github.com/RahymCharyyev/video-rescue) says the same of the FX3, FX30 and
A7 IV: the data is laid out in blocks from the first byte.

- There is no `ftyp`, no `mdat` header and no index.
- The file is a row of **blocks**, one for each group of pictures. A block holds, in this order:
  1. camera data (`rtmd`), as many packets as pictures, all of one size (11 264, 19 456 or
     29 696 bytes were seen);
  2. the pictures: H.264 or HEVC, each unit with a 4-byte length, each picture starting with an
     access unit delimiter;
  3. uncompressed sound for the same time; several tracks stand one after the other.
- A packet starts with `00 1c 01 00`, four bytes that vary, and `f0 01 00 10`.
- 12, 24 and 48 pictures in a block were seen.

### What FootageFix does

It recognizes the file by its first packets, whatever its name is. With a healthy clip it follows
the blocks. Every length must lead exactly to the next unit, and the sound must have the length
that its pictures need. A block that does not fit is left out up to the damage, and the report says
how many pictures are gone. A cut-off last block keeps its whole pictures only when its sound was
reached. The camera data is kept when the healthy clip has a track for it.

`tests/sony_rsv.rs` builds files in this layout from FFmpeg recordings (H.264 with stereo sound,
H.264 with two mono tracks of 24 bits, HEVC at 50 pictures a second) and damages each in seven
ways. 21 of 21 repairs give pictures identical to the original.

### What is not known

- Whether older bodies (A7 III, A6000 series), XAVC S-I (all pictures alone), 4:2:2 10-bit and
  120 pictures a second use the same layout. A `.RSV` that does not start with a packet is
  treated like media data without a header.
- What the four varying bytes of a packet head mean.
- Whether the empty end that some cameras reserve is part of the file.
- The professional line (FX6, FX9, VENICE): it records MXF, so
  [mxf.md](mxf.md) may apply.

### Samples needed

1. An `.RSV` from an FX3, FX30, A7S III or A7 IV, and a healthy clip with the same settings: one
   with H.264 and one with HEVC. This is the check of everything above.
2. The same from an older body (A7 III, A6400, RX100 series, ZV-1).
3. One in XAVC S-I or with four sound channels.

A few hundred megabytes from the start of the file, its last 100 MB and its exact size are enough
when the whole file is too large.

## 2. Panasonic `.MDT`

### What is known

- Panasonic offers a
  [LUMIX Repair Tool](https://av.jpn.support.panasonic.com/support/global/cs/soft/lumix_repair_tool/index.html)
  for Windows. It covers the S1, S5 and S9 series, `.mdt` files of MOV and MP4 recordings with LPCM
  sound, and it needs a healthy clip of about one second. It does not repair AAC sound or AVCHD.
- [lumix-mdt-repair](https://github.com/sckasturi/lumix-mdt-repair) (MIT license) describes the
  files of the GH5, GH5S, G9 and S series: the file is the media data of an MP4 without the index.
  The first 16 bytes are the unfinished header of the media data box. Pictures are H.264 with
  lengths, each starting with an access unit delimiter; the sound is AAC.

### What FootageFix does

This is the usual case of an MP4 or MOV without an index, so the same repair is used
(`generic_scan`, [generic-scan.md](../design/generic-scan.md)). Files we built that way (an open
media data box, with and without `ftyp`, H.264 with PCM sound) come back complete. FootageFix names
the file as a Panasonic one and asks for a healthy clip.

### Samples needed

1. An `.MDT` from any LUMIX with a healthy clip of the same settings: one MP4 with AAC, one MOV
   with LPCM.
2. One in 10-bit 4:2:2 or All-Intra, and one in ProRes (S5 II X, GH6, GH7).

## 3. Blackmagic `.braw`

### What is known

Blackmagic does not publish the format. Two repair services describe parts of it:
[Aeroquartet](https://aeroquartet.com/treasured/blackmagic-raw.en.html) and
[FixMyVideos](https://fixmyvideos.com/recover/braw).

- The file is a QuickTime file: one `mdat` with the pictures, the sound (24-bit PCM, a piece each
  second) and, on newer cameras, motion data. The index (`moov`) is written when the recording
  stops.
- A picture starts with a 4-byte length and `bmdf`: a box of settings, 256 bytes in the example.
  Then come `braw`, a 4-byte length, the number of columns and rows, and the picture size.
- Codes for the kinds of compression are `brxq`, `brhq`, `brst`, `brlt` and others. Neither page
  says for sure which is which.
- Color science, gamma, the crop and the kind of compression stand only in the index. The second
  service takes them from a healthy clip of the same camera and mode.

FFmpeg does not decode it. Blackmagic's free SDK does, but its license is not one we can ship with
an MIT program without a check.

### What FootageFix does

It recognizes the pictures by `bmdf` and `braw`, says that the recording is unfinished and that it
cannot repair it, and asks for a sample.

### Why there is no repair yet

A repair could follow the lengths and take the index from a healthy clip. But we could not test the
result: no free decoder reads it, no test file can be made without a camera, and the length of a
picture with its settings, the place of the motion data and the order of the sound are only
described in words. A repair that we cannot check would be a guess.

### Samples needed

1. Two healthy clips of 2 to 5 seconds with sound from one camera, with the same settings. With
   those we can remove the index of one and compare the rebuilt index with the camera's.
2. A clip cut off by a power loss or a pulled card, with a healthy clip of the same settings.
3. One of each for the Pocket Cinema Camera, the URSA and the PYXIS, because the newer cameras add
   motion data.
4. Somebody who opens the result in DaVinci Resolve or Blackmagic RAW Player.

## How to send samples

See [Broken video samples we need](https://lelanddutcher.github.io/video-file-repair/samples-needed/).
Never attach a video to a public issue.
