//! The decision: healthy, healthy but limited, plays with a minor fault, needs repair, or cannot
//! check. It reads the player results of the families a person on this system probably uses
//! ([`likely`]) and FootageFix's own structure checks ([`Integrity`]).
//!
//! Rules (see `docs/design/playability.md`):
//!
//! - A codec, container or label that a player lacks never gives "needs repair". A repair
//!   cannot add a codec.
//! - A rule alone never gives "needs repair", and is never shown as a fact: its sentence says
//!   "expected".
//! - "Needs repair" names the players that fail.

use serde::Serialize;

use super::{
    Coverage, FamilyResult, Issue, Playability, PlayerFamily, Plays, Reason, Source, WhyUnknown,
};

/// What FootageFix's own structure checks say. They explain *why* a player fails and pick the
/// repair method; alone they decide only when no player can be checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Integrity {
    Intact,
    /// Under a second is missing at the end.
    MinorLoss,
    Damaged,
    /// The structure checks do not cover this format.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    /// Every likely player plays it, and at least one of them was measured.
    Healthy,
    /// No damage; at least one measured player plays it; another lacks something.
    HealthyLimited,
    /// Plays to its end; a little is missing there.
    MinorFault,
    /// A measured player fails because of damage, or no player can open this kind of file.
    NeedsRepair,
    /// The structure says damaged, but no player could be checked.
    ProbablyBroken,
    /// No player could be checked, and the structure shows no damage.
    CannotCheck,
}

/// The decision about one file.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Decision {
    pub kind: DecisionKind,
    /// One line for the file list: "Healthy. Plays in QuickTime Player and VLC."
    pub line: String,
    pub integrity: Integrity,
    /// The likely players that fail because of damage (for "needs repair") or that lack
    /// something (for "healthy, limited").
    pub failing: Vec<PlayerFamily>,
    /// The likely players measured to play the file.
    pub playing: Vec<PlayerFamily>,
}

/// The player families a person on this system probably uses.
pub fn likely() -> Vec<PlayerFamily> {
    if cfg!(target_os = "macos") {
        vec![PlayerFamily::Apple, PlayerFamily::VlcClass]
    } else if cfg!(windows) {
        vec![PlayerFamily::WindowsMedia, PlayerFamily::VlcClass]
    } else {
        vec![PlayerFamily::VlcClass]
    }
}

/// What the decision needs besides the player results.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// No player can open this kind of file at all (an MP4 whose index was never written, a
    /// Canon `.DAT`, data without a header), so there is nothing to check: the structure decides.
    pub no_player_opens: Option<String>,
    /// The structure's finding, in a few words, for "probably broken" ("the index is missing").
    pub finding: Option<String>,
    /// For a minor fault: what is missing ("the last 0.02 s of sound is missing").
    pub minor: Option<String>,
    /// Why no player could be checked, when known ("no decoder for Canon RAW on this computer").
    pub unchecked: Option<String>,
}

fn names(fs: &[PlayerFamily]) -> String {
    let n: Vec<&str> = fs.iter().map(|f| f.players()).collect();
    match n.as_slice() {
        [] => String::new(),
        [a] => a.to_string(),
        [a @ .., b] => format!("{} and {b}", a.join(", ")),
    }
}

fn measured(r: &FamilyResult) -> bool {
    r.source.is_measured() && !matches!(r.plays, Plays::Unknown { .. })
}

fn damage_issue(i: &Issue) -> bool {
    matches!(i, Issue::StopsEarly { .. } | Issue::Glitches { .. })
}

/// A measured failure caused by damage.
fn damaged(r: &FamilyResult) -> bool {
    measured(r)
        && match &r.plays {
            Plays::No { reason } => reason.is_damage(),
            Plays::WithIssues { issues } => issues.iter().any(damage_issue),
            _ => false,
        }
}

fn issue_text(i: &Issue) -> String {
    match i {
        Issue::NoPicture => "no picture".into(),
        Issue::NoSound => "no sound".into(),
        Issue::StopsEarly { .. } => "stops before the end".into(),
        Issue::Glitches { .. } => "damage near the end".into(),
        Issue::SeekingUnreliable => "seeking may show a broken picture".into(),
        Issue::NotSmooth { .. } => "may not play smoothly".into(),
        Issue::NeedsRename { to_extension } => format!("needs the name to end in .{to_extension}"),
        Issue::NeedsExtension { name } => format!("needs the {name}"),
    }
}

fn reason_text(r: &Reason) -> String {
    match r {
        Reason::Damage(_) => "the data is damaged".into(),
        Reason::CodecNotSupported(c) if c.trim().is_empty() => "it lacks this codec".into(),
        Reason::CodecNotSupported(c) => format!("no decoder for {}", c.trim()),
        Reason::ContainerNotSupported(_) => "it does not read this kind of file".into(),
        Reason::LabelNotAccepted(l) if l.trim().is_empty() => {
            "it refuses this file's HEVC label".into()
        }
        Reason::LabelNotAccepted(l) => format!("it refuses the HEVC label {}", l.trim()),
        Reason::Unfinished(why) => why.clone(),
    }
}

/// One sentence about one family, for the inspector. A rule says "expected"; a measurement
/// says what was checked.
/// `sentence`, for a file with this decision: when the file needs repair, a rule never says
/// "expected to play", because the rule knows only the format, not this copy.
pub fn sentence_in(r: &FamilyResult, decision: Option<&Decision>) -> String {
    let broken = decision.is_some_and(|d| {
        matches!(
            d.kind,
            DecisionKind::NeedsRepair | DecisionKind::ProbablyBroken
        )
    });
    if broken && !r.source.is_measured() && matches!(r.plays, Plays::Yes | Plays::WithIssues { .. })
    {
        return format!(
            "{} reads this kind of file, but this copy needs repair first (not checked here).",
            r.family.players()
        );
    }
    sentence(r)
}

pub fn sentence(r: &FamilyResult) -> String {
    let p = r.family.players();
    match &r.source {
        Source::Measured { coverage, .. } => {
            let how = match coverage {
                Coverage::OpenOnly => "checked here: it opens",
                Coverage::FirstAndLast => "checked here: the first and last seconds decode",
                Coverage::Sampled => "checked here: samples across the file decode",
                Coverage::Full => "checked here: the whole file decodes",
            };
            match &r.plays {
                Plays::Yes => format!("Plays in {p} ({how})."),
                Plays::WithIssues { issues } => format!(
                    "Plays in {p}, but {} (checked here).",
                    issues.iter().map(issue_text).collect::<Vec<_>>().join("; ")
                ),
                Plays::No {
                    reason: Reason::Damage(e),
                } => format!("Won't play in {p}: the data is damaged ({}).", plain(e)),
                Plays::No { reason } => {
                    format!(
                        "Won't open in {p}: {}. The file itself is fine (checked here).",
                        reason_text(reason)
                    )
                }
                Plays::Unknown { why } => match why {
                    WhyUnknown::ToolCannotCheck(_) => {
                        format!("Not checked in {p}: the check cannot read this file.")
                    }
                    WhyUnknown::TimedOut => format!("Not checked in {p}: the check took too long."),
                    _ => format!("Not checked in {p}: the check could not tell."),
                },
            }
        }
        Source::Rule { .. } => match &r.plays {
            Plays::No {
                reason: Reason::Unfinished(why),
            } => format!("Won't play in {p}: {why} (expected)."),
            Plays::Yes => format!("Expected to play in {p}."),
            Plays::WithIssues { issues } => format!(
                "Expected to play in {p}, but {}.",
                issues.iter().map(issue_text).collect::<Vec<_>>().join("; ")
            ),
            Plays::No { reason } => {
                format!("Not expected to play in {p}: {}.", reason_text(reason))
            }
            Plays::Unknown { .. } => format!("No information about {p}."),
        },
    }
}

/// A short clause about one likely family, for the list line.
fn clause(r: &FamilyResult) -> String {
    let p = r.family.players();
    match &r.plays {
        Plays::Yes => format!("Plays in {p}"),
        Plays::WithIssues { issues } => format!(
            "{p}: {}",
            issues.iter().map(issue_text).collect::<Vec<_>>().join(", ")
        ),
        Plays::No {
            reason: Reason::Damage(_) | Reason::Unfinished(_),
        } => format!("{p} can't play it"),
        Plays::No { reason } => format!("Won't open in {p} ({})", reason_text(reason)),
        Plays::Unknown { .. } => format!("Not checked in {p}"),
    }
}

/// Decides. `likely` is usually [`likely()`].
pub fn decide(
    p: &Playability,
    likely: &[PlayerFamily],
    integrity: Integrity,
    cx: &Context,
) -> Decision {
    let rs: Vec<&FamilyResult> = likely.iter().filter_map(|f| p.get(*f)).collect();
    let meas: Vec<&FamilyResult> = rs.iter().copied().filter(|r| measured(r)).collect();
    let playing: Vec<PlayerFamily> = meas
        .iter()
        .filter(|r| r.plays == Plays::Yes)
        .map(|r| r.family)
        .collect();
    let out = |kind, line: String, failing: Vec<PlayerFamily>| Decision {
        kind,
        line,
        integrity,
        failing,
        playing: playing.clone(),
    };
    let clauses = |only: &dyn Fn(&FamilyResult) -> bool| {
        rs.iter()
            .copied()
            .filter(|r| only(r))
            .map(clause)
            .collect::<Vec<_>>()
            .join(". ")
    };

    if let Some(why) = &cx.no_player_opens {
        return out(
            DecisionKind::NeedsRepair,
            format!("Needs repair. No player can open it: {why}."),
            likely.to_vec(),
        );
    }

    let damaged_fams: Vec<PlayerFamily> = meas
        .iter()
        .filter(|r| damaged(r))
        .map(|r| r.family)
        .collect();

    if integrity == Integrity::MinorLoss
        && !meas.is_empty()
        && meas.iter().all(|r| match &r.plays {
            Plays::Yes => true,
            Plays::WithIssues { issues } => issues
                .iter()
                .all(|i| damage_issue(i) || matches!(i, Issue::NoSound)),
            _ => false,
        })
    {
        let minor = cx
            .minor
            .clone()
            .unwrap_or_else(|| "a little is missing at the end".into());
        return out(
            DecisionKind::MinorFault,
            format!("Plays. {}.", capital(&minor)),
            Vec::new(),
        );
    }

    if !damaged_fams.is_empty() {
        let line = format!(
            "Needs repair. {}.",
            clauses(&|r: &FamilyResult| measured(r) || r.source.is_measured())
        );
        return out(DecisionKind::NeedsRepair, line, damaged_fams);
    }

    if meas.is_empty() {
        return match integrity {
            Integrity::Damaged | Integrity::MinorLoss => out(
                DecisionKind::ProbablyBroken,
                format!(
                    "Probably broken: {}. Not confirmed by a player.",
                    cx.finding
                        .clone()
                        .unwrap_or_else(|| "the structure is damaged".into())
                ),
                Vec::new(),
            ),
            _ => out(
                DecisionKind::CannotCheck,
                format!(
                    "Not checked: {}.{}",
                    cx.unchecked
                        .clone()
                        .unwrap_or_else(|| "no player check could run on this computer".into()),
                    if integrity == Integrity::Intact {
                        " The structure is complete."
                    } else {
                        ""
                    }
                ),
                Vec::new(),
            ),
        };
    }

    // The structure found damage that the start and end checks did not reach (damage in the
    // middle): it still needs repair.
    if integrity == Integrity::Damaged {
        let finding = cx
            .finding
            .clone()
            .unwrap_or_else(|| "part of the data is damaged".into());
        let mut line = format!("Needs repair. {}.", capital(&finding));
        if !playing.is_empty() {
            line.push_str(&format!(" {} play the start and the end.", names(&playing)));
        }
        return out(DecisionKind::NeedsRepair, line, Vec::new());
    }

    let all_yes = rs.len() == likely.len() && rs.iter().all(|r| r.plays == Plays::Yes);
    if all_yes && !playing.is_empty() {
        let expected: Vec<PlayerFamily> = rs
            .iter()
            .filter(|r| !r.source.is_measured())
            .map(|r| r.family)
            .collect();
        let mut line = format!("Healthy. Plays in {}.", names(&playing));
        if !expected.is_empty() {
            line.push_str(&format!(" Expected to play in {}.", names(&expected)));
        }
        return out(DecisionKind::Healthy, line, Vec::new());
    }

    let limited: Vec<PlayerFamily> = rs
        .iter()
        .filter(|r| r.plays != Plays::Yes)
        .map(|r| r.family)
        .collect();
    let works = meas.iter().any(|r| {
        matches!(r.plays, Plays::Yes)
            || matches!(&r.plays, Plays::WithIssues { issues } if !issues.iter().any(damage_issue))
    });
    if works {
        let mut line = String::from("Healthy.");
        if !playing.is_empty() {
            line.push_str(&format!(" Plays in {}.", names(&playing)));
        }
        let rest = clauses(&|r: &FamilyResult| r.plays != Plays::Yes);
        if !rest.is_empty() {
            line.push_str(&format!(" {rest}."));
        }
        return out(DecisionKind::HealthyLimited, line, limited);
    }
    out(
        DecisionKind::CannotCheck,
        format!("Not checked. {}.", clauses(&|_| true)),
        limited,
    )
}

/// A tool's message for people: without ffmpeg's `[h264 @ 0x…]` prefix or AVFoundation's
/// error domain, and without a final period.
fn plain(e: &str) -> String {
    let mut s = e.trim();
    while let Some(rest) = s.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        s = rest.1;
    }
    let s = s.strip_prefix("AVFoundationErrorDomain ").unwrap_or(s);
    let s = match s.split_once(": ") {
        Some((code, msg))
            if code
                .trim_start_matches('-')
                .chars()
                .all(|c| c.is_ascii_digit()) =>
        {
            msg
        }
        _ => s,
    };
    s.trim_end_matches('.').to_string()
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Confidence, Probe};
    use super::*;

    const APPLE: PlayerFamily = PlayerFamily::Apple;
    const VLC: PlayerFamily = PlayerFamily::VlcClass;

    fn m(family: PlayerFamily, plays: Plays) -> FamilyResult {
        FamilyResult {
            family,
            plays,
            source: Source::Measured {
                probe: Probe::Ffmpeg,
                coverage: Coverage::FirstAndLast,
                os: "test".into(),
                probe_version: 1,
            },
        }
    }

    fn rule(family: PlayerFamily, plays: Plays) -> FamilyResult {
        FamilyResult {
            family,
            plays,
            source: Source::Rule {
                id: "test".into(),
                confidence: Confidence::Documented,
                checked: "2026-12-02".into(),
            },
        }
    }

    fn decide2(rs: Vec<FamilyResult>, i: Integrity, cx: Context) -> Decision {
        decide(
            &Playability {
                results: rs,
                ..Playability::default()
            },
            &[APPLE, VLC],
            i,
            &cx,
        )
    }

    fn damage() -> Plays {
        Plays::No {
            reason: Reason::Damage("Invalid NAL unit size".into()),
        }
    }

    #[test]
    fn every_likely_player_measured_yes_is_healthy() {
        let d = decide2(
            vec![m(APPLE, Plays::Yes), m(VLC, Plays::Yes)],
            Integrity::Intact,
            Context::default(),
        );
        assert_eq!(d.kind, DecisionKind::Healthy);
        assert_eq!(d.line, "Healthy. Plays in QuickTime Player and VLC.");
    }

    #[test]
    fn a_missing_codec_is_limited_never_needs_repair() {
        let hev1 = Plays::No {
            reason: Reason::LabelNotAccepted("hev1".into()),
        };
        let d = decide2(
            vec![m(APPLE, hev1), m(VLC, Plays::Yes)],
            Integrity::Intact,
            Context::default(),
        );
        assert_eq!(d.kind, DecisionKind::HealthyLimited);
        assert_eq!(
            d.line,
            "Healthy. Plays in VLC. Won't open in QuickTime Player (it refuses the HEVC label hev1)."
        );
        assert_eq!(d.failing, vec![APPLE]);
    }

    #[test]
    fn measured_damage_needs_repair_and_names_the_players() {
        let d = decide2(
            vec![m(APPLE, damage()), m(VLC, damage())],
            Integrity::Unknown,
            Context::default(),
        );
        assert_eq!(d.kind, DecisionKind::NeedsRepair);
        assert_eq!(
            d.line,
            "Needs repair. QuickTime Player can't play it. VLC can't play it."
        );
        assert_eq!(d.failing, vec![APPLE, VLC]);
    }

    #[test]
    fn a_rule_alone_never_needs_repair() {
        let d = decide2(
            vec![
                rule(APPLE, damage()),
                rule(
                    VLC,
                    Plays::No {
                        reason: Reason::CodecNotSupported("x".into()),
                    },
                ),
            ],
            Integrity::Intact,
            Context::default(),
        );
        assert_ne!(d.kind, DecisionKind::NeedsRepair);
        assert_eq!(d.kind, DecisionKind::CannotCheck);
    }

    #[test]
    fn a_short_end_that_plays_is_a_minor_fault() {
        let end = Plays::WithIssues {
            issues: vec![Issue::Glitches {
                spans: vec![(1.0, 2.0)],
            }],
        };
        let d = decide2(
            vec![m(APPLE, Plays::Yes), m(VLC, end)],
            Integrity::MinorLoss,
            Context {
                minor: Some("the last 0.02 s of sound is missing".into()),
                ..Context::default()
            },
        );
        assert_eq!(d.kind, DecisionKind::MinorFault);
        assert_eq!(d.line, "Plays. The last 0.02 s of sound is missing.");
    }

    #[test]
    fn nothing_measured_falls_back_to_the_structure_and_says_so() {
        let unk = |f| {
            m(
                f,
                Plays::Unknown {
                    why: WhyUnknown::ToolCannotCheck("no decoder".into()),
                },
            )
        };
        let d = decide2(
            vec![unk(APPLE), unk(VLC)],
            Integrity::Damaged,
            Context {
                finding: Some("the index is damaged".into()),
                ..Context::default()
            },
        );
        assert_eq!(d.kind, DecisionKind::ProbablyBroken);
        assert_eq!(
            d.line,
            "Probably broken: the index is damaged. Not confirmed by a player."
        );
        let d = decide2(
            vec![unk(APPLE), unk(VLC)],
            Integrity::Intact,
            Context {
                unchecked: Some("no decoder for Canon RAW on this computer".into()),
                ..Context::default()
            },
        );
        assert_eq!(d.kind, DecisionKind::CannotCheck);
        assert_eq!(
            d.line,
            "Not checked: no decoder for Canon RAW on this computer. The structure is complete."
        );
    }

    #[test]
    fn damage_in_the_middle_found_by_the_structure_still_needs_repair() {
        let d = decide2(
            vec![m(APPLE, Plays::Yes), m(VLC, Plays::Yes)],
            Integrity::Damaged,
            Context {
                finding: Some("60 frames from 0.8 s point to damaged data".into()),
                ..Context::default()
            },
        );
        assert_eq!(d.kind, DecisionKind::NeedsRepair);
    }

    #[test]
    fn tool_messages_are_shown_without_their_prefixes() {
        assert_eq!(
            plain("[h264 @ 0x7c] Invalid NAL unit size (0 > 903)."),
            "Invalid NAL unit size (0 > 903)"
        );
        assert_eq!(
            plain("AVFoundationErrorDomain -11821: Cannot Decode"),
            "Cannot Decode"
        );
    }

    #[test]
    fn a_rule_sentence_says_expected() {
        let r = rule(PlayerFamily::Premiere, Plays::Yes);
        assert_eq!(sentence(&r), "Expected to play in Premiere Pro.");
        let r = m(APPLE, Plays::Yes);
        assert!(sentence(&r).starts_with("Plays in QuickTime Player (checked here"));
    }

    #[test]
    fn a_rule_never_says_expected_to_play_for_a_file_that_needs_repair() {
        let broken = decide2(
            vec![m(APPLE, Plays::Yes), m(VLC, Plays::Yes)],
            Integrity::Damaged,
            Context::default(),
        );
        assert_eq!(broken.kind, DecisionKind::NeedsRepair);
        let r = rule(PlayerFamily::Premiere, Plays::Yes);
        let s = sentence_in(&r, Some(&broken));
        assert!(
            s.contains("needs repair first") && !s.contains("Expected"),
            "{s}"
        );
        let healthy = decide2(
            vec![m(APPLE, Plays::Yes), m(VLC, Plays::Yes)],
            Integrity::Intact,
            Context::default(),
        );
        assert_eq!(
            sentence_in(&r, Some(&healthy)),
            "Expected to play in Premiere Pro."
        );
    }

    #[test]
    fn an_unfinished_recording_wont_play_in_any_player_as_a_rule() {
        let mut p = Playability {
            results: vec![
                m(
                    VLC,
                    Plays::No {
                        reason: Reason::Damage("moov atom not found".into()),
                    },
                ),
                m(
                    APPLE,
                    Plays::Unknown {
                        why: WhyUnknown::ToolCannotCheck("no reader".into()),
                    },
                ),
            ],
            ..Playability::default()
        };
        super::super::mark_unfinished(&mut p);
        assert_eq!(p.results.len(), PlayerFamily::ALL.len());
        // A measured "won't play" stays; a measurement that could not tell gives way.
        assert!(p.get(VLC).unwrap().source.is_measured());
        let apple = p.get(APPLE).unwrap();
        assert!(!apple.source.is_measured());
        assert_eq!(
            sentence(apple),
            "Won't play in QuickTime Player: unfinished recording: no index (expected)."
        );
        assert!(apple_is_damage(apple));
    }

    fn apple_is_damage(r: &FamilyResult) -> bool {
        matches!(&r.plays, Plays::No { reason } if reason.is_damage())
    }

    #[test]
    fn no_player_opens_a_file_without_its_index() {
        let d = decide2(
            vec![],
            Integrity::Damaged,
            Context {
                no_player_opens: Some("its index was never written".into()),
                ..Context::default()
            },
        );
        assert_eq!(d.kind, DecisionKind::NeedsRepair);
        assert_eq!(
            d.line,
            "Needs repair. No player can open it: its index was never written."
        );
    }
}
