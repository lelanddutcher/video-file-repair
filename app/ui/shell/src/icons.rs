//! Icons from concept E, as 16×16 SVG paths. Each outcome differs in shape as well as colour
//! (filled check, half disc, dashed ring, dotted ring, cross ring, spinner).

use job_protocol::Status;
use leptos::prelude::*;

pub const FULL: &str = r##"<circle cx="8" cy="8" r="6.6" fill="currentColor" stroke="none"/><path d="M5.1 8.2l2 2 3.8-4.2" stroke="#fff" stroke-width="1.8"/>"##;
pub const INFO: &str = r#"<circle cx="8" cy="8" r="6"/><path d="M8 7.2v3.6"/><circle cx="8" cy="5.1" r=".5" fill="currentColor"/>"#;
pub const BARCODE: &str = r#"<path d="M3 3v10M5.5 3v10M7.5 3v10M10.5 3v10M13 3v10"/>"#;
pub const ROWS: &str = r#"<rect x="2" y="3" width="12" height="4" rx="1"/><rect x="2" y="9" width="12" height="4" rx="1"/>"#;
pub const LIST: &str = r#"<path d="M2.5 4h11M2.5 8h11M2.5 12h11"/>"#;
pub const PARTLY: &str = r#"<circle cx="8" cy="8" r="6.2"/><path d="M8 1.8a6.2 6.2 0 0 0 0 12.4z" fill="currentColor"/>"#;
pub const UNSUP: &str = r#"<circle cx="8" cy="8" r="6.2"/><circle cx="5.2" cy="8" r=".6" fill="currentColor"/><circle cx="8" cy="8" r=".6" fill="currentColor"/><circle cx="10.8" cy="8" r=".6" fill="currentColor"/>"#;
pub const EMPTY: &str =
    r#"<circle cx="8" cy="8" r="6.2" stroke-dasharray="2.4 2"/><path d="M5.6 8h4.8"/>"#;
pub const FAILED: &str =
    r#"<circle cx="8" cy="8" r="6.2"/><path d="M5.8 5.8l4.4 4.4M10.2 5.8l-4.4 4.4"/>"#;
pub const NEEDS: &str =
    r#"<rect x="2" y="3.5" width="12" height="9" rx="2"/><path d="M8 6.2v3.6M6.2 8h3.6"/>"#;
pub const READY: &str =
    r#"<circle cx="8" cy="8" r="6.2"/><path d="M6.7 5.6l3.5 2.4-3.5 2.4z" fill="currentColor"/>"#;
/// Not read yet: a dashed circle with a pause (the drive did not answer).
pub const UNREAD: &str = r#"<circle cx="8" cy="8" r="6.2" stroke-dasharray="1.6 2.2"/><path d="M6.6 5.8v4.4M9.4 5.8v4.4"/>"#;
pub const QUEUED: &str = r#"<circle cx="8" cy="8" r="6.2" stroke-dasharray="1.6 2.2"/>"#;
pub const ACTIVE: &str = r#"<path d="M8 1.8a6.2 6.2 0 0 1 6.2 6.2" stroke-width="2"/><circle cx="8" cy="8" r="6.2" opacity=".25"/>"#;
pub const HEALTHY: &str = r#"<circle cx="8" cy="8" r="6.2"/><path d="M5.2 8.2l2 2 3.6-4"/>"#;
pub const FOLDER: &str = r#"<path d="M2 4.4a1 1 0 0 1 1-1h3l1.4 1.5H13a1 1 0 0 1 1 1V12a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1z"/>"#;
/// Out of the way, into another folder.
pub const AWAY: &str = r#"<path d="M14 7V5.9a1 1 0 0 0-1-1H7.4L6 3.4H3a1 1 0 0 0-1 1V12a1 1 0 0 0 1 1h4"/><path d="M9 11h5M12 8.9l2.1 2.1-2.1 2.1"/>"#;
pub const CHEV: &str = r#"<path d="M6 4l4 4-4 4"/>"#;
pub const X: &str = r#"<path d="M4 4l8 8M12 4l-8 8"/>"#;
pub const SEARCH: &str = r#"<circle cx="7" cy="7" r="4.3"/><path d="M10.2 10.2L13.5 13.5"/>"#;
pub const SUN: &str = r#"<circle cx="8" cy="8" r="2.7"/><path d="M8 1.5v1.6M8 12.9v1.6M1.5 8h1.6M12.9 8h1.6M3.4 3.4l1.1 1.1M11.5 11.5l1.1 1.1M3.4 12.6l1.1-1.1M11.5 4.5l1.1-1.1"/>"#;
pub const MOON: &str = r#"<path d="M13 9.6A5.6 5.6 0 1 1 6.4 3a4.4 4.4 0 0 0 6.6 6.6z"/>"#;
pub const LOCK: &str = r#"<rect x="3.2" y="7" width="9.6" height="6.8" rx="1.8"/><path d="M5.4 7V5.4a2.6 2.6 0 0 1 5.2 0V7"/>"#;
pub const SHIELD: &str = r#"<path d="M8 1.8l5 1.8v4.2c0 3-2.2 5-5 6.4-2.8-1.4-5-3.4-5-6.4V3.6z"/><path d="M5.8 8l1.5 1.5L10.4 6.6"/>"#;
pub const PLAY: &str = r#"<path d="M5 3.2l7.6 4.8L5 12.8z" fill="currentColor"/>"#;
pub const PAUSE: &str = r#"<path d="M5.4 3.5v9M10.6 3.5v9" stroke-width="2"/>"#;
pub const STOP: &str = r#"<rect x="4" y="4" width="8" height="8" rx="1.5" fill="currentColor"/>"#;
pub const REVEAL: &str = r#"<path d="M9 2.5h4.5V7M13.5 2.5L7.5 8.5M11 10v2.6a1 1 0 0 1-1 1H3.4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1H6"/>"#;
pub const DOWN: &str = r#"<path d="M8 2.5v8M4.6 7.4L8 10.8l3.4-3.4M3 13.5h10"/>"#;
pub const PLUS: &str = r#"<path d="M8 3.2v9.6M3.2 8h9.6"/>"#;
pub const ALL: &str = r#"<rect x="2" y="3" width="12" height="3" rx="1"/><rect x="2" y="7" width="12" height="3" rx="1"/><rect x="2" y="11" width="8" height="2.4" rx="1"/>"#;
pub const FILM: &str = r#"<rect x="2" y="3" width="12" height="10" rx="1.6"/><path d="M5.2 3v10M10.8 3v10M2 6h3.2M2 10h3.2M10.8 6H14M10.8 10H14"/>"#;
pub const CAM: &str = r#"<rect x="2" y="4.6" width="12" height="8" rx="1.8"/><circle cx="8" cy="8.6" r="2.2"/><path d="M5.5 4.6l.9-1.6h3.2l.9 1.6"/>"#;
pub const RETRY: &str = r#"<path d="M2.8 8a5.2 5.2 0 1 0 1.7-3.8M2.6 2.4v2.4h2.4"/>"#;
pub const AUDIO: &str = r#"<path d="M2.5 6v4M5 4v8M7.5 2.8v10.4M10 5v6M12.5 6.6v2.8"/>"#;
pub const VIDEO: &str =
    r#"<rect x="2" y="3.8" width="8.4" height="8.4" rx="1.8"/><path d="M10.4 7l3.6-2v6l-3.6-2z"/>"#;

pub const FLAG: &str = r#"<path d="M4 14V2.5M4 3h7.5L10 6l1.5 3H4"/>"#;
pub const CHECK: &str = r#"<path d="M3.5 8.5l3 3 6-7"/>"#;
pub const BANG: &str = r#"<path d="M8 3v6M8 12.6v.1"/>"#;
pub const GEAR: &str = r#"<circle cx="8" cy="8" r="2.2"/><path d="M8 1.6v1.8M8 12.6v1.8M1.6 8h1.8M12.6 8h1.8M3.5 3.5l1.3 1.3M11.2 11.2l1.3 1.3M3.5 12.5l1.3-1.3M11.2 4.8l1.3-1.3"/><circle cx="8" cy="8" r="4.4"/>"#;
pub const SCALE: &str = r#"<path d="M2 11.5h12M2 9.5v4M14 9.5v4M5 11.5v-1.5M8 11.5v-2.5M11 11.5v-1.5M2.5 4.5h6M2.5 6.5h10"/>"#;

/// An icon. `class` is added to `i` (for example `spin`).
pub fn icon(paths: &'static str, class: &'static str) -> impl IntoView {
    view! { <svg class=format!("i {class}") viewBox="0 0 16 16" aria-hidden="true" inner_html=paths></svg> }
}

/// The icon of a status.
pub fn status_icon(s: Status) -> &'static str {
    match s {
        Status::Reading => ACTIVE,
        Status::Unread => UNREAD,
        Status::Ready => READY,
        Status::NeedsClip => NEEDS,
        Status::Unsupported => UNSUP,
        Status::Empty => EMPTY,
        Status::Healthy => HEALTHY,
        Status::Waiting => QUEUED,
        Status::Repairing => ACTIVE,
        Status::Recovered => FULL,
        Status::Partly => PARTLY,
        Status::Failed => FAILED,
    }
}

/// The CSS colour variable of a status (concept E's `--c-*` tokens).
pub fn status_color(s: Status) -> &'static str {
    match s {
        Status::Reading => "var(--c-probing)",
        Status::Unread => "var(--c-queued)",
        Status::Ready => "var(--c-ready)",
        Status::NeedsClip => "var(--c-needs)",
        Status::Unsupported | Status::Empty => "var(--c-unsup)",
        Status::Healthy => "var(--c-full)",
        Status::Waiting => "var(--c-queued)",
        Status::Repairing => "var(--c-active)",
        Status::Recovered => "var(--c-full)",
        Status::Partly => "var(--c-partly)",
        Status::Failed => "var(--c-failed)",
    }
}

pub fn status_color_var(s: Status) -> &'static str {
    let c = status_color(s);
    &c[4..c.len() - 1]
}

/// Spinning statuses.
pub fn spins(s: Status) -> bool {
    matches!(s, Status::Reading | Status::Repairing)
}
