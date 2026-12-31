//! The job contract: what the back-end sends the page, and what the page asks for.
//!
//! A **job** is one set of dropped files that are repaired together. The back-end owns the job
//! (`app/src-tauri/src/job/`). The page keeps a copy, built from [`JobEvent`]s:
//!
//! 1. The page subscribes and receives one [`JobEvent::Snapshot`]: every file and the job view.
//! 2. After that, at most 10 times a second, a [`JobEvent::Changed`] carries only the files
//!    that changed, plus the (small) job view.
//!
//! Field names are camelCase on the wire. Both sides use these Rust types, so the JSON shape
//! is defined once. Words shown to the person come from the back-end (`line`, `note`, notices),
//! except labels that belong to a [`Status`].

use serde::{Deserialize, Serialize};

pub mod agent;
pub mod i18n;

/// A file's number inside its job. Stable for the life of the job, also after a restart.
pub type FileId = u32;

// ---------------------------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------------------------

/// Where one file is in its life. Each has one word and one icon in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    /// Found; the diagnosis has not finished.
    Reading,
    /// Not read: the disk or network share did not answer, or the file was not there (a
    /// drive that went to sleep or was unmounted). Not a verdict: it is read again when the
    /// file can be reached, or with "Read again".
    Unread,
    /// Diagnosed and repairable.
    Ready,
    /// Repairable only with a healthy clip from the same camera.
    NeedsClip,
    /// A format or a kind of damage FootageFix cannot repair (yet), or not a video at all. It says
    /// nothing about damage: the file may be fine.
    Unsupported,
    /// Nothing was recorded into the file, for sure: no bytes, or a header and zeros.
    Empty,
    /// Nothing to repair.
    Healthy,
    /// In the repair queue.
    Waiting,
    /// Being repaired now ([`FileRow::progress`]).
    Repairing,
    /// Fully or mostly recovered. "Mostly" carries a [`FileRow::note`].
    Recovered,
    /// Part of the recording came back.
    Partly,
    /// The repair ran and produced nothing.
    Failed,
}

impl Status {
    pub const ALL: [Status; 12] = [
        Status::Reading,
        Status::Unread,
        Status::Ready,
        Status::NeedsClip,
        Status::Unsupported,
        Status::Empty,
        Status::Healthy,
        Status::Waiting,
        Status::Repairing,
        Status::Recovered,
        Status::Partly,
        Status::Failed,
    ];

    /// The one word shown in the Status column and on the filter chips.
    pub fn label(self) -> &'static str {
        match self {
            Status::Reading => "Reading",
            Status::Unread => "Not read",
            Status::Ready => "Ready",
            Status::NeedsClip => "Needs clip",
            Status::Unsupported => "Unsupported",
            Status::Empty => "Empty",
            Status::Healthy => "Healthy",
            Status::Waiting => "Waiting",
            Status::Repairing => "Repairing",
            Status::Recovered => "Recovered",
            Status::Partly => "Partly",
            Status::Failed => "Failed",
        }
    }

    /// Sort rank for "problems first": lower comes first.
    pub fn rank(self) -> u8 {
        match self {
            Status::Failed => 0,
            Status::Repairing => 1,
            Status::NeedsClip => 2,
            Status::Partly => 3,
            Status::Empty => 4,
            Status::Unsupported => 5,
            Status::Recovered => 6,
            Status::Ready => 7,
            Status::Waiting => 8,
            Status::Healthy => 9,
            Status::Unread => 10,
            Status::Reading => 11,
        }
    }

    /// True when the person should look at the file; these get a mark beside the scrollbar.
    pub fn is_problem(self) -> bool {
        matches!(
            self,
            Status::Failed
                | Status::Partly
                | Status::NeedsClip
                | Status::Unsupported
                | Status::Empty
                | Status::Repairing
        )
    }

    /// True once a repair has finished for the file, with any result.
    pub fn is_outcome(self) -> bool {
        matches!(self, Status::Recovered | Status::Partly | Status::Failed)
    }
}

/// One row of the list. Small on purpose: 10,000 of these cross the bridge at start-up.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRow {
    pub id: FileId,
    /// The file name with its extension.
    pub name: String,
    /// The folder, from the dropped folder's own name down, with `/` between names.
    pub folder: String,
    /// The camera group ("Canon EOS R5", "Unknown camera").
    pub camera: String,
    pub size: u64,
    /// The recording's length: recovered after a repair, expected before.
    pub seconds: Option<f64>,
    pub status: Status,
    /// 0.0 to 1.0 while [`Status::Repairing`].
    pub progress: f32,
    /// A short note behind an info icon ("Mostly recovered: the last 2.0 s were never saved").
    pub note: Option<String>,
    /// One line about the file: the diagnosis before a repair, the result after it.
    pub line: String,
    /// The whole recording's length, lost time included, when a repair found time missing.
    /// The strips draw the bar this long and the lost spans inside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording: Option<f64>,
    /// Where time is missing, in seconds of the recording. Small: a few per file at most.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<Span>,
    /// The original is not in the folder it was found in: the person moved it out of the way
    /// ("Move damaged files").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
}

/// What kind of loss a [`Span`] or a [`Lost`] is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LossKind {
    /// The recording ends early: the end was never saved in the file.
    Cutoff,
    /// Recorded data inside the file is damaged and did not come back.
    Damaged,
    /// A whole track was left out.
    Track,
    #[default]
    Other,
}

/// A stretch of the recording that is not in the repaired file.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    pub from: f64,
    pub to: f64,
    pub kind: LossKind,
    /// Only the sound is missing; the picture is there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audio_only: bool,
    /// The picture holds still over it (the time is still in the repaired file).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
}

impl FileRow {
    /// Seconds of picture lost: the spans that are not sound-only.
    pub fn lost_seconds(&self) -> f64 {
        self.spans
            .iter()
            .filter(|s| !s.audio_only)
            .map(|s| (s.to - s.from).max(0.0))
            .sum()
    }

    /// Seconds of the recording that are back. Shorter than the repaired file (`seconds`) when the
    /// picture stands still over a loss: that time is in the file, but its pictures are not.
    pub fn recovered_seconds(&self) -> Option<f64> {
        let held: f64 = self
            .spans
            .iter()
            .filter(|s| s.held && !s.audio_only)
            .map(|s| (s.to - s.from).max(0.0))
            .sum();
        self.seconds.map(|s| (s - held).max(0.0))
    }

    /// The length the strips draw: the whole recording when time is missing.
    pub fn bar_seconds(&self) -> Option<f64> {
        self.recording.or(self.seconds)
    }
}

// ---------------------------------------------------------------------------------------------
// The job
// ---------------------------------------------------------------------------------------------

/// The screen the job is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// No files: the drop card.
    #[default]
    Empty,
    /// Folders are being walked or files read.
    Scanning,
    /// Everything is read; nothing is repairing.
    Ready,
    /// The repair queue is running or paused.
    Repairing,
    /// The queue is empty and repairs have finished.
    Done,
}

/// The scan of dropped folders.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanView {
    /// Videos found so far.
    pub found: u32,
    /// Folders that hold at least one video.
    pub folders: u32,
    /// Videos whose diagnosis finished.
    pub read: u32,
    /// The walk has finished (or was cancelled).
    pub walked: bool,
    /// While walking, the folder being walked; while reading, the file being read (its
    /// name). For the progress bar.
    pub current: String,
}

/// The repair queue.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairView {
    /// Files finished in this run of the queue.
    pub done: u32,
    /// Files in this run of the queue (done + waiting + repairing).
    pub total: u32,
    /// 0.0 to 1.0, by bytes, counting the progress of files in work.
    pub fraction: f64,
    pub eta_seconds: Option<u64>,
    /// Time the queue has run, paused time excluded.
    pub elapsed_seconds: u64,
    /// No new repair starts; repairs in work finish.
    pub paused: bool,
}

/// A camera group's healthy-clip slot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipSlot {
    pub camera: String,
    /// The healthy clip the person chose for this group.
    pub clip: Option<String>,
    /// A healthy clip the search found for this group and checked against its files. It is
    /// only suggested: the person uses it with one click ("Use").
    pub suggested: Option<String>,
    /// Why the found clip fits ("Same camera and mode; reads these files").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found_why: Option<String>,
    /// The search for a clip is running.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub searching: bool,
    /// Clips the search looked at.
    #[serde(default)]
    pub checked: u32,
    /// Why the last clip the person gave was refused ("MVI_0110.MP4: 1920 × 1080, these files
    /// are 3840 × 2160").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    /// Files of the group a clip would help: cut off before saving with no clip beside them,
    /// or repaired only in part or not at all. (Files that cannot be repaired without one
    /// show as [`Status::NeedsClip`].)
    #[serde(default)]
    pub helps: u32,
}

/// The answer to "may this clip serve this camera group?".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipCheck {
    pub ok: bool,
    /// A few plain words: why it fits, or why not.
    pub why: String,
}

/// Where repaired files go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutputMode {
    /// Next to each original, as `<name>_repaired.mp4` (the default).
    #[default]
    NextToOriginal,
    /// All in [`Settings::folder`].
    Folder,
}

/// The settings the person can change. Saved between runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub output: OutputMode,
    /// The folder for [`OutputMode::Folder`], and the fallback when the original's folder
    /// cannot take the file. `None` means `Movies/FootageFix` (`Videos` on Windows).
    pub folder: Option<String>,
    /// Repairs that run at once (1 to 4).
    pub repairs_at_once: u8,
    /// Keep the computer awake (no idle sleep) while repairs run.
    pub keep_awake: bool,
    /// A system notification when a job that ran for a while finishes.
    pub notify: bool,
    /// The preview cache's size limit in megabytes (frames and waveforms of repaired files).
    pub preview_cache_mb: u32,
    /// Look for a new version once a day (the app's only network request).
    pub check_updates: bool,
    /// New jobs repair each file as soon as its diagnosis is settled, while the scan goes on
    /// (`docs/design/job-model.md`, "Repair as files are found"). Off: the person presses
    /// "Repair N" when the scan ends.
    pub repair_as_found: bool,
    /// The interface's language.
    pub language: i18n::LangChoice,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            output: OutputMode::NextToOriginal,
            folder: None,
            repairs_at_once: 2,
            keep_awake: true,
            notify: true,
            preview_cache_mb: 500,
            check_updates: true,
            repair_as_found: true,
            language: i18n::LangChoice::System,
        }
    }
}

/// What the preview cache holds, for the Settings sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheInfo {
    pub bytes: u64,
    pub files: u32,
}

/// Everything about the job except the file rows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    pub phase: Phase,
    /// The names of the dropped folders or files, for the title bar.
    pub title: String,
    pub scan: ScanView,
    pub repair: RepairView,
    pub clips: Vec<ClipSlot>,
    /// One line for the whole job (a fallback folder, a job reopened after a crash).
    pub notice: Option<String>,
    pub settings: Settings,
    /// The folder "Show in Finder" opens when no file is selected.
    pub reveal: Option<String>,
    /// This job repairs files as they are found ([`Settings::repair_as_found`] when the job
    /// began; the footer's toggle changes it; Stop turns it off).
    #[serde(default)]
    pub auto_repair: bool,
    /// Some of the files are on a camera's memory card, not on a copy of it.
    #[serde(default)]
    pub on_card: bool,
    /// The computer's language, when the app speaks it (English when it does not). `None` from
    /// a back-end that does not say: the page asks the web view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_language: Option<i18n::Lang>,
    /// Damaged files are being moved, or put back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving: Option<MovingView>,
    /// Folders that hold files of this job that were moved out of the way.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved_to: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// Moving damaged files out of the way
// ---------------------------------------------------------------------------------------------

/// A kind of damaged file the person can move. The order is the order on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MoveKind {
    /// The original of a file that is fully recovered.
    Repaired,
    /// The original of a file that is recovered in part.
    Partly,
    /// The repair ran and failed.
    Failed,
    /// Nothing was recorded into the file.
    Empty,
    /// Damaged and not repaired yet.
    Open,
    /// FootageFix does not support it, so it cannot say whether it is damaged.
    Unsupported,
}

impl MoveKind {
    pub const ALL: [MoveKind; 6] = [
        MoveKind::Repaired,
        MoveKind::Partly,
        MoveKind::Failed,
        MoveKind::Empty,
        MoveKind::Open,
        MoveKind::Unsupported,
    ];

    /// Chosen when the window opens: the files FootageFix is done with, and knows to be damaged.
    pub fn usual(self) -> bool {
        matches!(
            self,
            MoveKind::Repaired | MoveKind::Partly | MoveKind::Failed | MoveKind::Empty
        )
    }

    /// The kind of a file, from the status its row shows; `None` for a file that is never moved.
    pub fn of(s: Status) -> Option<MoveKind> {
        match s {
            Status::Recovered => Some(MoveKind::Repaired),
            Status::Partly => Some(MoveKind::Partly),
            Status::Failed => Some(MoveKind::Failed),
            Status::Ready | Status::NeedsClip => Some(MoveKind::Open),
            Status::Empty => Some(MoveKind::Empty),
            Status::Unsupported => Some(MoveKind::Unsupported),
            Status::Reading
            | Status::Unread
            | Status::Healthy
            | Status::Waiting
            | Status::Repairing => None,
        }
    }
}

/// What the person asks to move.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MoveAsk {
    pub kinds: Vec<MoveKind>,
    /// Only these files; `None` for the whole job.
    pub ids: Option<Vec<FileId>>,
    /// The folder the person chose; `None` for a new folder beside each dropped one.
    pub folder: Option<String>,
}

/// How many files of one kind can move.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveGroup {
    pub kind: MoveKind,
    pub files: u32,
    pub bytes: u64,
}

/// What a move would do. Nothing has moved yet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MovePlan {
    /// Every kind that has files, chosen or not.
    pub groups: Vec<MoveGroup>,
    /// Files of the chosen kinds.
    pub files: u32,
    /// Where they go.
    pub folders: Vec<String>,
    /// Files that go to another drive, and their size: each is copied, checked and then deleted.
    pub copies: u32,
    pub copy_bytes: u64,
    /// Damaged files on a memory card. They stay.
    pub on_card: u32,
    /// Files in a camera's folder tree that has a list of its clips (AVCHD, XDCAM, P2, M4ROOT).
    pub listed: u32,
    /// Files moved earlier.
    pub moved: u32,
    /// Why nothing can move to that folder (one sentence).
    pub problem: Option<String>,
}

/// A move at work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovingView {
    /// The files go back to where they were.
    pub back: bool,
    pub done: u32,
    pub total: u32,
    /// 0.0 to 1.0, by bytes when files are copied.
    pub fraction: f64,
}

/// One file that is not where it was found.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovedFile {
    pub id: FileId,
    pub now: String,
    pub before: String,
}

/// A file that did not move.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stayed {
    pub name: String,
    /// One sentence.
    pub why: String,
}

/// What a move, or putting files back, did.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MoveReport {
    pub moved: u32,
    pub stayed: Vec<Stayed>,
}

/// What the back-end streams to the page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum JobEvent {
    /// The whole job. Sent on subscribe and after files are removed.
    Snapshot { job: JobView, files: Vec<FileRow> },
    /// Files that changed since the last event, and the job view.
    Changed { job: JobView, files: Vec<FileRow> },
}

// ---------------------------------------------------------------------------------------------
// The inspector
// ---------------------------------------------------------------------------------------------

/// One repair method, as the diagnosis planned it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MethodPlan {
    pub label: String,
    /// "ready", "needsClip" or "no".
    pub state: String,
    pub why: String,
}

/// One method's result after a repair.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    pub label: String,
    /// "won", "scored", "failed" or "skipped".
    pub state: String,
    pub score: Option<u32>,
    pub note: String,
}

/// A stretch of the recording that is not in the repaired file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lost {
    pub message: String,
    pub seconds: Option<f64>,
    pub from: Option<f64>,
    pub to: Option<f64>,
    /// The picture holds still over it.
    pub held: bool,
    #[serde(default)]
    pub kind: LossKind,
    #[serde(default)]
    pub audio_only: bool,
}

/// A track of the recording and what happened to it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    /// "video" or "audio".
    pub kind: String,
    /// "HEVC 3840 × 2160, 59.94 fps", "AAC 48 kHz".
    pub text: String,
    /// "ok", "partly", "lost" or "" (not repaired yet).
    pub state: String,
}

/// A repair's result, for the inspector.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    /// "Fully recovered", "Mostly recovered (…)", "Partly recovered (…)", "Could not repair".
    pub label: String,
    /// The winner's score out of 1000. Internal: it ranks the methods tried. Not shown in the
    /// inspector; it is in the Log, "Copy details" and the JSON export.
    pub score: Option<u32>,
    /// The length of the repaired file. What came back is [`Outcome::picture_seconds`].
    pub recovered_seconds: Option<f64>,
    pub expected_seconds: Option<f64>,
    /// Video frames in the repaired file.
    pub video_frames: Option<u64>,
    pub lost: Vec<Lost>,
    pub left_out: Vec<String>,
    /// The recording stopped early: seconds at the end that were never saved.
    #[serde(default)]
    pub ends_early: Option<f64>,
    /// What the score measured, one line each ("frames 524 of 524", "sound in step").
    #[serde(default)]
    pub explain: Vec<String>,
    pub attempts: Vec<Attempt>,
    pub summary: Vec<String>,
    /// The winner passed every gate and recovered everything the file holds.
    #[serde(default)]
    pub complete: Option<bool>,
    /// Where the codec settings came from ("a healthy clip found nearby (…)").
    #[serde(default)]
    pub settings: Option<String>,
    /// Input bytes the winner did not place in any track.
    #[serde(default)]
    pub unassigned_bytes: Option<u64>,
    /// The healthy clip the repair actually took its settings from. It can differ from the
    /// clip the diagnosis suggested ([`FileDetail::clip`]).
    #[serde(default)]
    pub clip_used: Option<String>,
    /// The engine's notes (resyncs, unassigned ranges, left-out boxes).
    #[serde(default)]
    pub notes: Vec<String>,
    /// For a failure: title, message and next step, one per line.
    pub error: Option<String>,
    /// Set when the frame timing is an estimate (every frame was given the same length): one
    /// sentence that says so. `None` when the timing came from the recording.
    #[serde(default)]
    pub timing: Option<String>,
    /// The frame rate is a guess (or was chosen before): what to ask the person.
    #[serde(default)]
    pub rate: Option<RateQuestion>,
}

impl Outcome {
    /// Seconds of the recording that are back: the length of the repaired file without the time
    /// over which the picture stands still.
    pub fn picture_seconds(&self) -> Option<f64> {
        let held: f64 = self
            .lost
            .iter()
            .filter(|l| l.held && !l.audio_only)
            .filter_map(|l| l.seconds)
            .sum();
        self.recovered_seconds.map(|s| (s - held).max(0.0))
    }
}

/// "Which frame rate did you film at?"
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateQuestion {
    /// The repaired file's rate.
    pub fps: f64,
    /// The person chose it.
    pub chosen: bool,
    /// Likely rates first.
    pub choices: Vec<RateChoice>,
}

/// One answer to a [`RateQuestion`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateChoice {
    /// What `job_action` gets.
    pub action: String,
    pub fps: f64,
    /// The repaired file has this rate.
    pub now: bool,
    /// Why this rate is likely, one sentence. `None` for a usual rate nothing speaks for.
    #[serde(default)]
    pub why: Option<String>,
}

/// Everything the inspector shows about one file. Asked for when a row is selected.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDetail {
    pub id: FileId,
    pub path: String,
    /// Where the original was before the person moved it out of the way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<String>,
    pub headline: String,
    pub explanation: String,
    /// "MP4 video", "Canon .DAT recording".
    pub format: String,
    /// Short diagnosis tags ("Cut off before saving", "A clip helps").
    pub tags: Vec<String>,
    pub tracks: Vec<Track>,
    pub warnings: Vec<String>,
    pub methods: Vec<MethodPlan>,
    /// The healthy clip the repair will use: chosen by the person, or (`clip_suggested`)
    /// found by the diagnosis and only suggested. After a repair the inspector shows
    /// [`Outcome::clip_used`] instead.
    pub clip: Option<String>,
    /// `clip` was found by the diagnosis; the repair may use another clip or a profile.
    #[serde(default)]
    pub clip_suggested: bool,
    pub output: Option<String>,
    /// Why the output is not next to the original.
    pub output_notice: Option<String>,
    pub outcome: Option<Outcome>,
    /// Timestamped lines: diagnosis, each method, the result.
    pub log: Vec<String>,
    /// The engine's own words, for "Copy details".
    pub technical: String,
    /// Extra buttons the back-end offers for this file, for example "Use this clip anyway"
    /// after a clip check that may be wrong. Pressing one sends `job_action` with the file's id
    /// and the action's `action`.
    #[serde(default)]
    pub actions: Vec<DetailAction>,
    /// The text "Copy details" puts on the clipboard, with folder paths shortened (see
    /// [`redact_paths`]). When it is missing the shell copies the path, log and technical text
    /// as they are.
    #[serde(default)]
    pub copy_text: Option<String>,
    /// One line per player family: measured on this computer, or expected from a rule.
    #[serde(default)]
    pub players: Vec<PlayerMark>,
    /// Can FootageFix repair it: "notNeeded", "available", "needsClip" or "notYet".
    #[serde(default)]
    pub repair: Option<String>,
    /// The file holds no recording at all: 0 bytes, only zeros, or a header with nothing
    /// after it.
    #[serde(default)]
    pub nothing_recorded: bool,
    /// Results of other methods that can be compared with this one.
    #[serde(default)]
    pub others: u32,
    /// A camera profile can be made from this healthy file (`file_profile`).
    #[serde(default)]
    pub can_share: bool,
}

/// What the player can show for one file (`player_open`): the kept result first, then the results
/// of other methods.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayResult {
    /// 0 is the file that is kept; `player_keep` takes the others.
    pub which: u32,
    /// The method that made it ("Fix the file's table of contents"); empty for a healthy file.
    pub method: String,
    pub status: Status,
    pub note: Option<String>,
    /// The result's length in seconds.
    pub seconds: f64,
    pub spans: Vec<Span>,
    /// The file, for the web view's own player.
    pub path: String,
    /// The web view can probably play it.
    pub native: bool,
    /// Degrees to turn preview frames clockwise.
    pub turn: u32,
    pub sound: bool,
}

/// "Report this": a text about one file that is safe to post in public (`report.rs` in the
/// back-end builds it), and the issue form it belongs in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportText {
    /// Always English: the people who read it do.
    pub text: String,
    /// The issue form, for `open_report_form`.
    pub form: String,
}

/// "Share camera settings": the camera profile of a healthy file, safe to post in public
/// (`footagefix_core::share` builds it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileText {
    /// All of it, in English.
    pub text: String,
    /// The issue form, for `open_report_form`.
    pub form: String,
    /// The app has these settings already: no need to send them.
    pub known: bool,
    /// The file names no camera, so the person must write it in the form.
    pub unnamed: bool,
    /// The app that seems to have written the file. A camera's own file has none.
    pub exported_with: Option<String>,
}

/// One player family in [`FileDetail::players`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerMark {
    /// "QuickTime Player".
    pub players: String,
    /// "yes", "issues", "no" or "unknown".
    pub plays: String,
    /// Measured on this computer (a solid mark); otherwise expected from a rule (an outline).
    pub measured: bool,
    /// One sentence. A rule's always says "expected".
    pub text: String,
}

/// A button the back-end offers for one file (see [`FileDetail::actions`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailAction {
    /// What the back-end does, for example `use_clip_anyway`.
    pub action: String,
    /// The button's words.
    pub label: String,
    /// One sentence under the button: what pressing it does.
    pub hint: String,
}

/// Shortens every file path in `text` for a public report: the home folder becomes `~`, and a
/// longer path keeps only its last folder and the file name (`…/Video/MVI_0002.MP4`). People
/// paste "Copy details" into public issues; their user name and client folders stay out.
///
/// A path starts with `/`, `~/` or a drive letter (`C:\`) after a space, a quote, a bracket or
/// the start of a line. It runs to the end of the line, to `": "`, or to a quote or a closing
/// bracket, so names with spaces stay whole.
pub fn redact_paths(text: &str, home: Option<&str>) -> String {
    let mut text = text.to_string();
    if let Some(h) = home
        .map(|h| h.trim_end_matches(['/', '\\']))
        .filter(|h| h.len() > 1)
    {
        text = text.replace(h, "~");
    }
    let mut out = String::with_capacity(text.len());
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        out.push_str(&redact_line(line));
    }
    out
}

fn redact_line(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        let starts = (i == 0 || matches!(chars[i - 1], ' ' | '\t' | '"' | '\'' | '(' | '[' | '='))
            && path_start(&chars[i..]);
        if !starts {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() {
            let c = chars[j];
            if matches!(c, '"' | '\'' | ')' | ']')
                || (c == ':' && j > i + 2 && chars.get(j + 1) == Some(&' '))
                || (c == ';' && chars.get(j + 1) == Some(&' '))
            {
                break;
            }
            j += 1;
        }
        let path: String = chars[i..j].iter().collect();
        out.push_str(&shorten(&path));
        i = j;
    }
    out
}

fn path_start(rest: &[char]) -> bool {
    match rest {
        ['/', c, ..] => !c.is_whitespace() && *c != '/',
        ['~', '/' | '\\', ..] => true,
        [d, ':', '\\' | '/', ..] => d.is_ascii_alphabetic(),
        _ => false,
    }
}

/// `~/a/b/c.mp4` → `…/b/c.mp4`; short paths stay as they are.
fn shorten(path: &str) -> String {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let home = path.starts_with('~');
    // `~` counts as a part; drive letters and the root do not need to be kept.
    let keep = 2;
    let named = if home { parts.len() - 1 } else { parts.len() };
    if named <= keep {
        return path.to_string();
    }
    format!("…/{}", parts[parts.len() - keep..].join("/"))
}

/// A frame from the repaired file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    /// "Middle" or "Last GOP".
    pub label: String,
    pub at_seconds: f64,
    /// A `data:image/jpeg;base64,…` URL, or `None` when no frame came out.
    pub image: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Previews: frames and sound of repaired and healthy files
// ---------------------------------------------------------------------------------------------

/// Preview frames of one file, in the app's disk cache. Frame `i` is served at
/// `thumb://localhost/<key>/<i>` (`http://thumb.localhost/<key>/<i>` on Windows).
///
/// Frames come only from a repaired output or a healthy original, never from a broken file
/// before its repair (founder decision, `SCOPE.md` §7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThumbSet {
    pub id: FileId,
    pub key: String,
    /// Where each frame sits, in seconds of the file it came from (the repaired output, whose
    /// time skips the lost spans that do not hold).
    pub times: Vec<f32>,
    /// Width ÷ height of the frames.
    pub aspect: f32,
}

/// What the preview worker streams to the page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ThumbEvent {
    Ready {
        set: ThumbSet,
    },
    /// No frames came out (no video, or ffmpeg failed). The row keeps its plain bar.
    None {
        id: FileId,
    },
    /// A worker started making this file's frames (for the progress bar).
    Working {
        id: FileId,
    },
}

/// A file's sound as peaks for the detail band and the hero.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Waveform {
    /// 0 to 255, evenly spread over `seconds` of the file it came from.
    pub peaks: Vec<u8>,
    pub seconds: f64,
}

/// Report formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportFormat {
    Csv,
    Json,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_tagged_camel_case_json() {
        let ev = JobEvent::Changed {
            job: JobView::default(),
            files: vec![FileRow {
                id: 7,
                name: "A.MP4".into(),
                folder: "Card/DCIM".into(),
                camera: "Unknown camera".into(),
                size: 10,
                seconds: Some(1.5),
                status: Status::NeedsClip,
                progress: 0.0,
                note: None,
                line: String::new(),
                recording: None,
                spans: Vec::new(),
                moved: false,
            }],
        };
        let s = serde_json::to_string(&ev).unwrap();
        assert!(
            s.starts_with(r#"{"type":"changed","job":{"phase":"empty""#),
            "{s}"
        );
        assert!(s.contains(r#""status":"needsClip""#), "{s}");
        assert!(s.contains(r#""repairsAtOnce":2"#), "{s}");
        assert!(!s.contains("spans"), "empty spans stay off the wire: {s}");
        let back: JobEvent = serde_json::from_str(&s).unwrap();
        assert_eq!(back, ev);
    }

    /// A 10 s file whose picture stands still for 2 s has 8 s of the recording. Time cut out of the
    /// file is not in its length, and lost sound costs no picture.
    #[test]
    fn a_picture_that_stands_still_is_not_recovered_time() {
        let spans: Vec<Span> = serde_json::from_str(
            r#"[{"from":4.0,"to":6.0,"kind":"damaged","held":true},
                {"from":7.0,"to":8.0,"kind":"damaged"},
                {"from":1.0,"to":2.0,"kind":"damaged","audioOnly":true,"held":true}]"#,
        )
        .unwrap();
        let mut row: FileRow = serde_json::from_str(
            r#"{"id":1,"name":"A.MP4","folder":"","camera":"","size":1,"seconds":10.0,
                "status":"partly","progress":1.0,"line":""}"#,
        )
        .unwrap();
        row.spans = spans.clone();
        assert_eq!(row.recovered_seconds(), Some(8.0));
        let lost = |s: &Span| Lost {
            message: String::new(),
            seconds: Some(s.to - s.from),
            from: Some(s.from),
            to: Some(s.to),
            held: s.held,
            kind: s.kind,
            audio_only: s.audio_only,
        };
        let o = Outcome {
            recovered_seconds: Some(10.0),
            lost: spans.iter().map(lost).collect(),
            ..Default::default()
        };
        assert_eq!(o.picture_seconds(), Some(8.0));
    }

    #[test]
    fn problems_sort_first() {
        let mut all = Status::ALL.to_vec();
        all.sort_by_key(|s| s.rank());
        assert_eq!(all[0], Status::Failed);
        assert_eq!(*all.last().unwrap(), Status::Reading);
        let ranks: std::collections::HashSet<u8> = Status::ALL.iter().map(|s| s.rank()).collect();
        assert_eq!(
            ranks.len(),
            Status::ALL.len(),
            "every status has its own rank"
        );
    }

    #[test]
    fn old_settings_files_still_load() {
        let s: Settings = serde_json::from_str(r#"{"output":"folder"}"#).unwrap();
        assert_eq!(s.output, OutputMode::Folder);
        assert_eq!(s.repairs_at_once, 2);
        assert!(s.keep_awake && s.notify);
        assert_eq!(s.preview_cache_mb, 500);
    }

    /// "Use this clip anyway" travels as a detail action: camelCase JSON both ways, and a
    /// detail saved before actions existed still loads, with none.
    #[test]
    fn detail_actions_round_trip_and_old_details_load() {
        let a = DetailAction {
            action: "use_clip_anyway:0".into(),
            label: "Use this clip anyway".into(),
            hint: "Every frame is still checked.".into(),
        };
        let v = serde_json::to_value(&a).unwrap();
        assert_eq!(v["action"], "use_clip_anyway:0");
        assert_eq!(serde_json::from_value::<DetailAction>(v).unwrap(), a);

        let old = r#"{"id":3,"path":"A001.DAT","headline":"","explanation":"","format":"",
            "tags":[],"tracks":[],"warnings":[],"methods":[],"clip":null,"output":null,
            "outputNotice":null,"outcome":null,"log":[],"technical":""}"#;
        let mut d: FileDetail = serde_json::from_str(old).unwrap();
        assert!(d.actions.is_empty());
        assert_eq!(d.copy_text, None);
        d.actions.push(a.clone());
        let back: FileDetail = serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
        assert_eq!(back.actions, [a]);
    }

    #[test]
    fn copy_details_keep_no_home_or_client_folders() {
        let home = Some("/Users/alex");
        let text = "/Users/alex/Desktop/Client_Shoot/Day2/Afternoon/Video/MVI_0001.DAT\n\
                    Output: /Users/alex/Desktop/Client_Shoot/Day2/Video/MVI_0001_repaired (2).mp4\n\
                    /Users/alex/Desktop/Client_Shoot/Video/MVI_0002.MP4: frame rate differs\n\
                    the clip at 25.000p (12 frames per 0.5 s group); type mp42//mp42/mp41, 1/25000\n\
                    no clip in C:\\Users\\alex\\Videos\\Client X\\clip.MP4 fits\n\
                    see ~/Movies";
        let r = redact_paths(text, home);
        assert!(!r.contains("alex"), "{r}");
        assert!(!r.contains("Client_Shoot"), "{r}");
        assert!(!r.contains("Videos"), "{r}");
        assert!(r.contains("…/Video/MVI_0001.DAT"), "{r}");
        assert!(
            r.contains("Output: …/Video/MVI_0001_repaired (2).mp4"),
            "{r}"
        );
        assert!(
            r.contains("…/Video/MVI_0002.MP4: frame rate differs"),
            "{r}"
        );
        assert!(r.contains("mp42//mp42/mp41, 1/25000"), "{r}");
        assert!(r.contains("see ~/Movies"), "{r}");
    }
}
