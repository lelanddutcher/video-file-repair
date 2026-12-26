//! Private agent mode: what the back-end sends the page (`app/src-tauri/src/agent.rs`).
//!
//! The page gets one [`AgentView`] when it subscribes and one after each change. Names and paths
//! in these types are for the person's own screen. Errors are words from a fixed list, never a
//! system message, because an error can end up in the web view's log.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentPhase {
    #[default]
    Off,
    Starting,
    On,
    Stopping,
}

/// Which folder "Choose…" is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentFolder {
    Input,
    Healthy,
    Out,
}

/// How many files are where. Each file to repair counts once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCounts {
    pub files: usize,
    pub unread: usize,
    pub open: usize,
    pub repaired: usize,
    pub closed: usize,
    pub healthy: usize,
    /// Empty, not a video, or not readable.
    pub other: usize,
    pub unreadable_folders: usize,
    /// Repaired files that are not there any more. Their results stay.
    #[serde(default)]
    pub earlier: usize,
    /// A repair runs now.
    pub working: bool,
}

/// A session that is already in the output folder. The person decides whether to go on with it:
/// somebody else could have put it there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFound {
    pub out: String,
    /// The folders of the session.
    pub inputs: Vec<String>,
    pub healthy: Vec<String>,
    /// The session tells the agent less.
    pub strict: bool,
    pub counts: AgentCounts,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentView {
    pub phase: AgentPhase,
    /// Another number for each start.
    #[serde(default)]
    pub run: u64,
    /// The folders, as the person knows them. Empty: not chosen yet.
    pub inputs: Vec<String>,
    pub healthy: Vec<String>,
    pub out: Option<String>,
    pub strict: bool,
    pub separate_user: bool,
    /// The system can tell users apart here (macOS, Linux).
    pub can_check_user: bool,
    /// The output folder holds a session: names and a log to look at, or to forget.
    pub session: bool,
    /// The lines that connect Claude Code with no other tools. Empty unless on.
    pub commands: String,
    /// There are no commands: the path of the app has a character that nobody can see or copy.
    #[serde(default)]
    pub odd_program: bool,
    /// The settings for another MCP client.
    pub other_client: String,
    /// Other users of the computer cannot enter the folders.
    pub folders_closed: bool,
    /// The weakest protection of all agents that are connected now: `none`, `folder_open`,
    /// `separate_user` or `not_checked`.
    pub protection: Option<String>,
    /// The last connection that came was turned away: only a separate user may connect.
    pub refused: bool,
    /// An agent was connected since the start.
    pub met: bool,
    /// The person has to answer first ([`AgentFound`]). `out` is not chosen until then.
    pub found: Option<AgentFound>,
    pub counts: Option<AgentCounts>,
    /// Messages from the agent since the start.
    pub requests: u64,
    /// Why the last start or step failed (a word).
    pub failed: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentPlace {
    Unread,
    Open,
    Repaired,
    Closed,
    Healthy,
    Other,
    LendsOnly,
    /// On a network drive or a system drive that only the saved session names: nobody looked.
    NotChecked,
}

/// One file with its real name and the id that the agent knows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFile {
    /// Empty for a new file that the agent does not know yet.
    pub id: String,
    pub name: String,
    /// The subfolder, or empty.
    pub folder: String,
    pub place: AgentPlace,
    /// Why the agent closed it (a word).
    pub reason: Option<String>,
    /// The repaired file's name, while it is where FootageFix put it.
    pub output: Option<String>,
}

/// One message, exactly as it was sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessage {
    pub n: u64,
    /// UTC, `2026-12-22T18:04:05Z`.
    pub time: String,
    pub to_agent: bool,
    /// The tool that was asked for, when there is one.
    pub tool: Option<String>,
    pub text: String,
    /// This line of the log is cut or was changed. There is no text.
    #[serde(default)]
    pub damaged: bool,
}

/// A part of the log, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLog {
    pub total: usize,
    pub messages: Vec<AgentMessage>,
}
