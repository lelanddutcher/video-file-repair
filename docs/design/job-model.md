# The job model

Status: built for M1 of the "Strips + List" interface (2026-12-02).

## Terms

- A **job** is one set of dropped files and folders that FootageFix repairs together. There is one
  active job at a time.
- The **back-end** is the Rust program inside the desktop app (`app/src-tauri`). It owns the job.
- The **page** is the app's user interface. It is Rust too, compiled to WebAssembly (`app/ui`),
  and runs in the app's web view. It keeps a copy of the job, built from events.
- The **contract** is the `job-protocol` crate (`app/protocol`). Both sides depend on it, so a
  field cannot mean one thing on one side and another thing on the other. A change to it breaks
  the build of both sides until both agree.

## What happens to a file

```
dropped / found ─▶ Reading ─▶ Ready ─────────▶ Waiting ─▶ Repairing ─▶ Recovered
                 ▲      │       NeedsClip ──┘ (with a clip)             ├▶ Partly
                 │      │       Unsupported, Empty                      └▶ Failed
                 │      ├▶ Healthy
                 └──────┴▶ Not read (drive did not answer; read again later)
```

| Status | Meaning | Set by |
|---|---|---|
| Reading | Found; the diagnosis has not finished | the walk, or a new clip |
| Not read | The drive did not give the file's bytes (it timed out, the volume was unmounted, no permission). Not a verdict: it holds no phase back, is read again by itself up to 3 times when the file can be reached (every 30 s), and with Read again or Retry | the diagnosis |
| Ready | Diagnosed and repairable | the diagnosis |
| Needs clip | Repairable only with a healthy clip from the same camera | the diagnosis |
| Unsupported | A format or damage FootageFix cannot repair yet, data it does not recognize, not a video. It says nothing about damage: the file may be fine | the diagnosis |
| Empty | Nothing was recorded into the file, for sure: no bytes, only zeros, or a file header (at most 4 KB, no index) and only zeros after it. The diagnosis read every byte (`diagnose/empty.rs`) | the diagnosis |
| Healthy | Nothing to repair | the diagnosis, or a repair that found nothing to do |
| Waiting | In the repair queue | Repair, Retry, a restart |
| Repairing | Being repaired; the row shows a percentage | a repair worker |
| Recovered | Everything the file holds came back. A recording that stopped before it was saved adds a note to the row ("ends early · last 3.3 s never saved") | the repair |
| Partly | Recorded data inside the file is lost: a damaged stretch, a track left out, frames that do not decode | the repair |
| Failed | The repair produced nothing | the repair |

A file being read never shows a verdict: the inspector of a Reading file shows no saved
detail (an earlier read, or an earlier job's file with that id), and ids keep counting after
New job. A first-frame decode check that times out on a busy computer says nothing (it used
to read as "does not decode").

The score out of 1000 is internal: it ranks the methods tried, and a number such as 999 means
nothing more to a reader than the label already says. It is not shown in the list or the
inspector. The inspector's outcome card shows the label, the recovered and lost lengths, and
"What was checked" (frames that decode, sound in step, keyframes in place); the Methods tab
says each method was Checked, Rejected, Failed or Skipped. The number is in the Log, "Copy
details" and the JSON export. It rates what is in the repaired file, so time that was never
saved does not lower it: a cut-off recording can be Recovered with a score of 1000.

### Lost spans

Each finished row carries `spans`: where time is missing, in seconds of the recording, with a
kind (`cutoff`: the end was never saved; `damaged`: recorded data inside the file is lost) and
flags (`audioOnly`, `held`). `recording` is the whole recording's length when it is longer than
what came back. The Strips view draws the bar `recording` long and hatches each span at its
place. The engine's `Loss.kind` and `Loss.span` are the source (`docs/design/pipeline.md`).

## Threads

All job work runs on plain threads at low priority (the macOS "utility" class, Windows background
mode), never on the window's thread.

| Thread | How many | Does |
|---|---|---|
| walk | one per drop | Walks dropped folders with the `ignore` crate's parallel walker. No depth or file limit. Streams found videos into the job in batches. Folders it cannot open are counted and named in the job notice. |
| diagnose | half the cores, 1 to 4 | Reads each found file (`pipeline::diagnose_and_plan`, about 1 s). Groups it by camera. |
| repair | 4, of which "repairs at once" (1 to 4, default 2) may work; while the scan runs, half of that (at least 1) | Plans the output, runs `pipeline::fix`, records the result. |
| events | 1 | Sends changes to the page at most 10 times a second and writes the job file. Every 250 ms it also refreshes "the scan runs" and queues settled files ("Repair as files are found", below). |
| clips | 1 | After reading finishes, searches once for a healthy clip for each camera group that wants one (below). |
| previews | 2 (1 while repairs run) | Makes preview frames for rows on screen, newest request first (`job/media.rs`). ffmpeg runs at background priority. |

Workers wait on one condition variable. Pause stops repair workers from taking new files; files
in work finish. Stop empties the queue (waiting files go back to Ready) and cancels files in work
(the engine deletes what it wrote).

## Repair as files are found

A job can repair each file while the scan (the walk and the diagnosis) goes on. The setting
`Settings::repair_as_found` (on by default) is copied into the job when the job begins
(`Job::auto_repair`, saved with the job). The footer shows it as a switch, **Repair as files
are found**, while files are still being found; changing it there changes this job and the
default for new jobs (`job_set_auto`). **Stop** turns it off for the job. A saved job from
before this setting has no `autoRepair` field and stays manual.

When it is on, the event thread runs `Job::auto_queue` at most every 250 ms after a change (a
diagnosis, a walk batch, the end of a walk or a clip search) and, while a walk runs, on every
tick. It queues each **Ready** file that is **settled** (`Job::settled`):

1. **Its folder is read.** No file of its folder is Reading. The camera step
   `fingerprint::adopt_from_siblings` runs for a folder each time one of its files is read, so a
   file's camera group is final for its folder only when all of them are.
2. **Its folder is quiet.** While a walk runs, no file was added to its folder for 2 s
   (`SETTLE_QUIET`): the walk may still be listing that folder.
3. **No chosen clip can change it.** While the scan runs and any camera group has a clip, no
   file settles. The job-wide step `fingerprint::adopt_by_signature` can still move a file
   into another group, and the repair uses the group's clip.
4. **Its clip question is closed.** A file a clip would help (`FileRec::wants_clip`) waits
   until the scan ends and its group's clip search has run. If the search found a clip, the
   file stays Ready: using it is the person's choice ("Use", then the file repairs; or
   "Repair N" without it). A group that has a clip has nothing to wait for.

A file is never queued twice: `Job::enqueue` skips files that are Waiting or Repairing, and
only Ready files are auto-queued. A file is never repaired before its diagnosis is final: a file
being read is Reading, never Ready. Files that "Retry with a clip" queues itself
(`queue_when_read`) are left to it.

Sharing the computer: all threads run at low priority. While the scan runs (`Job::scan_busy`),
repairs use half the "repairs at once" slots, at least one, so the readers keep theirs.

Counts: the queue's run does not start over when it empties during the scan, so "done / total"
grows with the files found. A **Pause** holds while files are still being found (the next file
found waits); it ends with Resume. Progress: the bar at the bottom shows the scan (Indexing,
then Reading) and, beside it, the repairs (done of queued, recovered). Crash-resume: the job
file carries `autoRepair`. A reopened job reads its Reading files again, queues its Waiting and
cut-off files once (paused, as before), walks again a walk that did not finish (files already
in the job are not added twice), and goes on queueing settled files.

`FOOTAGEFIX_DEV_SLOW_MS` (or `FOOTAGEFIX_DEV_DIAG_MS` alone) also pauses before each
diagnosis, so the overlap can be watched; the
`duringScan` autorun (`app/ui/shell/src/dev.rs`) takes the screenshots.

## Events

The page calls `job_subscribe` with a Tauri `Channel`. The back-end then sends:

1. `Snapshot { job, files }`: the job view and every row. Sent on subscribe, after "new job" and
   after a cancelled scan removes files.
2. `Changed { job, files }`: only the rows that changed since the last event, at most every
   100 ms. Workers never send; they mark rows dirty. 2,000 files finishing at once still make 10
   messages a second.

`job` is a small `JobView`: the phase (empty, scanning, ready, repairing, done), scan counts,
queue progress with time left, the healthy-clip slot of each camera group, one notice line, the
settings and the folder "Show in Finder" opens.

## Commands

| Command | Does |
|---|---|
| `job_subscribe(onEvent)` | Starts the event stream |
| `job_add_paths(paths)`, `job_choose(folders)` | Adds a drop, or opens the system dialog |
| `job_cancel_scan` | Stops the walk; unread files leave the job |
| `job_start`, `job_pause`, `job_resume`, `job_stop`, `job_retry(ids)` | The queue |
| `job_set_auto(on)` | "Repair as files are found" for this job, and the default for new jobs |
| `job_set_clip(camera, clip)` | Uses a clip for a camera group (the slot's "Use"). Files of the group that need or want one are read again with it; failed files, and files a clip helps that came back in part, repair again |
| `job_use_clip(camera, path)`, `job_choose_clip(camera)` | Checks a dropped or chosen clip against the group and uses it only when it fits; returns `ClipCheck { ok, why }` |
| `job_retry_with_clip(ids)` | Asks for one clip, checks it against each camera group of the chosen files, uses it where it fits and repairs those files again |
| `job_action(id, action)` | Runs a button the inspector offers for one file (`FileDetail::actions`). For example `use_clip_anyway:<n>` ("Use this clip anyway" below) or `put_back` |
| `job_move_plan(ask)` | What "Move damaged files" would do with these kinds, files and folder; moves nothing |
| `job_move(ask)`, `job_put_back(ids?)`, `job_move_stop` | Moves files out of the way, or back; answers at the end with `MoveReport` (how many moved, which stayed and why). Progress is in `JobView::moving` |
| `job_moved`, `job_move_folder` | The moved files with both places; the folder dialog |
| `job_clear` | A new, empty job (refused while repairs run) |
| `job_export(format, ids?)`, `job_export_to(format, path, ids?)` | CSV or JSON report of every file, or of the chosen ones, written by the back-end |
| `file_detail(id)`, `file_previews(id)` | The inspector; its two frames are made on request, after the repair |
| `thumbs_subscribe(onEvent)`, `thumbs_request(ids)`, `thumbs_cancel(ids)` | Preview frames for the strips: `ThumbEvent::Ready { set }` or `None { id }`. Frames are served at `thumb://localhost/<key>/<i>` (`http://thumb.localhost/…` on Windows) |
| `player_open(id)`, `player_segment(id, which, part)`, `player_keep(id, which)`, `player_close` | The player: see "The player" below |
| `file_waveform(id)` | The sound's peaks for the detail band and the hero |
| `reveal`, `reveal_many(ids)`, `open_file` | Show in Finder or Explorer (one window for several files); open with the default app |
| `settings_get`, `settings_set`, `settings_choose_folder` | Output place and repairs at once |

## Where outputs go

The person's setting, default **next to the original**, as `<name>_repaired.mp4`, then
`<name>_repaired-2.mp4`. An existing file is never replaced. When the original's folder cannot
take the file, it goes to the fallback folder (the one chosen in Settings, or `Movies/FootageFix`)
with a one-line notice. The reasons: the folder is read-only, it is on a camera memory card (the
top of a drive with `DCIM`, `XFVC`, `PRIVATE` or `CONTENTS`; FootageFix never writes to a card it
is rescuing), it is FAT32 and the file would be 4 GB or more, or the drive lacks the space. The
rule is the same as DATfix's (`engine/output.rs`).

Each output is planned when its repair starts, so the space checks are current. Two repairs never
get the same name: names in work are held in a shared set.

## Moving damaged files

"Move damaged files" (`job/moving.rs`, `job/relocate.rs`; the page's `moving.rs`) takes damaged originals
out of a folder and can put them back. It changes where an original is, never what is in it.

**When.** Only on the person's command, and only in the phases Ready and Done. While it runs
(`Job::moving`) no worker takes a file, "New job" is refused, and closing the app stops it.

**Which files** (`MoveKind`, one kind per status, so the window and the row say the same). Recovered,
Partly, Failed and Empty files are chosen at the start: they are damaged for sure. Ready and Needs clip can be added. Unsupported can be added too, but is never chosen for the
person: FootageFix does not know whether a RAW recording it cannot read is damaged. Healthy and Not
read files never move. A Recovered or Partly original moves only while its repaired file is there.

**Where to.** `<name>_damaged` beside the dropped folder, with the same folders inside. Beside, not
inside: a folder dropped again, or imported into an editing app, must not hold the damaged files. Beside is
also the same drive. When nothing can be made there (the top of a drive, a parent that takes no files) it is
inside. In a folder the person chose, the same `<name>_damaged` is made.

**Cards.** A file on a camera card, or on a card image that is open as a drive, stays
(`output::card_root`, and `M4ROOT`, `AVCHD`, `XDROOT` or `BPAV` at the top of a drive). In a copy of a card
that has a clip list, files can move, and the window says that the list will still name them.

**One file** (`relocate`):

1. It must be an ordinary file of the size that was read. A link stays.
2. The new name is claimed with an empty file, made only if there is none. `rename` on macOS and Linux
   replaces silently; so it only ever replaces that empty file. A taken name gives `<stem>-2.<ext>`.
3. A line goes into the record (below) and is flushed.
4. Same drive: `rename`. Another drive, only after the window said so: check that the original can be
   deleted later (not locked, its folder takes changes), copy to a hidden name, flush, read back **from
   the drive**, compare every byte with the original, give it the claimed name, flush, delete the
   original. If the drive refuses that (no permission, locked, in use), the copy goes. On any other error
   nobody knows whether the original is deleted: a network drive can lose the answer and still show the
   file. Then both stay, and the next try ends the move.
5. On every other error and on Stop, the claimed name and the copy are deleted and the original stays. One
   exception: when nobody knows whether a `rename` was done, the claimed name stays too, because it can be
   the moved file. The next start clears it when it is empty and the original is there.

**Reading from the drive** (`job/drive.rs`). After a write, a normal read gives back what is in the
computer's memory, not what the drive kept. macOS and Linux: the pages are dropped (`msync` with
`MS_INVALIDATE`, `posix_fadvise` with `DONTNEED`) and `mincore` must say that none is left. `F_NOCACHE` on
the reader alone is not enough: it still uses pages that are in memory. Windows:
`FILE_FLAG_NO_BUFFERING`. When it does not work on a drive, the first block already shows it, and the file
stays. The tests change the bytes of a mounted image below its file system (APFS, exFAT, ext4, FAT).
Windows does not allow that, so its test asks the drive's own counter how many bytes it read.

**The record** (`footagefix_core::moved`) is `Moved by FootageFix.txt` in the `_damaged` folder: one JSON
line per file with its place there and its old place, relative when both folders are neighbours. It is
in the folder, not in the app's data, because three readers need it: undo, also in a later job; a
person; and the engine. `nearby_clips`, `template_clip` and the Canon strategy look for healthy
clips around the old place (`moved::home`), then around the new one. The job uses the old place
too: for the camera's name and for the repaired file's folder and name (`FileRec::first_path`).

The folder can come from a stranger or from another system. A record that is a link, or a file with a
second name (a hard link), is never written to, and then nothing moves there. Lines that cannot be used
here (`E:\…` on a Mac) stay as they are when the record is tidied.

**After a crash** the disk is right, not the saved job. The job file names the folders it moved to
(`Saved::move_folders`, written before the first file goes). `moving::reconcile` reads their records at
start-up, corrects the paths and deletes empty and half files, only where the original is at its place. A
path is corrected only when the file there has the size that was read: while a drive is away, the file at
the other place can be the empty one that held the name. A
crash between the copy's name and the end of the original leaves two whole files. Only one file can be in
that state: `job/moving.json` names the file that is on its way to another drive, for as long as it is.
`finish_move` compares that pair again on their drives and ends the move, or leaves both when they
differ. Any other pair stays: the person may have made the second file.

**Two paths, one file.** A linked folder, a folder with a new name or a hard link can make "the
original" and "the copy" one file. So before `finish` deletes, both paths must be two files (device and
file number, file index on Windows). Not known counts as one file. `finish` never deletes the other
file: when the original cannot go, both stay and the app says so. Only a copy that this move has just made is deleted again.

**Undo** claims the old name in the same way. A taken name or a missing folder leaves the file, with the
reason. The `_damaged` folder goes when it is empty; the `._` files that macOS makes on exFAT for tags go
with their files.

## The player

`player_open(id)` lists what can be played: the kept file first, then other methods' results. The web
view reads a file itself through the asset protocol when its codec is likely to work (H.264 or HEVC
4:2:0, not on Linux). That protocol starts with an empty scope; `player_open` adds only the files it
lists. When the web view shows no picture, or an error, `player.rs` in the page switches to **segments**.

A segment (`job/player.rs`) is up to 4 seconds of the file as JPEG frames (640 pixels wide, 12 a
second) and 16-bit sound, made by ffmpeg and sent as bytes. It is never written to disk. A new
request stops the one in work. When making a segment takes more than 80 % of its length, the next
ones skip the frames no other frame needs.

**Other results.** The engine's `keep_dir` puts the losing results that passed the checks in a hidden
folder `.footagefix-compare` beside the output, only when the drive has twice the file's size and
5 GiB free. `player_keep` exchanges two files by renaming, and the file's details with them. The
folder is deleted when the file is repaired again, on New job, when the app closes, and at the next
start after a crash. The originals are never touched.

## First aid

`JobView::on_card` is true when a dropped file or folder is on a camera memory card (the same test
as above). The page then asks the person to copy the card first and not to record on it or format
it. `FileDetail::nothing_recorded` is true for a file with no recording in it (0 bytes, only zeros,
or a header with nothing after it). `app/ui/shell/src/advice.rs` shows the advice, and the user
guide has the same steps ("What to do right now").

## Reports

`file_report(id, camera)` returns the text of "Report this" and the issue form it belongs in
(`job/report.rs`). The text is built only from the engine's private diagnosis, from numbers, and
from the app's own sentences with their values taken out (`i18n::scrub`): a sentence that is not in
the catalogue becomes "(text left out)". `nothing_personal_gets_into_the_report` puts names,
dates, places and serial numbers in every field and in the file, and looks for them in the report.
`open_report_form(form)` opens one of four fixed addresses, without the report in it.

`file_profile(id)` returns the camera profile of a healthy MP4 or MOV file, for "Share camera settings"
(`footagefix_core::share`; [the user page](../user/camera-profiles.md)). `FileDetail::can_share` says
whether the page offers it. The text is made from listed settings only. `open_report_form` opens its form.

## Saved job

The job is saved as JSON in the app's data folder (`job/job.json`, plus one detail file per file
in `job/files/`). Why JSON and not SQLite is written at the top of `job/persist.rs`: one job,
atomic rename, no C library, readable when something goes wrong.

At start-up the app reopens a saved job:

- files that were being read are read again;
- files that were waiting stay in the queue;
- files that were repairing go back to the queue, and their partial output and hidden work
  folder are deleted;
- if any file is queued, the job opens **paused** with a notice, so a file that crashes the app
  cannot crash it again at once. Resume continues;
- a clip the person chose to use anyway (`FileRec::forced_clip`) is kept, so the resumed repair
  still uses it with the override.

"New job" deletes the saved job. Closing the window during repairs cancels them, puts them back in
the queue and saves, so the next start resumes.

## Ingest rules

The walk enters every nested folder at any depth, camera card trees included (`DCIM/100CANON`,
`PRIVATE/M4ROOT/CLIP`, `AVCHD/BDMV/STREAM`, `XDROOT/Clip`, `CONTENTS/CLIPS001`). It skips hidden
files and folders (`.Trashes`, `.Spotlight-V100`, `.fseventsd`, AppleDouble `._*` files),
system folders (`$RECYCLE.BIN`, `System Volume Information`, `lost+found`, `__MACOSX`, …), app
bundles and media libraries, camera thumbnail folders, FootageFix's own outputs, and every file
that is not a video by its extension (so proxies and sidecars such as `.LRV`, `.THM`, `.XML` are
skipped). Links inside a dropped folder are not followed, so a link loop cannot trap the walk;
a dropped folder that is itself a link is followed once. A folder that cannot be opened (no
permission) is skipped, and the job notice names it ("1 folder could not be opened …"). Files
dropped by name are always added. A 10,000-file tree walks in well under a second on a local SSD (see
`docs/testing/ui-m1.md`).

## Camera groups

A file's camera group comes from, strongest first:

1. The diagnosis (`diagnose::device`): make and model tags (`©mak`, `©mod`), Apple's
   `com.apple.quicktime.*` keys, Sony's XML (`modelName`), GoPro firmware (`FIRM` names the HERO
   model), Fujifilm, Nikon and Panasonic model strings, the MXF Identification set, Canon's
   recovery index; then maker signals (handler and compressor names such as "GoPro AVC",
   "DJI.AVC", "Core Media", `ftyp` brands, `gpmd`/`djmd` tracks) and DJI encoder strings. A file
   an editing app wrote is grouped as "Exported with FFmpeg", "Exported with DaVinci Resolve", ….
2. File and folder name patterns (`GX010042.MP4`, `DJI_0042.MP4`, `C0001.MP4`, `…_CANON.MXF`,
   `DCIM/100GOPRO`).
3. Healthy files beside it. A damaged file often has no tags left. It takes the camera of the
   files in its folder, those in the same recording mode first, when they agree.
4. The recording mode. A maker-only name gets the mode ("Sony camera · H.264 3840 × 2160
   25p"), and files nothing identifies go to "Unknown · H.264 1920 × 1080 25p" (or "Unknown
   camera" with no mode), so one unknown camera still forms one group.

On the 298-file mixed test folder of M2, "Unknown" fell from 159 files to 16
(`docs/testing/ui-m2.md`).

A file dropped alone has no folder neighbours in the job. When its own signals name no camera,
up to six healthy videos in its folder are read once (they stay out of the job) and step 3 runs
over them.

## Healthy clips (auto-find)

A **healthy clip** is an undamaged recording from the same camera and mode; a rebuild copies its
codec settings. Each camera group has one slot. A group **wants** a clip when a file of it needs
one (`NeedsClip`), or when a file was cut off before its index was saved, no clip sits beside it
(so the frame scan would guess the settings), and it is not repaired yet or came back in part.

The `clips` thread searches once per such group (again when more of its files want one),
in `job/clips.rs`:

1. Candidates, nearest first: healthy files of the group in the job; each broken file's folder,
   sibling folders and card root (`settings::nearby_clips`); the dropped folders, three levels
   deep. FootageFix outputs and broken job files are never candidates. Files named the way the
   group's maker names them come first, then other camera originals.
2. Each is checked (`clips::check`), at most 24: it must be healthy; from the same camera (or
   maker); in the same recording mode and sound codec where both are known; and the engine must
   read the broken file's first 8 MB with its settings (`settings::clip_fit`: at least 3 frames
   and half the bytes placed). Copies an app exported are tried only after camera originals.
3. The first that passes is **suggested** ("Found: GX011992.MP4", with why). A clip dropped on
   the slot or chosen with **Choose…** goes through the same check; a refused clip shows why in
   a few words.
   A clip the diagnosis finds beside one file is shown as a suggestion, not forced: the repair
   uses the engine's `Auto` search for a fitting clip and falls back to the built-in profiles.
   Before the repair the inspector labels such a clip **Suggested clip**. After the repair its
   **Healthy clip** line names the clip the repair actually used (none for a profile), and its
   "Settings from" line names the clip or profile in a sentence.

The engine's coverage test cannot tell two picture sizes of one codec apart (their frames read
alike); the mode check covers that only when the broken files' mode is known.

### Use this clip anyway

Some of the Canon engine's clip checks can be wrong about a real clip: the frame rate (it can
be a guess), the recording mode (frames per index group) and the frame padding. They are
**overridable** (`Reason::overridable`). The codec, GOP and per-frame header checks are not.

When a repair ends **Failed** or **Partly** and an attempt turned clips away with overridable
checks only (`AttemptState::Failed::use_anyway`, collected by `FixReport::use_anyway_clips`),
the file keeps those clips (`FileRec::use_anyway`, at most 3). The inspector shows one button per
clip, "Use this clip anyway", with the reason it may be wrong. Pressing it (`job_action`):

1. sets `FileRec::forced_clip` to that clip and queues the file;
2. the repair uses that clip with `RepairOptions::force_reference`, the same option as the CLI's
   `--use-anyway`, before the camera group's clip;
3. every frame is still checked against the clip, and the score drops when sound and picture
   lengths disagree.

A new clip for the group (`job_set_clip`) replaces a forced one.

### Which frame rate?

When nothing in a recording says how long each frame lasted, the engine gives every frame the
healthy clip's length and says so. That is a guess, so the page asks: `Outcome::rate` holds the
usual rates as buttons, likely ones first with a reason (`job/rates.rs`). Pressing one sends
`job_action` with `frame_rate:<num>/<den>`. The file is repaired again with
`FixOptions::frame_rate` into a new file; the first file stays. The choice is saved with the job
(`FileRec::frame_rate`).

`rates::likely` reads the rates that the engine works out from the sound, the recording and clips
beside the file (`FixReport::likely_rates`).

## Languages

The back-end writes every text in English: `line`, `note`, notices, the detail, the log. English is
also what the saved job, the reports and "Copy details" hold. The page translates as it draws, with
`job_protocol::i18n` (`app/protocol/src/i18n.rs`): fixed texts by their English words, finished
sentences by finding the entry they were made from (`Saved in {folder} because {reason}.`). So a
saved job reopens in whatever language is chosen now, and the engine holds no translations.

- `Settings::language` is the person's choice. `JobView::system_language` is the computer's
  language as the back-end reads it (a web view inside an app may report the app's own).
- The back-end translates only what it draws itself: the menu bar, file dialogs, the notification.
- An app that shares the shell and has texts of its own (DATfix) registers its `.po` files with
  `i18n::add_catalogs` before `job_shell::mount`.
