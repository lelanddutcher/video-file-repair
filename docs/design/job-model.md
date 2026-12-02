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
                        │       NeedsClip ──┘ (with a clip)             ├▶ Partly
                        │       Unsupported                             └▶ Failed
                        └▶ Healthy
```

| Status | Meaning | Set by |
|---|---|---|
| Reading | Found; the diagnosis has not finished | the walk, or a new clip |
| Ready | Diagnosed and repairable | the diagnosis |
| Needs clip | Repairable only with a healthy clip from the same camera | the diagnosis |
| Unsupported | A format or damage FootageFix cannot repair yet, an empty file, not a video | the diagnosis |
| Healthy | Nothing to repair | the diagnosis, or a repair that found nothing to do |
| Waiting | In the repair queue | Repair, Retry, a restart |
| Repairing | Being repaired; the row shows a percentage | a repair worker |
| Recovered | Fully or mostly recovered. "Mostly" adds a note to the row | the repair |
| Partly | Part of the recording came back | the repair |
| Failed | The repair produced nothing | the repair |

The score out of 1000 is shown only in the inspector, never in the list.

## Threads

All job work runs on plain threads at low priority (the macOS "utility" class, Windows background
mode), never on the window's thread.

| Thread | How many | Does |
|---|---|---|
| walk | one per drop | Walks dropped folders with the `ignore` crate's parallel walker. No depth or file limit. Streams found videos into the job in batches. |
| diagnose | half the cores, 1 to 4 | Reads each found file (`pipeline::diagnose_and_plan`, about 1 s). Groups it by camera. |
| repair | 4, of which "repairs at once" (1 to 4, default 2) may work | Plans the output, runs `pipeline::fix`, records the result. |
| events | 1 | Sends changes to the page at most 10 times a second and writes the job file. |

Workers wait on one condition variable. Pause stops repair workers from taking new files; files
in work finish. Stop empties the queue (waiting files go back to Ready) and cancels files in work
(the engine deletes what it wrote).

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
| `job_set_clip(camera, clip)`, `job_choose_clip(camera)` | A camera group's healthy clip; files of that group that need one are read again with it |
| `job_clear` | A new, empty job (refused while repairs run) |
| `job_export(format)`, `job_export_to(format, path)` | CSV or JSON report, written by the back-end |
| `file_detail(id)`, `file_previews(id)` | The inspector; preview frames are made on request, after the repair |
| `reveal`, `open_file` | Show in Finder or Explorer; open with the default app |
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
  cannot crash it again at once. Resume continues.

"New job" deletes the saved job. Closing the window during repairs cancels them, puts them back in
the queue and saves, so the next start resumes.

## Ingest rules

The walk skips hidden files and folders, system folders (`$RECYCLE.BIN`,
`System Volume Information`, `lost+found`, …), app bundles and media libraries, camera thumbnail
folders, FootageFix's own outputs, and every file that is not a video by its extension (so proxies
and sidecars such as `.LRV`, `.THM`, `.XML` are skipped). Links are not followed. Files dropped by
name are always added. A 10,000-file tree walks in well under a second on a local SSD (see
`docs/testing/ui-m1.md`).

## Camera groups

A file's camera group comes from the diagnosis when the file names its camera, and from file and
folder name patterns otherwise (`GX010042.MP4`, `DCIM/100GOPRO`, `MVI_1234.MP4`, …). Files that
nothing identifies go to "Unknown camera". Each group has one healthy-clip slot. The slot
suggests a healthy file of the same group; auto-find comes later (M3).
