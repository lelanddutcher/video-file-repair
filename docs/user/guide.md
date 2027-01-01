# FootageFix user guide: how to repair a Canon `.DAT` file

> Most of this guide is about Canon `.DAT` files. For any other video (MP4, MOV, GoPro, DJI,
> iPhone, Insta360), start with [Repair any video](#repair-any-video).

## What to do right now

Do this first when a recording is lost or will not open. The app shows the same list: click
**What to do right now** on the first screen, at a file that could not be repaired, or in the
**Help** menu (**What to Do with a Damaged Card…**).

1. **Stop using the card.** Do not record on it. A new video can take the place of the lost one.
2. **Do not format it, and do not "repair" it.** If the camera or the computer offers that, say no.
3. **Copy the whole card** to your computer, and repair the copy. Keep the card as it is until you
   have your video. FootageFix never writes to a card: when the original is on one, the repaired
   file goes to the folder in Settings.

### If a file shows 0 bytes

The file is empty, so there is nothing in it to repair. The video may still exist.

- **The file is on your computer.** The copy may have failed. Look for the original on the card or
  the phone and copy it again.
- **The file is on the card.** The video can be on the card without its file. A normal copy leaves
  it out. Make an image of the card, which is a copy of every part of it, and search the image:
  - `footagefix scan` searches the image, for Canon `.DAT` recordings and, after version 0.3.1, for
    MP4, MOV and Sony `.RSV` recordings of other cameras. See
    [Recover a lost recording from a memory card](#recover-a-lost-recording-from-a-memory-card), which also
    shows how to make the image. The app itself does not have this search yet.
  - If it finds nothing: try [PhotoRec](https://www.cgsecurity.org), which is free. Save what it finds to
    another disk, never to the card. If a recovered video does not open, drop it on FootageFix.

If you can never film it again, ask a data recovery company before you try more tools.

## Repair any video

1. Open FootageFix. Drop the broken video on the window, or click to choose it. You can also
   drop a folder: FootageFix then repairs every video in it and lists how each one went.
2. FootageFix reads the file and says what is wrong, in one sentence. It only reads the file.
3. Some files lost the part that says how the video was recorded. For those, FootageFix asks
   for **a healthy clip from the same camera**, recorded with the same settings. Choose any short
   clip that plays. If a healthy clip is next to the broken file, FootageFix uses it by itself.
4. Press **Repair**. Each repair method shows its own progress line. **Cancel** stops the
   repair and deletes what it wrote.
5. The result shows:
   - a label: **Fully recovered**, **Recovered** with a note such as "ends early · last 3.3 s
     never saved" (the recording stopped before it was saved; everything in the file came back),
     or **Partly recovered**, with the reason (part of the recording inside the file is lost);
   - two pictures from the repaired video, from the middle and from the last group of frames
     (a black frame is passed over for the next keyframe);
   - how much was recovered, and a bar that marks any lost or damaged part;
   - **Show in Finder** (or **Show in Explorer**), **Play** and **Save as…**;
   - under **Details**, the score of every method FootageFix tried.

### Watch the result

Press **Play** (or the space bar on a selected file) to see and hear the repaired file inside
FootageFix, without opening another program.

- Marks on the time line show where the recording was damaged. The buttons below it start playing
  2 seconds before each place, so you can judge the repair there.
- "Preview, lower quality" on the picture means that this computer's built-in player cannot show the
  format (for example 10-bit 4:2:2 or ProRes). You then see a small copy at 12 pictures a second.
  The repaired file itself has the full quality. If a video looks wrong and the note is not there,
  press **Not playing properly?** to see the small copy.
- When more than one method gave a usable result, the button says **Play and compare**. Choose a
  result, look at the same moment in each, and press **Keep this one** to save that one instead. You
  can change it back until you start a new job or close the app; then the others are deleted. They
  are only made when the drive has room for them.

**Open** plays the file in your usual video player. Nothing is sent anywhere.

### Which frame rate?

Sometimes nothing in a broken file says how long each picture was shown. FootageFix then takes the
rate of a healthy clip, says that the timing is estimated, and asks **Which frame rate did you film
at?**. Play the repaired video first. If the sound drifts away from the picture, press the rate the
camera was set to. FootageFix makes a new file at that rate and keeps the first one.

### Report a result

A report helps FootageFix repair more kinds of files. Every file that failed, came back only in
part or is not supported has a **Report this…** button.

1. Click it. The window shows the whole report. It holds the result, the methods that were tried,
   and how the file is built (sizes, codecs, counts). It has no file or folder names, dates,
   places, serial numbers, picture or sound.
2. Untick **Say which camera made it** if you do not want to name the camera model.
3. Click **Copy and open the form**. Your browser opens an empty form on GitHub. Paste the text.

FootageFix sends nothing by itself. The form is public, so read it before you post it.

### A folder of many files

When you drop a folder, FootageFix looks inside every folder in it, at any depth: camera card
folders such as `DCIM/100CANON` and `PRIVATE/M4ROOT/CLIP` too. It leaves out system folders
(`.Trashes`, `.Spotlight-V100`, `.fseventsd`, `__MACOSX`, `$RECYCLE.BIN`,
`System Volume Information`), the `._` copies macOS writes on some drives, and folders that are
links to other places. If it cannot open a folder (no permission), it says so at the top of the
job and goes on with the rest.

**Repair as files are found** is on by default. Repairs start while FootageFix is still reading
the folder, so the **Recovered** count grows during the scan. The bar at the bottom shows the
reading and the repairs side by side. A file starts only when everything that can change its
repair is known: every file of its folder is read, and the clip question of its camera is
settled (see "When a file is ready to repair early" below). Turn the switch off in the footer,
or in Settings for new jobs, to read everything first and then press **Repair N**.

**Pause** keeps found files waiting; **Stop** also turns the switch off for this job. If
FootageFix closes in the middle, it reopens the job paused: files that were repairing start
again, and files already done are not repaired again.

#### When a file is ready to repair early

- Every file of its folder is read. A damaged file often takes its camera from the healthy files
  beside it, so its camera is final only then.
- While the folder list is still being made, no new file came from its folder for 2 seconds.
- If you chose a healthy clip for a camera, every file waits for the end of the reading: a file
  can still move into that camera's group.
- A file that a healthy clip would help waits for the end of the reading and the search for a
  clip. If the search finds one, the file waits for you: press **Use**, or **Repair N** to
  repair without it.

While files are still being read, half as many repairs run at once (at least one), so the
reading keeps its share of the computer.

The repaired video is a new file named `<name>_repaired.MP4`, next to the broken file. To save
somewhere else, click **Change…** before you press **Repair**. If the folder is read-only (for
example a locked card), FootageFix asks where to save before it starts.

### Move damaged files out of the way

When FootageFix is done, you can move the damaged originals to a folder of their own. Your folder then
holds only good clips, and the broken files are kept.

1. Click **Move damaged…** at the bottom, or choose **Job → Move Damaged Files…**. To move only some
   files, pick them in the list first and click **Move damaged…** in the bar that appears.
2. Choose which files go. Healthy files never move.

   | Files | Ticked at the start |
   |---|---|
   | Originals of recovered and partly recovered files. Their repaired files stay | Yes |
   | Files that could not be repaired | Yes |
   | Empty files: nothing was recorded in them | Yes |
   | Damaged files that are not repaired yet | No (yes when you picked them) |
   | Files FootageFix does not support or does not recognize. They may be fine: FootageFix cannot tell | No |

3. Check where they go. For the folder `Shoot` that is a new folder `Shoot_damaged` beside it, with
   the same folders inside. **Change…** takes another place. Then press **Move**.

Nothing moves unless you press that button, and never while files are read or repaired.

**Your files are safe.**

- A move changes where a file is, not what is in it.
- A file is never written over. If `A.MP4` is there already, the next one becomes `A-2.MP4`.
- A file that cannot move stays where it is. The window names it and says why.
- An original stays when its repaired file is not where FootageFix saved it.
- Nothing on a memory card moves, and nothing moves to one. Copy the card first. (A drive counts as a
  card when its top folder holds camera folders such as `DCIM` or `PRIVATE`. A mounted card image does
  too.)

**The same drive or another one.** On the same drive a file only gets a new place, at once. To
another drive it must be copied. FootageFix then writes the copy, reads it back from the drive (not from
the computer's memory), compares it with the original byte by byte, and only then deletes the
original. That takes about as long as copying the files and reading them once more. The window says so
before you start. **Stop**, a full drive or an error leaves the original where it is. When a drive
does not let FootageFix read a copy back, nothing moves there, and you read why. For a network
drive, the copy is read back from the server.

A file that is locked, or in a folder FootageFix may not change, stays where it is. If the computer stops
in the middle of a move, FootageFix puts things right the next time it starts: it deletes a half
copy, or finishes the move when the copy is complete. If it cannot delete the original then, both files
stay and FootageFix tells you.

**Put them back.** The line above the list says how many files moved. Click **Show or put back…**
there to see every file with its old and new folder, and press **Put back**. For one file, use **Put
back** in its details. When another file has its old name now, it stays, and you read why.

**Repair them later.** Moved files stay in the list, marked **Moved**, and you can repair or retry
them as before. FootageFix still looks for a healthy clip where the file came from, and saves the repaired
file there. This also works another day: open the `_damaged` folder in FootageFix. It knows the old
places from the text file `Moved by FootageFix.txt` in it, so keep that file.

What a move does not do:

- Small files that belong to a clip (`.THM`, `.XML`, `.LRV`) stay in the folder.
- Some cameras keep a list of their clips (AVCHD, XDCAM, P2, `M4ROOT`). In a copy of such a card, the list
  still names a moved file. FootageFix tells you, and does not change the list.
- A project in an editing app that uses a moved file asks you where it is.

### Private agent mode

You have many broken videos that you do not want to show anyone? An AI agent such as Claude Code can do
the repairs without seeing them. FootageFix sends it random ids, fixed words and rounded numbers, never a
name, a folder, a picture or a sound. You get the repaired files under their real names.

Click **Private agent mode** on the first screen, or choose **Job → Private Agent Mode…**. Choose your
folder, start, and copy the commands for the agent. FootageFix controls only what it sends itself: an agent
that can run commands could open your folder. So use the commands as FootageFix shows them, and read
[Let an AI agent repair your files without showing them](agent.md) before you use this with
sensitive videos.

### Settings

Click the gear in the title bar, or **Save to** in the footer, or press ⌘, (Ctrl+, on
Windows). Changes are saved at once.

- **Language**: English, Spanish, German or Japanese. **Same as the computer** (the default)
  follows the system's language; for any other system language the app shows English. Spanish,
  German and Japanese are machine translations: corrections are welcome (`CONTRIBUTING.md`,
  "Translations"). Logs, copied details and saved reports stay in English, so that anyone who
  helps you can read them.
- **Save repaired files**: next to each original (the default), or all in one folder.
- **New jobs**: **Repair as files are found** (on by default; see above).
- **Repairs at once**: 1 to 4. More is faster on fast drives. While files are still being read,
  half as many run.
- **While repairs run**: keep the computer awake (on by default), and a notification when a job
  of 30 seconds or more finishes (on by default). The Dock icon (macOS) or the taskbar button
  (Windows) shows the progress.
- **Preview cache**: how much space the preview frames and sound may use (500 MB by default),
  what they use now, and **Clear cache**.
- **Updates**: check for a new version once a day (on by default), and **Check for updates…**.
  The check asks GitHub for the list of versions; nothing about you or your files is sent. You
  choose whether to install. On macOS, **Check for Updates…** is also in the FootageFix menu.

### The walkthrough

The first time a folder is ready, a short walkthrough points at four things: the Strips, the
switch to the List, the inspector and the **Repair** button. Press **Next** to go on, or **Skip
tour** (or Esc) to close it. It does not start by itself again. To see it again, choose
**Help → Show Walkthrough**.

### Menus

| Menu | Items |
|---|---|
| File | Open Folder…, Open Recent, Add Files…, Show Output in Finder (Explorer), Export Report as CSV… or JSON…, Settings… (Windows; on macOS it is in the FootageFix menu), Close Window |
| Edit | Select All, Copy Details (the selected file's details, for a bug report), Find… |
| View | Strips, List, Denser Rows, Roomier Rows, Theme, Show or Hide Sidebar, Show or Hide Inspector, Actual Size, Zoom In, Zoom Out |
| Job | Repair All, Pause (Resume), Stop, Retry Failed, Move Damaged Files…, Private Agent Mode… |
| Help | Show Walkthrough, FootageFix User Guide, Report an Issue…, Check for Updates… |

Items that cannot act now are grey. For example, **Pause** works only while repairs run.
**Retry Failed** also reads again the files that could not be read.

### Keyboard

| Key | Does |
|---|---|
| ↑ ↓ | Select the next or previous file (on the barcode wall, ← → too) |
| Page Up, Page Down, Home, End | Jump |
| Tab, ⇧Tab | Go to the next or previous control |
| Enter | Go from the selected file to its details; Esc goes back |
| ← → | Change the tab, when one has the focus |
| Space | Play the selected repaired or healthy file; in the player: play and pause |
| Esc | Close the walkthrough, the settings, the picked files, then the details |
| ⌘O | Open a folder |
| ⇧⌘O | Add files |
| ⌥⌘R | Show the output in Finder |
| ⌘E, ⇧⌘E | Export the report as CSV, as JSON |
| ⌘W | Close the window |
| ⌘A | Pick every file shown (in a text field: select its text) |
| ⇧⌘C | Copy the selected file's details |
| ⌘F | Filter |
| ⌘1, ⌘2 | Strips, List |
| ⌥⌘=, ⌥⌘− | Denser or roomier rows in the Strips |
| ⌃⌘S | Show or hide the sidebar (Ctrl+Alt+S on Windows) |
| ⌥⌘I | Show or hide the inspector |
| ⌘=, ⌘−, ⌘0 | Zoom the window in, out, back to actual size |
| ⌘R | Repair every ready file |
| ⌥⌘P | Pause or resume |
| ⌘. | Stop |
| ⇧⌘R | Retry the failed files |
| ⇧⌘/ | The user guide (F1 on Windows) |
| ⌘, | Settings (Ctrl+, on Windows: File → Settings…) |

On Windows, use Ctrl instead of ⌘. Screen readers hear each file's name, outcome, length, loss
and camera, and when a job starts, pauses and ends. The outcome icons differ in shape as well as
colour, and the app follows the system's "reduce motion" setting.

On a Mac, Tab goes to every button only while **Keyboard navigation** is on (System Settings →
Keyboard). Option+Tab does the same without it.

In the Strips, each bar fills the row at its own length; the length is printed beside it.
**To scale** draws every bar on one time scale instead.

AVCHD files (`.MTS`, `.M2TS`), HDV (`.m2t`), `.ts` recordings, MXF, MKV, WebM
and AVI files need no healthy clip.
The new file is an MP4, or a MOV when the recording has uncompressed sound, MPEG-2 video or an
editing format. For MXF it is always a MOV.

FootageFix cannot repair some formats yet: ProRes RAW and others. It says so, and it links
to a form where you can offer a sample file.

For a Canon `.DAT` with every option, click **Canon .DAT with more options…** on the first
screen. For a deleted or 0-byte file, click **Recover from a memory card…**.

**Your Canon camera left a `.DAT` file instead of an `.MP4` because the recording was cut off: the
battery died, the card was removed, or the camera stopped with an error such as Err 70.** FootageFix
repairs that `.DAT` into a new `.MP4` you can play and edit, on your own computer, with no
re-encoding.

Your `.DAT` is only read. A repair never changes or deletes it. FootageFix is verified on the Canon EOS
R5 Mark II, EOS R5 and EOS R3. The [supported cameras](../../README.md#canon-dat-cameras) table
lists each mode and what it was tested with.

This guide covers:

1. [Before you start](#before-you-start)
2. [Repair with the app](#repair-with-the-app)
3. [Repair with the command line](#repair-with-the-command-line)
4. [Recover a lost recording from a memory card](#recover-a-0-byte-or-missing-dat)
5. [The recording date](#the-recording-date)
6. [Troubleshooting](#troubleshooting)
7. [Common questions](#common-questions)

## Before you start

- **Copy the card to your computer.** Copy the whole card folder, not only the `.DAT`. The healthy
  clips next to it can help the repair. Reading from the internal drive is faster and safer than
  reading from the card.
- **Keep the card as it is** until your video is back. Do not record on it or format it.
- **Check free space.** The repaired video is about as big as the `.DAT`.

Where to find the `.DAT`: in the folder where the camera saves its clips, usually under `DCIM`
(for example `DCIM/100CANON/`), or under `XFVC` for XF-HEVC S recordings. The name looks like the
camera's normal clips, for example `ABC12345.DAT` or `A_0012C345H010203_040506AB.DAT`.

## Repair with the app

### 1. Add the file

Open FootageFix. Drop the `.DAT` file into the window, or click the drop zone and choose it.


If the `.DAT` is 0 bytes, missing or deleted, click **Recover from a memory card…** instead. See
[Recover a 0-byte or missing `.DAT`](#recover-a-0-byte-or-missing-dat).

You can add several `.DAT` files at once. To repair everything on a card, click
**Choose the card folder** under the drop zone. FootageFix finds every `.DAT` on it.

FootageFix reads the file. For a large file this takes up to a minute. It then shows:

- **Camera**: the model, or a family guess such as "Canon EOS camera with PCM audio".
- **Contents**: video, sound, number of audio channels, timecode.
- **About … of video can be recovered**: the length FootageFix found.
- **Cut off at the end**: "Yes" means the camera stopped in the middle of a group. FootageFix leaves
  out that unfinished last moment, which is under one second.


### Advanced options

Each file has an **Advanced** section under its summary. Most people never need it.

- **Rotate**: turns the picture when it plays. Use it for a clip filmed with the camera on its
  side. Choose **90° clockwise**, **180°** or **90° counter-clockwise (270°)**. **None** keeps the
  orientation of the reference clip (upright with the built-in settings). Only a display flag is
  written; the video itself is not changed, so an editor can still undo it.
- **Keep the reference clip's camera metadata**: off by default. A healthy clip used for the video
  settings also holds its own thumbnail, camera and lens serial numbers, owner, dates and location.
  These describe that other recording, so FootageFix leaves them out. Turn this on only if you need
  them in the repaired file.


### 2. Video settings

FootageFix needs the camera's decoder settings to rebuild the video. By default it finds them for you.
It looks for a matching healthy clip in the `.DAT`'s folder (or the whole card, if the `.DAT` is on
a card). If no clip matches, it uses its built-in settings for your camera mode.

The step shows which source it chose, for example
"Using FootageFix's built-in settings for your camera. No clip needed." or
"Using the clip you chose: ABC12344.MP4."


To choose yourself:

- **Choose a clip…**: pick one healthy `.MP4` from the same camera, recorded with the same
  resolution, frame rate and sound settings. A clip shot just before or after is best.
- **Search a folder…**: FootageFix checks every clip in that folder and its subfolders, and lists
  why each one does or does not fit.
- **Try without a reference** or **Use built-in settings instead**: use the built-in settings
  only.
- **Choose automatically**: go back to the default.

A clip you choose always wins over the built-in settings. If only its video fits, FootageFix uses its
video settings and rebuilds the audio and timecode tracks. It tells you when it does this.

Sometimes FootageFix turns a clip away because its frame rate or recording mode seems to differ
from the `.DAT`. That check can be wrong, for example when FootageFix had to guess the `.DAT`'s
frame rate. When a repair fails for that reason, the file's details show **Use this clip
anyway**. Press it only if you know the clip was recorded on the same camera in the same mode.
FootageFix still checks every frame against the clip. On the command line, add `--use-anyway`
to `--reference <clip.MP4>`.

### 3. Save and repair

By default the repaired video goes next to the `.DAT`, named `<name>_repaired.mp4`. FootageFix never
replaces an existing file; it adds `(2)`, `(3)` and so on. To pick another place, choose a folder
or a file name in step 3.

Press **Repair**. The progress bar shows the three steps: checking the settings, reading the video
frames and writing the repaired video. You can stop at any time. A stopped repair leaves no partial
file behind.


When it finishes, FootageFix shows "Your video is repaired." and the recovered length. Click
**Show in Finder** (macOS) or **Show in Explorer** (Windows) to find the file.

Open **Details** under the result to see:

- the recording time written into the file, and where it came from (see
  [The recording date](#the-recording-date));
- the rotation, when you chose one;
- what FootageFix left out from the reference clip for privacy;
- technical notes, for example how much of an unfinished last moment was dropped.


### Leftover files from a stopped repair

If FootageFix or your computer stopped during a repair, a hidden unfinished file may be left in the save
folder. FootageFix finds these and offers to delete them ("Found 1 unfinished file …"). They cannot be
played. Deleting them is safe.

## Repair with the command line

The command is `footagefix`. Each command prints plain words first and the technical detail below.
Add `--json` to any command for newline-delimited JSON events.

### See what is in a `.DAT`

```sh
footagefix inspect ABC12345.DAT
```

It lists the streams, the sample counts, an estimate of the duration and whether the file is cut
off.

### Repair

```sh
footagefix repair ABC12345.DAT
```

This writes `ABC12345_repaired.MP4` in the current folder. Without a reference option, FootageFix
first tries the clips in the `.DAT`'s own folder, then its built-in settings.

| Option | What it does |
|---|---|
| `--reference <clip.MP4>` | Use this healthy clip from the same camera. It always wins over the built-in settings. |
| `--reference-dir <folder>` | Search this folder, 3 levels deep, for a matching camera-original clip. Re-encoded files are skipped. |
| `--use-anyway` | With `--reference`: use the clip even when the frame-rate or recording-mode check turns it away. Every frame is still checked. |
| `--builtin` | Use the built-in settings only. |
| `-o, --output <file>` | Where to write the MP4. |
| `--force` | Replace the output file if it exists. |
| `--rotate <degrees>` | Turn the picture clockwise when it plays: 0, 90, 180 or 270. Default: the reference clip's orientation (upright with the built-in settings). |
| `--keep-reference-metadata` | Copy the reference clip's own metadata (thumbnail, serial numbers, owner, dates, location). Off by default. |
| `--stop-on-read-error` | Stop at the first unreadable part of a failing card instead of skipping it. |

Examples:

```sh
footagefix repair ABC12345.DAT --reference ABC12344.MP4 -o ~/Movies/ceremony.MP4
footagefix repair A_0012C345.DAT --reference-dir /Volumes/EOS_DIGITAL
```

### List the built-in settings

```sh
footagefix profiles
```

Each profile holds decoder settings only: no video, thumbnails or location data.
`footagefix profiles harvest <folder>` builds a new set from your own healthy camera clips.

### Remove leftovers from a stopped repair

```sh
footagefix clean            # list hidden unfinished files in the current folder
footagefix clean ~/Movies --yes   # delete them
```

## Private diagnosis

Use private diagnosis when you want help with a broken file but do not want to share the file or
its details. The report shows how the file is built. It does not show what the file holds.

```sh
footagefix diagnose --private CLIP0001.MP4
footagefix diagnose --private ~/Desktop/broken-clips
footagefix --json diagnose --private ~/Desktop/broken-clips
```

You can give one file or a folder. With a folder, FootageFix looks at each video file in it, the
same files that `footagefix fix <folder>` repairs. Subfolders are not searched.

Private diagnosis reads only the paths that you give. It never reads the current folder, the
folders next to your file or the rest of the card, unless you give them. A normal repair looks
for a healthy clip from the same camera in those places. In private mode:

- When you give a folder, FootageFix can use a healthy clip in that folder (or in its
  subfolders) for the camera's settings.
- When you give one file, FootageFix uses only that file and its built-in camera settings.
  To let it use a healthy clip, put the clip and the broken file in one folder and give the
  folder.

### What the report shows

- A short id for each file, for example `ee088d61`. The id is a hash of the file's path. It is
  the same for one file during one run, and it changes in the next run.
- The type of file (MP4, MOV, Canon `.DAT` and others) and its size in bytes.
- The boxes at the top of the file, with their offsets and sizes, and which needed boxes
  (`ftyp`, `moov`, `mdat`) are present or missing.
- The tracks: codec code, sample counts, durations and timescales.
- The codec settings: codec, profile, picture size, frame rate, chroma, bit depth, sample rate
  and channels.
- The brand codes from the `ftyp` box, for example `XAVC` or `CAEP`. A brand code is a
  four-letter code at the start of the file. Some codes name a file format (`isom`, `mp42`,
  `qt  `). Others name a camera maker: `CAEP` is Canon, `XAVC` is Sony. The report keeps them
  because they decide which repair method fits. To hide the maker, use `--strict` (below).
- `????` in place of any four-letter code that FootageFix does not know. Such a code comes from
  the file, so it could spell part of a name.
- Where the usable data stops, as a byte offset and a percentage of the file.
- The likely cause, in one fixed sentence.
- Which repair methods apply.

Add `--json` to get the same report as one JSON object.

### What the report never shows

- File names, folder names or paths.
- Camera names, models or serial numbers. (A brand code can show the camera maker; see
  `--strict`.)
- Dates, times, location (GPS) or the name of the program that wrote the file.
- Any other metadata value, and any picture or sound.

Private diagnosis does not decode the video. It does not make thumbnails and does not read the
sound. It never runs ffmpeg or ffprobe, even when they are installed. It only reads the file.

Before you share a report, read it. Make sure that it contains nothing you want to keep
private. The sizes and lengths are exact. Somebody who already has the same file, for example a
published clip, can recognize it by them.

### Hide the camera maker: `--strict`

```sh
footagefix diagnose --private --strict CLIP0001.MP4
```

With `--strict`, the report replaces each brand code that names a camera maker with the words
`camera brand code present`. The format codes stay, for example `isom`, `mp41`, `mp42`, `iso2`,
`avc1`, `hvc1` and `qt  `. The text report then shows, for example:

```text
  brand: camera brand code present (compatible: camera brand code present, 'mp42', 'iso2')
```

The JSON report has `"strict": true`, and the brand fields hold the same words. The person
who helps you may then ask which camera made the file, because the maker's code decides the
repair method. `--strict` works only with `--private`.

### Repair as well

```sh
footagefix diagnose --private --repair ~/Desktop/broken-clips
```

With `--repair`, FootageFix also repairs each file. It writes the result as a new file next to
the original, named `<name>_repaired.MP4`. It never changes the original. It never replaces a
file that already exists: if the new name is taken, the report gives the error
`output_exists` and the file is left alone. The repair does not use ffmpeg to check the
result.

The report gives only the id, the outcome, the repair method, the score and the numbers
(frames, seconds, tracks). It gives no names and no paths. The repair reads only the paths
that you gave, as above. It does not check the result in QuickTime Player or Windows Media
Player, and it does not ask the computer for its processor name.

### Let an AI agent do the work

The report above is for people who help you. To let an AI agent repair a whole folder without
seeing names, paths or contents, use [agent mode](agent.md), in the app or on the command line.

<a id="recover-a-0-byte-or-missing-dat"></a>

## Recover a lost recording from a memory card

A file of 0 bytes holds no video, and some cards show no file at all after a cut. A deleted recording,
or one from before the card was formatted, is not in the list either. The recording is often still on the
card, outside any file. FootageFix can search the whole card and find it by its content, with the command
line (`footagefix scan`).

- **Canon `.DAT`:** tested with real recordings.
- **Other cameras** (GoPro, DJI, Sony, Insta360, dash cameras: MP4, MOV, `.RSV`), after version 0.3.1:
  tested only on card images that we built. An unfinished recording needs a healthy clip of the same settings
  on the card. If the card has none, record one with the same settings **on another card** and search again with
  `footagefix scan card.img -o recovered --repair --reference clip.MP4`. Without such a clip FootageFix often cannot
  tell where the recording ends, so it saves nothing and names the place.

### 1. Stop using the card

Do not record on it, format it, or let the computer or camera "repair" it. Each write can overwrite
your video.

### 2. Search the card with the app (Canon only, not in current versions)

The screens below are from the first versions. The app does not have them now; use step 3.

Click **Recover from a memory card…** on the first screen. If you added a 0-byte `.DAT`, FootageFix
shows "This .DAT file is empty" with a **Scan the memory card for this recording…** button; it
opens the same screens and tells you which file it is looking for.


Choose how to read the card:

- **Choose a card image** (recommended): a raw image you already made (`.img`, `.dmg`, `.dd`).
- **Make an image of the card**: FootageFix copies the whole card into one file on your computer,
  then searches the copy. Nothing is written to the card. On a Mac this asks for your password,
  because only administrators may read a whole card.
- **Scan the card directly (advanced)**: faster, but the card is read again for every scan.


FootageFix lists each recording it finds: the name it had on the card (when the card's file list
still knows it), a badge such as **Deleted** or **0-byte file on the card**, the camera, the length
and whether it is in one piece. Choose where to save, then press **Repair all**. FootageFix copies
each recording off the card into that folder, repairs it with the normal flow, and uses finished
clips from the same card for the video settings when they fit.


A recording keeps its original name, also when its card entry has 0 bytes: FootageFix matches the
entry by the start time in its name (or its creation time) against the recording's timecode. The
repaired video then gets its date from that name or from the card's file list, not from the time
of the scan.

### 3. Or use the command line

Make a raw image first. The scan only reads, but an image protects you if the card fails during a
second read.

**macOS, Disk Utility:**

1. Insert the card. In Disk Utility, choose **View > Show All Devices**.
2. Select the card **device** (the top line, not the volume under it).
3. Choose **File > New Image > Image from "…"**.
4. Set **Format** to **DVD/CD master** (or **read/write**). Compressed images do not work.
5. Save it to a drive with enough free space (as large as the card).

**macOS, Terminal:**

```sh
diskutil list                                 # find the card, for example disk4
diskutil unmountDisk disk4
sudo dd if=/dev/rdisk4 of=card.img bs=4m status=progress
```

Check the disk number twice. `dd` reads from `if=` and writes to `of=`.

**Windows:** use a raw imaging tool, for example HDD Raw Copy, or `dd` in Git Bash. The card is a
device such as `\\.\PhysicalDrive2`. Save a raw image (`.img`), not a compressed one.

**Linux:** `sudo dd if=/dev/sdX of=card.img bs=4M status=progress conv=noerror,sync`. For a
failing card, use `ddrescue`.

Then scan the image:

```sh
footagefix scan card.img                          # report only
footagefix scan card.img -o recovered             # save each recording as a file
footagefix scan card.img -o recovered --repair    # also repair each one to an MP4
```

Saved recordings keep their name from the card (`ABC12345.DAT`) when it is known. Otherwise, or
when two recordings would get the same name, they are named `recovered_<offset>` with the ending of their
kind. FAT32 cards lose the first letter of a deleted file's name; it is shown as `_`.

For each recording of another camera, the report says why it was missing and what is not certain: a part that
newer files took, a place where two pieces were joined without proof, an end behind which other data
follows, or a name that may be an older file's. Look at those places in the result. All deleted recordings on the card are listed, old ones too.

`--repair` uses finished clips from the same card as references, then the built-in settings.

| Option | What it does |
|---|---|
| `--reference clip.MP4` | A healthy clip of the same camera and settings, for recordings that no clip on the card fits. Not used for Canon `.DAT`. |
| `--clips` | Also save every finished Canon clip found, including deleted ones. |
| `--fragments` | Also save pieces of recordings whose start is gone. |
| `--no-stitch` | Do not join recordings that the card split into pieces. |

`<offset>` in a file name is the byte position on the card where the recording starts.

The scan finds a recording only while its data has not been overwritten. A card that was formatted with
full erase, or that cleared its deleted data by itself, has nothing left. On a card that was filled and partly
deleted many times, a recording can lie in many small pieces; the scan then stops where it can no longer
tell which piece belongs to it. It cannot find Canon `.DAT` recordings from the EOS R or M50 Mark II, nor
AVCHD, MXF and AVI recordings. It reads raw images and exFAT/FAT32 cards; convert a compressed
`.dmg` first with `hdiutil convert -format UDTO in.dmg -o out`. Full details:
[card scanning](../format/card-carving.md).

If FootageFix finds nothing, a general recovery tool such as [PhotoRec](https://www.cgsecurity.org)
may still help. Open the video files it finds in FootageFix.

## The recording date

A repaired file carries the time the recording started, so editors and photo apps sort it
correctly. A `.DAT` holds no date of its own, so FootageFix takes it from the first of these that it
has. The result's **Details** (and the command line's `recorded:` line) say which one:

| Details says | Where the time comes from |
|---|---|
| Recording time from the file name | A Canon file name that holds the date and time, such as `A_0002D054H010203_040506C0.DAT` (21 December 2024, 13:40:42). |
| Recording time from the memory card's list of files | Card recovery only: the time the camera created the file, from the card's file list. |
| Recording time from the camera's timecode, with the date from the file's date | The timecode gives the time of day; the `.DAT`'s own file date gives the day. |
| Recording time estimated from the file's date | The time the `.DAT` was last saved, minus the recording's length. |
| Recording time unknown | Nothing gives a time. Set the date in your editor. |

A camera with a wrong clock, or a timecode preset to another value, gives a wrong date. A `.DAT`
copied with a tool that does not keep file dates also loses the day. Fix the date in your editor.

## Troubleshooting

Each error in the app has a title, what happened, and **What to do**. **Copy details** copies the
technical text for a bug report. The command line prints the same words.

### This .DAT file is empty

The `.DAT` holds no recording data. The camera created the file but never saved the video into it.
Click **Scan the memory card for this recording…** and follow
[Recover a 0-byte or missing `.DAT`](#recover-a-0-byte-or-missing-dat).

### FootageFix can't read this recording yet

The video settings fit, but the camera arranged the video inside the `.DAT` in a way FootageFix does
not understand yet. This is a gap in FootageFix, not a problem with your clip, so another clip will not
help. Keep the `.DAT` unchanged. Click **Report this recording…** (or open the
[report form](https://github.com/lelanddutcher/video-file-repair/issues/new?template=unreadable-recording.yml))
and paste the text from **Copy details**.

### This file can't be repaired

The file has no Canon recovery index. Check that it is the `.DAT` from a Canon camera card, and
that it copied completely.

### This isn't a Canon camera .DAT

The file is from a Video CD, a DVD recorder or another device. These `.dat` files are not broken.
Open them in VLC, or rename an MPEG one to `.mpg`.

### This camera's .DAT can't be repaired yet

The file comes from a Canon camera that writes no recovery index, such as the EOS R or M50 Mark II.
Keep the `.DAT` unchanged and
[share a sample](https://github.com/lelanddutcher/video-file-repair/issues/new/choose) so a later
version can support it.

### FootageFix needs a healthy clip from this camera

FootageFix has no built-in settings for this mode. Choose one clip that plays normally, from the same
camera, with the same resolution, frame rate and sound settings. Then please send a camera report so
the next version includes this mode.

### FootageFix needs a healthy clip to be sure

More than one set of built-in settings fits, and the video alone cannot tell which is right.
Choose a healthy clip from the same camera and mode.

### The clip doesn't match this .DAT

The clip was recorded with different settings. The screen lists each difference. Choose another
clip from the same camera and mode, or repair without a clip.

### No matching clip found

None of the clips in the folder was recorded with the same settings. The screen lists why each one
was skipped. Choose a clip from the same camera and mode, or use the built-in settings.

### The healthy clip can't be read

The clip does not open as a video. It may be damaged or still copying. Choose a clip that plays.

### A file with that name already exists / That would overwrite the original

FootageFix never replaces files and never writes to the `.DAT`. Choose another name or folder.

### The save folder is gone

The save folder was removed or the drive was disconnected. Choose another place to save.

### Not enough free space / The disk is full

The repaired video needs about as much space as the `.DAT`. Free up space or save to another
drive. If the disk filled during the write, FootageFix removed the partial file.

### No permission

FootageFix cannot read or write in that place. A locked card or a read-only folder causes this. Choose
another folder. On a Mac, check **System Settings > Privacy & Security > Files and Folders**.

### File not found

The card or drive was removed. Reconnect it and add the file again.

### The file ended early

The file is shorter than expected. It may still be copying. Wait for the copy to finish.

### The card or disk reported a read error

Part of the file could not be read. Copy the `.DAT` to your computer's internal drive first (a
card recovery tool can help), then repair the copy.

### A disk error stopped the job

The operating system reported a read or write error. Check that the card or drive is connected and
has free space, then try again.

### This is a folder

You dropped a folder where FootageFix expected a `.DAT`. Drop the `.DAT` itself, or use
**Choose the card folder**.

### No .DAT files were found there

The folder you chose has no `.DAT` files. A `.DAT` is what a Canon camera leaves when a recording is
cut off. If the card shows none, see [Recover a 0-byte or missing `.DAT`](#recover-a-0-byte-or-missing-dat).

### Stopped

You stopped the repair. No partial file was left. Press **Repair** to start again.

### Something went wrong inside FootageFix

This is a bug. Click **Copy details** and paste the text into a
[bug report](https://github.com/lelanddutcher/video-file-repair/issues/new/choose).

### The repaired file shows the wrong date

See [The recording date](#the-recording-date) for where the date comes from. **Details** under the
result says which source FootageFix used. FootageFix never copies the reference clip's dates, thumbnail,
serial numbers or location unless you turn on **Keep the reference clip's camera metadata** (or
pass `--keep-reference-metadata`).

## Common questions

### How do I open a `.DAT` file from my Canon camera?

You cannot open it directly. Repair it with FootageFix, then open the new `.MP4`. Renaming the `.DAT`
to `.MP4` does not work, because the file's index is missing.

### My battery died while recording. Can I get the video back?

Usually yes. The `.DAT` holds everything up to the cut. FootageFix leaves out only the unfinished last
moment, which is under one second.

### I removed the card while recording. What now?

Put the card in your computer and look for the `.DAT`. If it has a size, repair it. If it is
0 bytes or missing, follow [Recover a 0-byte or missing `.DAT`](#recover-a-0-byte-or-missing-dat).
Do not record on the card until your video is back.

### Does FootageFix upload my video?

No. It runs on your computer and works without an internet connection.

### Is FootageFix free?

Yes. It is free and open source under the MIT license, with no trial, watermark or size limit.

### Which editors open the repaired file?

Repaired files open in QuickTime and DaVinci Resolve 21.2 with all tracks and the camera's
timecode. Premiere Pro and Final Cut Pro are not tested yet.

Not affiliated with or endorsed by Canon Inc. Canon and EOS are trademarks of Canon Inc.
