# Card carving: recovering recordings the file system lost

Status: two searches run in one reading of the card.

- **Canon `.DAT`** (crate `canon-dat`, module `carve`): sections 1 to 8. Tested on synthetic exFAT and
  FAT32 card images with corpus `.DAT` files (2026-11-26).
- **MP4, MOV and Sony `.RSV` of every other camera** (`footagefix-core`, module `card`; after version
  0.3.1): section 9. **Lab** only: tested on card images that we built, with recordings made by ffmpeg.
  We have no image of a real camera's card yet.

## 1. The problem

A Canon camera writes an interrupted recording into a `.DAT` file (see
[canon-dat-format.md](canon-dat-format.md)). Sometimes the file system does not show that data:

- The `.DAT` entry exists but has **0 bytes**. The camera allocated and wrote clusters but never
  updated the directory entry.
- The entry is **missing**. On FAT32 cards an interrupted recording can leave no entry at all
  (horshack, EOSHD thread).
- The entry was **deleted** (by the user, a computer, or a camera "format" that only rewrote the
  file tables).

In all three cases the recording's bytes are usually still on the card. `footagefix repair` cannot
help, because it needs a file. `footagefix scan` reads the whole card and finds the recordings by
their content.

## 2. Safe usage

The scanner only reads. It opens the image or device read-only and never writes to it. Even so,
**image the card first** and scan the image:

1. Stop using the card. Do not record, format or "repair" it in the camera or the computer.
2. Make a raw image.
   - macOS Disk Utility: select the card device (not the volume), *File > New Image > Image
     from "…"*, format **DVD/CD master** (raw `.cdr`) or **read/write** (raw `.dmg`).
     Compressed images do not work.
   - macOS command line: `diskutil list` to find the card (for example `disk4`), then
     `diskutil unmountDisk disk4` and `sudo dd if=/dev/rdisk4 of=card.img bs=4m status=progress`.
   - Linux: `sudo dd if=/dev/sdX of=card.img bs=4M status=progress conv=noerror,sync`. For a
     failing card use `ddrescue`.
   - Windows: a raw imaging tool (for example the `dd` in Git Bash, or HDD Raw Copy). Raw
     device paths are `\\.\PhysicalDriveN`.
3. `footagefix scan card.img` to see what is there. Add `-o <folder>` to save, `--repair` to repair.

Scanning the device directly (`/dev/rdisk4`, `/dev/sdX`, `\\.\PhysicalDriveN`) also works and
needs administrator rights. It is read-only, but an image protects against a card that dies
during a second read.

The desktop app has no screen for this search yet. `footagefix fix card.img` finds and repairs in one step.

```text
footagefix scan card.img                       # report only
footagefix scan card.img -o recovered          # save each recording under its card name or as recovered_<offset>
footagefix scan card.img -o recovered --repair # also write the repaired .MP4 next to each one
           [--reference clip.MP4] [--clips] [--fragments] [--no-stitch] [--json]
```

- `--repair` uses finished clips found on the same card as references (same brand, nearest on
  the card first, up to 3, copied to `<folder>/clips/`), then the built-in profiles.
- `--clips` saves every finished Canon clip found, including deleted ones.
- `--fragments` saves headerless pieces (section 5) as `fragment_<offset>.DAT`.
- `--json` prints newline-delimited events (`phase`, `progress`, `found`, `result`) like
  `repair`. In the result, `scan` holds the Canon recordings and `other_cameras` the rest.

`<offset>` is the byte offset in the image where the recording starts.

## 3. How it works

### 3.1 Signature pass

One sequential read of the whole image in 8 MiB blocks. A reader thread keeps the next block
loading while the previous one is searched (SIMD substring search). Three signatures are
recorded:

| Signature | Where | Meaning |
|---|---|---|
| `00000000 'mdat' 00000008 'wide'` | sector-aligned | start of a `.DAT` (a file starts on a cluster) |
| `'ftyp'` box with brand `CAEP` or `XFVC` | sector-aligned | start of a finished Canon MP4 |
| `repi` + valid 20-byte header | anywhere | one group of samples |

A group header counts only when the flag is `0x83`, the type is one of `vide tmcd lpcm aac
tdmt`, the sample count is 1–8,000,000 and `header_len` agrees with the size table. This is the
only full read; everything after it uses small random reads. Speed is the disk's speed
(section 7).

### 3.2 File system (optional)

If the image has a FAT-family file system (at offset 0, or in an MBR or GPT partition), the
scanner reads its boot sector, FAT and directories. It never needs them, but they add:

- **Names**: a recording whose start is where a `.DAT` entry's first cluster points gets that
  entry's name, live or deleted (`file_match: first_cluster`). A 0-byte entry has no first
  cluster, so it is matched by time instead (`file_match: start_time`): the time in its Canon
  name (`…H010203_040506…`), or else its creation time, must equal the time of day of the
  recording's first timecode counter within 2 s. Only a match that is unique both ways counts;
  two candidates on either side leave the recording unnamed.
- **Times**: the entry's creation and modification times (exFAT adds a time zone).
  `carve::hint_for` passes them, with the original name, to the repair
  (`RepairOptions::hint`), so the repaired file is not dated by the scan.
- **Hints**: every `.DAT` entry is listed with what was found at its first cluster. exFAT keeps
  the first cluster in deleted entries. FAT32 keeps it too, but a deleted short name loses its
  first letter (shown as `_`). A 0-byte entry usually has no first cluster.
- **Cluster size** for stitching (section 4).
- **File size**: a live entry with a non-zero size sets the recording's end.

exFAT and FAT32 only. NTFS, HFS+ and APFS are not parsed (cameras do not use them).

### 3.3 Finished clips

Each Canon `ftyp` is parsed box by box (`ftyp`, `moov`, `uuid`, `free`, `mdat`) to find the
clip's extent, its `mdat` range, the camera (`udta/modl`) and the duration (`mvhd`). The `repi`
groups inside a finished clip's `mdat` belong to that clip: they are never reported as a
recording or a fragment.

### 3.4 Following a chain

From each `.DAT` start, the group at offset 16 is the first group. The next group must start
right after the samples of the current one:

- `tmcd`, `lpcm`, `aac `, `tdmt`: exactly at the end of the samples.
- `vide`: after the samples plus padding (0–7 bytes per sample) plus, for bodies that write
  them, 128 bytes of per-frame records per frame. The padding and record layout is learned
  from the first video group and then enforced.

If no header is at the exact place, the next header within 64 KiB is accepted when its type was
already seen in this recording (a resync; counted in the report).

A `tmcd` group must continue the timecode exactly: its first counter must equal the previous
`tmcd` group's first counter plus its frame count. This stops a chain from running into an old
recording whose data happens to follow on the card.

### 3.5 Where a recording ends

A camera `.DAT` is always a whole number of 32 MiB units, and it ends inside its last group
(spec section 7). So the recovered `.DAT` ends at the first 32 MiB boundary (counted from the
`.DAT` start) after the last group header found. This reproduces the camera's file byte for
byte. Exceptions:

| End | When |
|---|---|
| `dat_unit` | the normal case |
| `file_size` | a live directory entry gives a size that fits the last group |
| `last_group` | no 32 MiB boundary fits (not a camera `.DAT` size, or a fragment); trailing video samples whose NAL lengths do not add up are dropped |
| `image_end` | the image ends first |

## 4. Fragmented recordings (stitching)

Camera recordings are usually contiguous. When a chain breaks inside the image, the scanner
looks for a continuation elsewhere. It joins two pieces only when all of these hold:

1. The recording has a `tmcd` stream.
2. A group header elsewhere (not used by another recording, not inside a finished clip) is a
   whole number of clusters away from where the next header should be. Cluster = the file
   system's cluster size, or 4 KiB without a file system.
3. Following that header, the first `tmcd` group continues the timecode exactly.
4. Exactly one such place exists. Two or more is ambiguous: no join, the recording is marked
   partial.
5. The break point is proven. Candidates are boundaries between the end of the broken group's
   header and the expected next header, first on 32 MiB units counted from the `.DAT` start
   (SD cards allocate in such units), then on cluster boundaries (the file system's, or
   512 KiB down to 4 KiB). A candidate passes when every sample of the broken group checks out
   through the joined view: NAL lengths add up for video, records start with `0x04` and the
   same body code, timecode counters are consecutive. Exactly one candidate at the first level
   that has any must pass.

Up to 64 joins per recording. The report lists each piece (`offset+length`).

**Video-only recordings** (R3 without audio, family A) have no timecode. They are never joined.
If a piece elsewhere continues the 7-bit per-frame record counter, the recording is marked
partial with that piece's offset, and the piece is listed as a fragment.

## 5. Fragments

Chains that no `.DAT` start leads to, outside finished clips, with at least 2 groups, are listed
as headerless fragments: the tail of a split recording, or an old recording whose start was
overwritten. `--fragments` saves them with a 16-byte `.DAT` header added, so `footagefix repair` can
read them.

## 6. Limits

- A deleted or 0-byte recording is recoverable only while its clusters have not been reused.
  A recording that overlaps a finished clip is flagged (`overlaps_clips`): part of it was
  overwritten.
- A chain that breaks inside a video frame made of one NAL unit keeps that frame, because only
  the NAL length prefix can be checked. At most one damaged frame remains (the repair keeps it;
  it may show artifacts).
- Family D bodies (EOS R, M50 II) write no `repi` index. Their recordings are not found.
- Stitching needs the camera's write order: pieces in recording order, each starting on a cluster.
  Recordings broken into more than 64 pieces stop at the 64th break.
- Compressed disk images (`UDZO`, `.E01`, sparse bundles) are not read. Convert to raw first
  (`hdiutil convert -format UDTO in.dmg -o out`).
- A recording with no matching entry (no first cluster, and no unique start-time match) is named
  `recovered_<offset>.DAT`. Its repaired file gets no recording date ("unknown"), because the
  copy's own file time is the time of the scan and is never used; the timecode track still
  gives the time of day. A timecode preset to a value other than the clock defeats the
  start-time match.

## 7. Performance

| Test | Result |
|---|---|
| 2 GB exFAT image file | 0.8 s (2.8 GB/s, partly cached) |
| same image as `/dev/rdisk6` (read-only attached) | 3.0 s (0.7 GB/s) |
| 37.8 GB R5 Mark II `.DAT` scanned as an image | 14.3 s (2.6 GB/s); 9,303 groups and 79,727 frames, as in the format spec |

Memory: one entry per group header (about 40 bytes; a full 512 GB card holds well under a million
headers) plus three 8 MiB blocks.

## 8. Tests

- Unit tests (`carve::fs`, `carve::source`, `carve` tests): exFAT live/deleted/0-byte entries,
  exFAT in an MBR partition, FAT32 long/short/deleted names and geometry, stream views; synthetic
  card images: recording cut at a 32 MiB unit, stitching with timecode proof, no stitching
  without timecode, a stale recording after a live one, finished clips, a deleted exFAT entry,
  two equal continuations (ambiguous), a signature split across read blocks, cancel.
- Card images built with `hdiutil create -size 2g -fs ExFAT` and `-fs "MS-DOS FAT32"`: a corpus
  `.DAT` copied twice, one copy deleted and one truncated to 0 bytes, next to healthy clips.
  Both recovered `.DAT`s are byte-identical (SHA-256) to the original on both file systems;
  `--repair` output decodes with no ffmpeg errors and has as many frames as the index.
- Fragmented images from `tools/make_fragmented_image.sh` (a `.DAT` split at 256 MiB, and at
  100 MiB + 384 KiB, with random data between): the joined `.DAT` is byte-identical to the
  original. A video-only R3 `.DAT` split the same way is not joined and is reported partial with
  the continuation's offset.

## 9. Other cameras: MP4, MOV and `.RSV`

GoPro, DJI, Sony, Insta360, dash cameras and phones write no recovery index into their data. What can
be known is where a file starts, what its index says when it has one, and what pictures and sound of
that camera look like when it has none.

### 9.1 What is found

| State on the card | What comes back |
|---|---|
| Deleted, in one piece | The file, byte for byte. |
| Deleted, main and preview copy written in turn (GoPro `.LRV`, DJI `.LRF`, a second lens) | Both files, byte for byte, when every piece is found. The index says which pictures to expect. |
| Formatted card (the list is new, the data is old) | The same, named by place. |
| 0 bytes, or no entry, after a power loss | The data that was written, up to its last whole picture; `fix` and `--repair` make an MP4 of it. This needs a healthy clip of the same settings, on the card or given with `--reference`, or built-in settings that fit. Without them nothing is saved, and a note names the place. |
| The same, main and preview copy in turn | Both, taken apart. |
| `.RSV` with 0 bytes, or still listed | As above, by Sony's block layout. |
| Partly taken by newer files | What is left, with zeros for the rest. The report says how much is gone. An unfinished recording in the place of a deleted one is taken out first, so both come back. |

A file that is listed and has its index is never reported. The search does not look at the space of
listed files, except for ones the camera never finished.

### 9.2 How it works

1. **One reading.** A listener on the Canon search's reading notes every `ftyp`, `mdat` and Sony block
   at a sector start, and every `moov` (`card/signs.rs`).
2. **Free space.** The directory and the allocation table say which clusters listed files own. The rest
   is searched as one long stretch, in card order (`card/space.rs`). exFAT keeps a deleted file's size, first
   cluster and often its chain; they are tried first, and checked like any other guess: the chain can be an older
   file's, or hold clusters that the camera took ahead of time and never wrote. FAT32 wipes the chain and the first
   letter of the
   name, and Windows also wipes half of the first cluster's number, so that such a file has no name.
3. **With an index** (`card/finished.rs`), behind the media data or in front of it as Canon writes it: a picture is
   in place when the lengths of its NAL units add up to the
   size that the index gives. Where that stops, a whole number of clusters belongs to another file. The search
   finds the number of clusters to skip that puts the next pictures in place again.
4. **Without an index** (`card/unfinished.rs`): the scanner of `generic_scan` follows pictures and sound with the
   settings of the user's clip or of the nearest clip on the card that decodes. Settings that find their first
   picture only behind another file's start do not count: those are the preview copy's. Where it meets unknown
   data, there are three cases:
   - The camera's own data. Drones and phones put position data, motion data or a large thumbnail between
     pictures. The healthy clip shows how long such stretches are. No piece ends there.
   - Another file's piece. The search looks for the next picture whose header follows from the last one,
     nearest first. Its place gives the number of clusters to skip, and everything up to that picture (the rest
     of the cut picture, sound, the camera's own data) must have a meaning with that skip. An older recording of
     the same camera passes all of that too. So the
     pictures from before the break up to the next keyframe are then decoded: without an error, and without a
     step between two pictures that have nothing to do with each other (brightness of 96 by 96 points, correlation
     below 0.7). In a fast pan the steps beside it are large as well; down to 0.5 that is no reason to refuse. None of
     5,276 steps in 47 real clips is refused; where one clip was put behind another one of the same make, 99 in 100
     are. This happens at every join, also when the camera took the same turns many times before. Nor may the scene
     turn into another one little by little, which a jump and the last picture give away
     (1 in 100 real stretches of 25 pictures look like that). When the camera stores pictures in another order
     than they are shown in, the last decoded one is left out of this, because those before it are not there yet.
     One exception: when the distance and the length of the piece were the same at least twice before, a join that is
     only unclear (a step between 0.5 and 0.7, or a slow change of scene) is made and counts as not proven. A long
     recording has thousands of such joins, and ending it at the first odd one would lose the rest. A join that
     nothing can decode (ProRes, no ffmpeg) is only made where another file is known to start or
     over a distance met before, and counts as not proven.
   - Neither: the recording ends here.
5. **Where exactly a piece ends** (`card/stream.rs`). The lengths only show that the break lies inside one
   picture, and a large picture spans many clusters. FootageFix builds the picture for each possible place and
   decodes it with those before it. **No decoding error is not enough**: an HEVC decoder often reads another
   file's bytes without an error and shows a smear. So the picture must also differ from the one before it no
   more than its neighbours do. Places where another file starts, and pieces as long as those before, are
   tried first. A place counts as proven when it is clearly the best; otherwise the report says that it
   is not.

Finished recordings that are not whole come last, when everything else was taken out. So do those in a codec that
nothing can check against the index (MPEG-4 Part 2, for example): a newer recording may lie in them. Clusters of
theirs in which
no picture is in place are zeros in the copy, and stay free.

Each file found is taken out of the free space, and files that were in pieces around it get another
try. The card is only read. Copies go to a new file; a name that is taken by something else is not reused.

### 9.3 What the report says

Each recording says why it was missing, in how many pieces it lay, how many joins are not proven, how much
is gone, how much lies behind the video that nothing can check, and whether it may go on somewhere else ("Other
data follows where it ends"). A recording in fragments may go on when something else than fragments or empty space
follows its last one. Of a file in a codec that cannot be checked, the report says that another file's data may lie in
it. With such a doubt, the
report lists it as a loss and does not say that nothing is missing, even when every byte that was found decodes.
When exactly one empty
entry and one nameless unfinished recording are left, the recording gets that name, and the report calls it a guess.
It also calls a name a guess that is from a deleted file which started at the same place but had another size: the
entry of an older file stays when something new is recorded there. The date of such an entry is not used.

### 9.4 Limits

- **Data that was overwritten is gone.** After a full format that erases the card, or when the card itself
  clears deleted data (TRIM), nothing is left to find.
- **Many small pieces are hopeless without an index.** On a card that was filled and partly deleted many
  times, pieces of many old recordings of the same camera lie side by side. Lengths and likeness cannot always tell
  them apart. FootageFix then stops at the last piece it can show to fit.
- **The same scene twice.** When the older recording behind the lost one shows the same scene from the same place (a
  camera on a tripod), its pictures pass for this one's. Nothing in the data of most cameras tells them apart.
- **Real joins can be refused**, for example where the scene is cut by a flash or where the picture with the break
  holds a second one. The recording then ends there, and the report says that it may go on.
- **A `.RSV` that no settings fit** is asked about once. A second one within 64 MB behind it, without an entry in the
  card's list, is taken for its continuation.
- **Small pieces and large pictures.** Of ten real clips written in turns of 1 MiB, four ended early: two Sony clips after
  the first MiB at the latest, one Sony clip at 61 % and one Insta360 clip at 23 %. Nothing foreign came along, and the
  report says that they may go on. In turns of 4 MiB, 19 of 19 came back (section 9.5).
- **Pieces must lie in order**, as cameras write them. A piece in front of the start is not found.
- **Start needed.** A recording whose first cluster was overwritten is not found.
- **Without ffmpeg** the places of breaks inside a picture are not proven, and the report says so.
- **Data behind the video is not followed across pieces.** Insta360 cameras put motion data there. When another
  file's piece cuts it, the video is right and the motion data is not; the report says that it could not be
  checked, or that the recording may go on.
- **The very end.** When other data follows in the last cluster of a recording, that cluster is taken for the other
  file's, and a picture that reaches into it is left out. Sound behind the last picture can be left out too.
- **Time.** Every place where a piece may end is decoded, up to 32 for each break, and up to 24 wrong joins. A
  recording in many pieces can take minutes. What is read does not grow with the size of the card beyond the one
  reading and the surroundings of each break (up to 256 MB).
- **All deleted recordings come back**, also ones deleted long ago. The output folder needs room for them; what does
  not fit is named and left out.
- **Not searched:** AVCHD (`.MTS`), MXF, MKV, AVI, `.braw`, `.crm`, photos. Use a general recovery tool, then
  give the files to FootageFix.
- **Large lists.** Folders more than 10 deep, more than 200,000 files, folders with more than 64 MB of entries and
  allocation tables with more than 1 GB in use are not read to their end. Healthy files can then be in the list of
  lost ones, and a note says so.
- exFAT and FAT32 only. On another file system everything with an index is listed, healthy files too, and
  the report says so.

### 9.5 Measured

Card images formatted by macOS, with recordings made by ffmpeg: one deleted clip, a deleted main and preview pair,
an unfinished main and preview pair (HEVC and H.264, 1 MiB and 128 KiB in turn), and healthy files between them.

| Card | Version 0.3.1 | Now |
|---|---|---|
| exFAT, 32 KB clusters | 0 of 5 found | 5 of 5, every byte right, every place proven |
| FAT32, 32 KB clusters (2.2 GB) | 0 of 5 | 5 of 5, every byte right, every place proven |
| FAT32, 512-byte clusters | 0 of 5 | 5 of 5, every byte right |

The same with healthy clips of real cameras, each written to a scratch exFAT image in turn with a small preview made
by ffmpeg (4 MiB and 256 KiB at a time), once finished and deleted, once cut off and deleted. 26 clips of GoPro,
DJI, Sony, Insta360, Apple, Canon, Nikon and Fujifilm devices:

| Files | Result |
|---|---|
| 26 deleted recordings | 22 are byte for byte the original. In 3 Insta360 files the video is right, but the motion data behind it is not complete. In 1 Canon file the last 4 % are wrong. The report says so for all four. |
| 26 deleted previews | 26 are byte for byte the original. |
| 19 unfinished recordings (the clips with their index behind the data) | No wrong byte in any copy. All were repaired without a decoding error: 11 with every picture, 8 without the last one. |
| 19 unfinished previews | No wrong byte in any copy. All were repaired: 17 with every picture, 2 without the last one. |

Nothing of another recording may come along. A real clip was cut off at 40 to 70 %, and behind it lay the rest of
another one from the same camera with the same settings, moved so that one of its pictures starts where the next one is
expected. 13 such cards, with GoPro, DJI, Insta360 and Sony clips:

| | Headers and lengths only | With the decoded pictures, as now |
|---|---|---|
| Copies with data of the other recording | 4 of 13 (1.7 to 9.4 MB, and the report did not say so) | 0 of 13 |
| Reports that say that the recording may go on | 9 of 13 | 13 of 13 |

The same on cards made by ffmpeg, where the lost recording was written in turns with a preview and the older one lies in
its next turn: 31 of 64 copies went on in the older one when joins after the third turn were not decoded, and 0 of 128
do now.

This is still **Lab**: the clips are real, the cards and the damage are ours.

`crates/footagefix-core/tests/card_carve.rs` builds FAT32 and exFAT cards cluster by cluster and compares each
recovered picture with the original: deleted, 0 bytes, no entry, formatted, partly overwritten, pairs in turn (also
with equal settings, and with a drone's own data between the pictures), an index in front of the pictures, an
older recording behind the lost one, two cards with equal names. A card with
healthy files only must give nothing. `tests/card_traps.rs` has the cards that lead a search astray: old pictures
of the same
camera exactly where the next one would be, a chain that is an older file's or was never written to its end, a new
recording in the middle of a deleted one (also one that cannot be checked), old pictures in the next turn of a
recording that was written in turns, old pictures with the number that is expected next, a preview copy behind one
large picture, a table that leads in a circle. Two
of them count the bytes read from a card of 1.5 GB. `tests/sony_rsv.rs` does it for `.RSV`.
