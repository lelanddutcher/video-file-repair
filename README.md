# FootageFix: repair a corrupted MP4 or MOV video file

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/readme_hero_dark.png">
  <img alt="FootageFix repairing a folder of camera videos: each file is a strip of frames, and the 6.2 seconds that could not be read are marked with orange hatching." src="docs/assets/readme/readme_hero_light.png" width="1280">
</picture>

**Free, open-source repair for broken camera video: MP4 and MOV with a missing index, Canon
.DAT, GoPro, DJI, iPhone. Nothing uploaded.**

When a recording is cut off (the battery dies, the card is pulled, the camera stops with an
error), FootageFix rebuilds the file on your own computer and shows exactly what was lost. On 315
damaged recordings, without a healthy clip from the same camera, 86 % now decode without an
error (version 0.1.1: 49 %). 40 % also have every undamaged frame, the right frame rate and sound
of the right length (0.1.1: 20 %) ([test results](docs/testing/cutoff-results.md)).

## Download

| You have | Download |
|---|---|
| Mac (Apple silicon or Intel, macOS 11 or later) | [`FootageFix_<version>_macos_universal.dmg`](https://github.com/lelanddutcher/video-file-repair/releases/latest) |
| Windows 10 or 11 (64-bit) | [`FootageFix_<version>_windows_x64-setup.exe`](https://github.com/lelanddutcher/video-file-repair/releases/latest) |
| Windows, for managed installs | [`FootageFix_<version>_windows_x64_en-US.msi`](https://github.com/lelanddutcher/video-file-repair/releases/latest) |
| Command line (Mac, Windows) | `footagefix-cli-<version>-<system>` on the [latest release](https://github.com/lelanddutcher/video-file-repair/releases/latest) |

The Mac app is signed with an Apple Developer ID and notarized by Apple. The Windows build is
not code-signed yet: SmartScreen may warn about an unknown publisher (choose **More info**, then
**Run anyway**). Each release lists SHA-256 checksums in `SHA256SUMS.txt`.


## What breaks, and what FootageFix does

A camera, phone or drone writes video in two parts. The **media** (`mdat`: the frames and
the audio) is written while it records. The **index** (`moov`: where every frame starts, how
long it is, which frames are keyframes) is written when recording stops. If the battery dies,
the card is pulled, the app crashes or a copy is cut off, the index is missing or incomplete.
The video is still in the file, but no player or editor can open it.

FootageFix rebuilds the index and writes a new file. It copies the video and audio bytes
unchanged: no re-encoding, no quality loss. It runs on your computer, uploads nothing, and
never changes the original file.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/how_it_works_dark.png">
  <img alt="How it works: 1 drop the folder, 2 repair, 3 see what was lost." src="docs/assets/readme/how_it_works_light.png" width="1280">
</picture>

<details>
<summary>See it run (animation)</summary>

<img alt="A folder is dropped into FootageFix, the strips fill in as files are repaired, and the lost span is marked." src="docs/assets/readme/readme_loop_light.gif" width="800">

</details>

It tries every repair method that applies and keeps the best result:

| Method | When it applies | What it needs |
|---|---|---|
| `remux` | The index is there but lists data past the end of the file (cut-off copy or download). | Nothing. |
| `canon_repi` | A Canon `.DAT` file. Canon writes a recovery index into the media stream. | A healthy clip from the same camera, or the built-in settings. |
| `generic_scan` | No index at all (recording cut off before the camera wrote it). FootageFix finds every frame and audio packet in the data. | One healthy clip from the same camera with the same settings. |
| `rewrap` | A damaged AVCHD or MPEG transport stream (`.MTS`, `.M2TS`, `.m2t`, `.ts`), MXF, MKV, WebM or AVI recording. FootageFix reads the pictures and the sound that are left and writes them into a new MP4 or MOV. | Nothing. |
| `card_carve` | A raw image of a memory card (exFAT or FAT32). Finds 0-byte, deleted, missing and unfinished recordings: Canon `.DAT`, and, after version 0.3.1, MP4, MOV and Sony `.RSV` of other cameras (**Lab**: real clips on card images we built). | The card image. An unfinished recording also needs a healthy clip of the same settings on the card, or built-in settings that fit. |

Each result is checked with ffmpeg (decode, duration, frame count, audio sync, keyframes) and
scored out of 1000. You get the best one and a plain report of anything that was lost.

## The app

- **Strips.** Every repaired file as a strip of frames. Orange hatching marks damaged video
  that could not be read; grey hatching marks the end the camera never saved.
- **One file.** What was recovered, what was lost, and where.
- **A whole card.** Hundreds of videos in one list, each with its outcome.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/feature_strips_dark.png">
  <img alt="Strips view: every repaired file as a strip of frames. Orange hatching marks damaged video that could not be read; grey hatching marks the end the camera never saved." src="docs/assets/readme/feature_strips_light.png" width="600">
</picture>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/feature_single_file_dark.png">
  <img alt="Single-file view: the recording ends early, and the last 1.5 seconds were never saved. 15.0 seconds recovered." src="docs/assets/readme/feature_single_file_light.png" width="600">
</picture>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/feature_list_dark.png">
  <img alt="List view of a whole card: 1,284 videos with name, folder, camera, size, length and status (Recovered, Partly, Failed, Unsupported, Healthy)." src="docs/assets/readme/feature_list_light.png" width="600">
</picture>

The screenshots use invented file names and data.

## Supported formats

**Works** means real broken files of that kind were repaired and passed every check (frame
count, a clean full decode, audio and video the same length, frames looked at).
**Lab** means copies of healthy recordings that we damaged on purpose were repaired and passed
every check, but no real broken file has been tried yet.
**Not supported yet** means FootageFix cannot repair that kind of file today; it says so
instead of guessing. **Needs community samples** means we have no real broken file of that
kind. Many of these
repair in the lab, on copies of real camera clips that we damaged on purpose, but a lab
copy is not proof. If you have one,
[send a sample](https://github.com/lelanddutcher/video-file-repair/issues/new?template=broken-sample.yml):
the broken file plus one healthy clip from the same camera.

The **damage test** numbers below come from 315 cases run in December 2026: 293 copies of healthy camera
clips that we damaged (cut off, index lost, first bytes or a block in the middle zeroed) and 22 real broken
files. No case had a healthy clip, or built-in settings made from its own recording. **Clean
decode** counts the results that ffmpeg reads without an error. **Every frame** counts the results with at least as many
frames as have undamaged bytes; after a hole that is often impossible, because later frames
build on lost ones. "8 → 14" means 8 with version 0.1.1 and 14 with version 0.2.0. Some
groups are small, so read those numbers as a rough guide
([full results](docs/testing/cutoff-results.md)).

| Format | Status | Evidence |
|---|---|---|
| Canon `.DAT`: EOS R5 Mark II, EOS R5, EOS R3 | **Works** | 36 real `.DAT` files, 273 GB, 72 of 72 repairs passed ([results](docs/testing/corpus-results.md), [cameras and modes](#canon-dat-cameras)). |
| Canon `.DAT`: R6, R6 Mark II, C70, C80 | Needs community samples | Same recovery index as the verified bodies; no real broken file yet. |
| Canon `.MP4` | **Works** (one file); needs community samples | One real cut-off MP4 is repaired (next row). Damage test without a clip, 56 cases: clean decode 34 → 50, every frame 29 → 37. |
| MP4/MOV cut short (index at the start, end of the file missing) | **Works** | 1 real file (a copy of a Canon MP4 cut off at 679 MB) repaired with a perfect score. Damage test without a clip, 91 copies cut at 37 % or 91 %: clean decode 56 → 85, every frame 73 → 84. |
| iPhone and iPad (Camera app, H.264 or HEVC, AAC) | Needs community samples | Damage test without a clip, 56 cases: clean decode 22 → 49, every frame 35 → 33. The frame rate is often a little off without a healthy clip. |
| GoPro (HERO6 and similar, H.264 or HEVC) | Needs community samples | Damage test without a clip, 21 cases: clean decode 7 → 18, every frame 14 → 13. The two real GoPro files we have were already playable. |
| DJI drones and Osmo cameras | Partial | 1 real interrupted DJI recording repaired (score 899): every video frame, no decode errors; its audio ends 0.5 s before the video. Damage test without a clip, 21 cases: clean decode 12 → 17, every frame 12 → 12. |
| Sony XAVC S / HS (`.MP4`) | Needs community samples | Damage test without a clip, 49 cases: clean decode 20 → 46, every frame 22 → 36. A healthy clip still helps: the built-in settings do not cover every Sony mode. |
| Sony `.RSV` (unfinished recording) | **Lab** (version 0.2.0 and later); needs community samples | No real `.RSV` file yet. 21 of 21 files repaired that we built from a [published description](docs/format/unfinished-camera-files.md) of FX3, FX30 and A7S III files. Real ones may differ. Needs a healthy clip. |
| Panasonic `.MDT` (unfinished recording) | Needs community samples | Not tested: we have no real `.MDT` file. By its [description](docs/format/unfinished-camera-files.md) it is an MP4 or MOV without an index, and FootageFix treats it as one, with a healthy clip. Panasonic `.MOV`/`.MP4`: damage test without a clip, 11 cases: clean decode 6 → 11, every frame 8 → 8. |
| Insta360 `.insv` | Partial | 2 real interrupted files repaired: a lens-00 `.insv` (score 749: 11,464 frames, 6:22, with AAC decode errors) and its `.lrv` proxy (score 872: 10,499 of about 10,629 frames, 10 AAC errors). Damage test without a clip, 21 cases: clean decode 13 → 20, every frame 13 → 12. Each lens is its own file; repair each with a healthy clip of the same lens. |
| ProRes `.mov` without an index (renders, recorders, DJI, Apple) | **Works** | 4 real broken files pass every check: an unfinished 9.2 GB ProRes 422 HQ 5K render (1,219 frames, score 999), a cut-off ProRes proxy (504 frames, score 999; its half-written last frame is left out), and two unfinished Mac renders (score 1000). A fifth, an interrupted copy of an iPhone ProRes clip with AAC, recovers 1,275 frames with 5 audio timing errors (score 836). Lab: index-less copies of DJI and Apple ProRes clips (422 HQ, Standard, 4444) recover every frame with PCM audio in both writer orders. A healthy clip of another picture size still works: the frames' own size is used. |
| AV1 `.mp4` without an index | Partial | 1 real unfinished AV1 encode repaired: 3,600 frames, no decode errors, score 999. A second, a transcoder's temporary file, is not: its encoder settings differ from every healthy clip we have. Lab: index-less copies of GoPro, DJI and Apple AV1 clips recover every frame. After a zeroed block, frames are found again only from the next keyframe, and the audio in between is lost. |
| Blackmagic `.braw` | Not supported yet; needs community samples | Recognized and explained, not repaired: the format is not public, and [we could not check a repair](docs/format/unfinished-camera-files.md). |
| Nikon, Fujifilm `.MOV`/`.MP4` (H.264/HEVC) | Needs community samples | Nikon: damage test without a clip, 9 cases: clean decode 5 → 6, every frame 5 → 5. Fujifilm: damage test without a clip, 7 cases: clean decode 3 → 7, every frame 2 → 5. |
| Android phones (Samsung, Pixel, Xiaomi, Motorola) | **Lab** (version 0.2.0 and later); needs community samples | 147 damaged copies of 49 public phone clips, without a clip: clean decode 0 → 123, every frame 14 → 119. Built-in settings for Galaxy S21 Ultra to S25, A06, A14, A35 and A54, Pixel 7 to 10, Redmi Note 10 to 13 and five Motorola phones. Other models: use a healthy clip from the same phone ([details](docs/testing/cutoff-results.md#android-phones)). |
| Screen recorders and editors (H.264/HEVC renders that never finished) | Partial | 2 real unfinished renders: an H.264 Premiere render repaired (score 900); an HEVC proxy recovered all its frames but with decode errors (score 600). |
| AVCHD `.MTS`/`.M2TS` (camcorders), HDV `.m2t`, MPEG `.ts` | **Lab** (version 0.2.0 and later) | 50 of 50 damaged copies repaired: five recordings made with FFmpeg (H.264, HEVC and MPEG-2 with AC-3, LPCM, AAC and MPEG sound), each damaged in ten ways (cut off, zeroed, overwritten, packets lost, packet sizes mixed, tables missing, clock jumps). Every recovered picture is identical to the original and in its place. No healthy clip is needed ([details](docs/format/transport-streams.md)). |
| MXF (Sony XDCAM and XAVC, Canon XF, Panasonic P2, Avid, ProRes recorders) | **Lab** (version 0.2.0 and later) | 96 of 96 damaged copies repaired: 11 recordings made with FFmpeg (MPEG-2 4:2:2, H.264 4:2:2, AVC-Intra, DNxHD, DNxHR and ProRes; OP1a and OPAtom), each damaged in eight or nine ways (never finished, cut off, zeroed, overwritten, header or index lost, data lost). Every recovered picture is identical to the original and in its place. The result is a MOV with the start timecode. No healthy clip is needed ([details](docs/format/mxf.md)). |
| MKV and WebM (OBS, screen recorders, web browsers) | **Lab** (version 0.2.0 and later) | 81 of 81 damaged copies repaired: nine recordings made with FFmpeg (H.264, HEVC, AV1, VP9, VP8, MPEG-4, MPEG-2, ProRes and Motion JPEG with seven kinds of sound), each damaged in nine ways (never finished, cut off, zeroed, overwritten, seek table or data lost). Every recovered picture is identical to the original and in its place. No healthy clip is needed ([details](docs/format/matroska-avi.md)). |
| AVI (older cameras, dash cameras, capture cards) | **Lab** (version 0.2.0 and later) | 40 of 40 damaged copies repaired: five recordings made with FFmpeg (DivX, Motion JPEG, H.264, DV), each damaged in eight ways. With the index lost and data missing in the middle, the length of the gap is a guess. No healthy clip is needed ([details](docs/format/matroska-avi.md)). |
| ProRes RAW, VP9 in an MP4 | Not supported yet | FootageFix says so instead of guessing. |
| Apple spatial audio (APAC) and variable-bit-rate Opus audio | Not supported yet | In a file without an index these tracks cannot be split; they are left out and the report says so. The video and other tracks are still rebuilt. |

Codecs the frame scan understands: H.264, HEVC, ProRes and AV1 video; AAC, PCM, AC-3, E-AC-3
and constant-bit-rate Opus audio; GoPro, Apple, Sony and Canon metadata tracks. Apple's spatial
audio (APAC, on recent iPhones) and variable-bit-rate Opus cannot be split without the index:
those tracks are left out, the report says so, and the video and the other tracks are still
rebuilt. Details: [the scanner](docs/design/generic-scan.md).

## Usage

**Command line.** `footagefix fix` handles every format above:

```sh
footagefix diagnose broken.MP4                       # what the file is and what is wrong (reads only)
footagefix diagnose --private ./clips               # structure only, safe to share: no names or metadata
footagefix fix broken.MP4 --reference healthy.MP4    # writes broken_repaired.MP4 in the current folder
footagefix fix broken.MP4 --reference-dir ./card     # search a folder for a matching healthy clip
footagefix fix ./card --out-dir ./repaired           # every video in a folder
footagefix fix A001.DAT                              # Canon .DAT: clips next to it, then built-in settings
footagefix scan card.img -o recovered --repair       # lost recordings on a card image
footagefix agent start ./clips --out ./repaired      # let an AI agent repair them without seeing them
```

Run `footagefix --help` or `footagefix <command> --help` for every option. Add `--json` for
machine-readable output, `--keep-candidates` to keep every method's result, `--try-all` to run
every method even after one recovered everything.

**AI agents.** In [agent mode](docs/user/agent.md), an AI agent repairs a folder of videos through
MCP tools. FootageFix sends it random ids and rounded numbers, never a name, a path, a picture or a
sound. It is in the app too (**Private agent mode**). Start the agent as the guide says, so that it
cannot open the files in another way.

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
it, and run `footagefix scan card.img -o recovered --repair`. The same command finds lost
recordings of other cameras. [How card scanning works](docs/format/card-carving.md).

## Privacy

FootageFix runs on your computer and never uploads your files. Your original file is only read,
never changed; every repair is a new file. The app's only network request is a check for a new
version: once a day (you can turn it off in Settings), and when you choose **Check for
updates…**. It downloads a small list of versions from this project's GitHub Pages site and sends
nothing about you or your files. Updates are installed only when you agree, and only if their
signature matches the key built into the app. The command-line tool makes no network requests.
The macOS app is signed and notarized by Apple. The Windows build is not code-signed yet. A repaired file does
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

Often, if the codec is H.264 or HEVC. Run `footagefix fix` with one healthy clip recorded on
the same device with the same settings. The result depends on the camera: check the [Supported formats](#supported-formats) table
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

## Questions

Ask in [Discussions](https://github.com/lelanddutcher/video-file-repair/discussions). They are public, so do not post private
file names or attach footage.

## Code signing policy

The Mac app is signed and notarized. The Windows app is not signed yet; we plan to apply to the
[SignPath Foundation](https://signpath.org/) for free signing. Who approves releases, how they are
built and what the app sends: [code signing policy](docs/code-signing-policy.md).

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
the `canon_repi` strategy. Both apps share one Canon engine, the `canon-dat` crate in the DATfix
repository. [untrunc](https://github.com/anthwlock/untrunc) (GPL-2.0) showed
that an index can be rebuilt from a healthy clip, and first documented Canon's `repi` layout.
FootageFix learned the format from that work; it contains no untrunc code. Its implementation
is independent and verified on real files.

## License and trademarks

MIT. See [LICENSE](LICENSE).

Not affiliated with or endorsed by Canon, Apple, GoPro, DJI, Sony, Panasonic, Insta360,
Blackmagic Design, Nikon or Fujifilm. Their names are trademarks of their owners.
