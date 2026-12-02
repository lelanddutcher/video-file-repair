<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/readme_banner_1280x320_dark.png">
  <img alt="FootageFix: free, open-source repair for broken camera video" src="assets/brand/readme_banner_1280x320_light.png">
</picture>

# FootageFix

**Free, open-source repair for broken camera video: MP4 and MOV with a missing index, Canon
.DAT, GoPro, DJI, iPhone. Nothing uploaded.**


## What breaks, and what FootageFix does

A camera, phone or drone writes video in two parts. The **media** (`mdat`: the frames and
the audio) is written while it records. The **index** (`moov`: where every frame starts, how
long it is, which frames are keyframes) is written when recording stops. If the battery dies,
the card is pulled, the app crashes or a copy is cut off, the index is missing or incomplete.
The video is still in the file, but no player or editor can open it.

FootageFix rebuilds the index and writes a new file. It copies the video and audio bytes
unchanged: no re-encoding, no quality loss. It runs on your computer, uploads nothing, and
never changes the original file.

It tries every repair method that applies and keeps the best result:

| Method | When it applies | What it needs |
|---|---|---|
| `remux` | The index is there but lists data past the end of the file (cut-off copy or download). | Nothing. |
| `canon_repi` | A Canon `.DAT` file. Canon writes a recovery index into the media stream. | A healthy clip from the same camera, or the built-in settings. |
| `generic_scan` | No index at all (recording cut off before the camera wrote it). FootageFix finds every frame and audio packet in the data. | One healthy clip from the same camera with the same settings. |
| `card_carve` | A raw image of a memory card. Finds 0-byte, deleted or missing recordings. | The card image. |

Each result is checked with ffmpeg (decode, duration, frame count, audio sync, keyframes) and
scored out of 1000. You get the best one and a plain report of anything that was lost.

## Supported formats

**Works** means real broken files of that kind were repaired and passed every check (frame
count, a clean full decode, audio and video the same length, frames looked at).
**Needs community samples** means we have no real broken file of that kind. Most of these
already repair in the lab, on copies of real camera clips that we damaged on purpose, but a lab
copy is not proof. If you have one,
[send a sample](https://github.com/lelanddutcher/video-file-repair/issues/new?template=broken-sample.yml):
the broken file plus one healthy clip from the same camera.

| Format | Status | Evidence |
|---|---|---|
| Canon `.DAT`: EOS R5 Mark II, EOS R5, EOS R3 | **Works** | 36 real `.DAT` files, 273 GB, 72 of 72 repairs passed ([results](docs/testing/corpus-results.md), [cameras and modes](#canon-dat-cameras)). |
| Canon `.DAT`: R6, R6 Mark II, C70, C80 | Needs community samples | Same recovery index as the verified bodies; no real broken file yet. |
| MP4/MOV cut short (index at the start, end of the file missing) | **Works** | 1 real file (a copy of a Canon MP4 cut off at 679 MB) repaired with a perfect score. Lab: cut copies of iPhone, Canon, Panasonic and Sony clips repair to every frame that is still in the file. |
| iPhone and iPad (Camera app, H.264 or HEVC, AAC) | Needs community samples | Lab: index-less copies of 30+ iPhone modes recover every video frame. |
| GoPro (HERO6 and similar, H.264 or HEVC) | Needs community samples | Lab: index-less copies recover every video frame and score 987–1000. The two real GoPro files we have were already playable. |
| DJI drones and Osmo cameras | Partial | 1 real interrupted DJI recording repaired (score 899): every video frame, no decode errors; its audio ends 0.5 s before the video. Lab: index-less copies of every Osmo Pocket 3 mode recover every video frame and score 975–1000. |
| Sony XAVC S / HS (`.MP4`) | Needs community samples | Lab: index-less copies of A7 IV, A7R V (HEVC 4:2:2) and FX3 clips recover every video frame. |
| Sony `.RSV` (unfinished recording) | Needs community samples | Not tested. |
| Panasonic `.MDT` (unfinished recording) | Needs community samples | Not tested. Panasonic `.MOV`/`.MP4` copies without an index repair in the lab. |
| Insta360 `.insv` | Partial | 2 real interrupted files repaired: a lens-00 `.insv` (score 749: 11,464 frames, 6:22, with AAC decode errors) and its `.lrv` proxy (score 872: 10,499 of about 10,629 frames, 10 AAC errors). Lab: index-less copies of every Insta360 mode recover every video frame and score 950–1000. Each lens is its own file; repair each with a healthy clip of the same lens. |
| ProRes `.mov` without an index (renders, recorders, DJI, Apple) | **Works** | 4 real broken files pass every check: an unfinished 9.2 GB ProRes 422 HQ 5K render (1,219 frames, score 999), a cut-off ProRes proxy (504 frames, score 999; its half-written last frame is left out), and two unfinished Mac renders (score 1000). A fifth, an interrupted copy of an iPhone ProRes clip with AAC, recovers 1,275 frames with 5 audio timing errors (score 836). Lab: index-less copies of DJI and Apple ProRes clips (422 HQ, Standard, 4444) recover every frame with PCM audio in both writer orders. A healthy clip of another picture size still works: the frames' own size is used. |
| AV1 `.mp4` without an index | Partial | 1 real unfinished AV1 encode repaired: 3,600 frames, no decode errors, score 999. A second, a transcoder's temporary file, is not: its encoder settings differ from every healthy clip we have. Lab: index-less copies of GoPro, DJI and Apple AV1 clips recover every frame. After a zeroed block, frames are found again only from the next keyframe, and the audio in between is lost. |
| Blackmagic `.braw` | Needs community samples | BRAW frames are not scanned yet. |
| Nikon, Fujifilm `.MOV`/`.MP4` (H.264/HEVC) | Needs community samples | Lab copies exist; not run in this release. |
| Screen recorders and editors (H.264/HEVC renders that never finished) | Partial | 2 real unfinished renders: an H.264 Premiere render repaired (score 900); an HEVC proxy recovered all its frames but with decode errors (score 600). |
| MXF, ProRes RAW, VP9 | Not supported yet | FootageFix says so instead of guessing. |

Codecs the frame scan understands: H.264, HEVC, ProRes and AV1 video; AAC, PCM, AC-3, E-AC-3
and constant-bit-rate Opus audio; GoPro, Apple, Sony and Canon metadata tracks. Apple's spatial
audio (APAC, on recent iPhones) and variable-bit-rate Opus cannot be split without the index:
those tracks are left out, the report says so, and the video and the other tracks are still
rebuilt. Details: [the scanner](docs/design/generic-scan.md).

## Usage

**Command line.** `footagefix fix` handles every format above:

```sh
footagefix diagnose broken.MP4                       # what the file is and what is wrong (reads only)
footagefix fix broken.MP4 --reference healthy.MP4    # writes broken_repaired.MP4 in the current folder
footagefix fix broken.MP4 --reference-dir ./card     # search a folder for a matching healthy clip
footagefix fix ./card --out-dir ./repaired           # every video in a folder
footagefix fix A001.DAT                              # Canon .DAT: clips next to it, then built-in settings
footagefix scan card.img -o recovered --repair       # lost recordings on a card image
```

Run `footagefix --help` or `footagefix <command> --help` for every option. Add `--json` for
machine-readable output, `--keep-candidates` to keep every method's result, `--try-all` to run
every method even after one recovered everything.

**App.** The desktop app (macOS and Windows): drop the broken video (or a folder of them) and
press **Repair**. The app says what is wrong in plain words, asks for a healthy clip from the
same camera only when one is needed, and shows preview frames and what was lost. The Canon
`.DAT` screens with every option and **Recover from a memory card…** are one click away. The
[user guide](docs/user/guide.md) walks through the app.

## Why a healthy clip is needed

A file without an index has lost the codec settings (the parameter sets a decoder needs to
start) and the layout of its tracks. A healthy clip **from the same camera, recorded with the
same resolution, frame rate, codec and audio settings**, has both. A clip shot just before or
after the broken one is best. FootageFix uses only its settings; none of its video goes into
the result.

Without `--reference`, FootageFix looks for a healthy clip with the same extension next to the
broken file. For Canon `.DAT` files it also has built-in settings for the verified modes.

## Canon `.DAT` cameras

A Canon camera records into a temporary `.DAT` and renames it to `.MP4` when you press stop.
If recording is cut off, the `.DAT` stays on the card. Canon also writes a small `repi` header
before each group of samples, which together form a complete index of the recording.
FootageFix walks those headers, so a Canon repair needs no guessing.

| Camera | Recording mode | Status | Verified with |
|---|---|---|---|
| EOS R5 Mark II | XF-HEVC S, 4K DCI 119.88p, 4:2:2 10-bit, 4 channels 24-bit PCM | Works | 15 real `.DAT` files, 0.07 to 37.8 GB. Also opened in QuickTime and DaVinci Resolve 21.2. |
| EOS R5 | HEVC 4K DCI 59.94p All-I, 4:2:2 10-bit, stereo PCM | Works | 10 real `.DAT` files, 0.07 to 1.2 GB |
| EOS R3 | HEVC 4K DCI 29.97p All-I, 4:2:2 10-bit, no audio | Works | 10 real `.DAT` files, 0.13 to 31.9 GB |
| EOS R3 | HEVC 4K DCI 59.94p All-I, 4:2:2 10-bit, stereo PCM | Works | 1 real `.DAT` file, 0.77 GB |
| EOS R5, R6, R6 Mark II, C70, C80 | Other modes | Needs community samples | Same recovery index; not yet tested on a real `.DAT` |
| EOS R, EOS M50 Mark II | Any | Not supported | The camera writes no recovery index |
| Any | Cinema RAW Light (`.CRM`) | Not supported | Different file structure |

A 0-byte or missing `.DAT` is often still on the card. Stop using the card, make an image of
it, and run `footagefix scan card.img -o recovered --repair` (or **Recover from a memory
card…** in the app). [How card scanning works](docs/format/card-carving.md).

## Privacy

FootageFix runs on your computer, never uploads files and works offline. A repaired file does
not carry the reference clip's identity: only the settings a player needs are copied, not its
thumbnail, serial numbers, dates or location. `--keep-reference-metadata` (or the app's
**Advanced** option) keeps the reference clip's camera metadata for Canon repairs.

## FAQ

### Does FootageFix change my original file?

No. It only reads it and always writes a new file.

### Does it re-encode or lower the quality?

No. The video and audio bytes are copied as they are.

### Renaming the file to `.MP4` did not help. Why?

The extension is not the problem. The index inside the file is missing, and renaming does not
write it.

### My phone or drone clip will not open after the battery died. Can I get it back?

Usually, if the codec is H.264 or HEVC. Run `footagefix fix` with one healthy clip recorded on
the same device with the same settings. Check the [Supported formats](#supported-formats) table
first.

### How is FootageFix different from untrunc?

Both rebuild the index from a healthy clip's settings, and untrunc pioneered it. FootageFix
checks each frame strictly instead of guessing sample sizes, reads Canon's recovery index for
every track, tries several methods, scores each result with ffmpeg, and reports what was lost.

## Build from source

You need stable Rust (with `rustup target add wasm32-unknown-unknown`), Trunk, Node.js and,
for the checks, ffmpeg.

```sh
cargo build --release -p footagefix         # CLI: target/release/footagefix
cd app && npm ci && npx tauri build          # desktop app (builds app/ui with Trunk first)
```

## Contributing

The most useful thing you can send is a real broken file from a format marked "Needs
community samples", with one healthy clip from the same camera:
[open a sample issue](https://github.com/lelanddutcher/video-file-repair/issues/new?template=broken-sample.yml).
Code contributions are welcome too: see [CONTRIBUTING.md](CONTRIBUTING.md). Report security
problems as described in [SECURITY.md](SECURITY.md).

## Credits

FootageFix grew out of **DATfix**
([github.com/lelanddutcher/dat-file-repair](https://github.com/lelanddutcher/dat-file-repair)),
a free tool that repairs Canon `.DAT` files. DATfix's engine, Canon format research, card
scanner and desktop app are the base of this project, and its Canon support lives on here as
the `canon_repi` strategy. [untrunc](https://github.com/anthwlock/untrunc) (GPL-2.0) showed
that an index can be rebuilt from a healthy clip, and first documented Canon's `repi` layout.
FootageFix learned the format from that work; it contains no untrunc code. Its implementation
is independent and verified on real files.

## License and trademarks

MIT. See [LICENSE](LICENSE).

Not affiliated with or endorsed by Canon, Apple, GoPro, DJI, Sony, Panasonic, Insta360,
Blackmagic Design, Nikon or Fujifilm. Their names are trademarks of their owners.
