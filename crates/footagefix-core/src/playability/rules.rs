//! The rule table: what documentation and reports say each player family does with a file.
//!
//! The table is a data file, `crates/footagefix-core/data/playability_rules.json`, built into
//! the program, so a row can be corrected without a code change. One row:
//!
//! ```json
//! { "id": "hevc.hev1.apple", "family": "apple",
//!   "when": { "video": ["hevc"], "label": ["hev1", "dvhe"] },
//!   "plays": "no", "reason": "label",
//!   "confidence": "reported", "source": "https://…", "checked": "2026-12-02" }
//! ```
//!
//! - `when` lists conditions; every one must hold. Keys: `container`, `video`, `label`,
//!   `chroma` (lists of accepted values), `min_bit_depth`, `max_bit_depth`, `audio` (any sound
//!   track's label in the list). A fact the file does not have never matches.
//! - `plays`: `yes`; `no` with a `reason` (`codec`, `container`, `label`); `issue` with an
//!   `issue` (`needs_extension` with a `detail`, `not_smooth`, `no_sound`); or `unknown`.
//! - A rule never says "damage": the table is about compatibility only.
//!
//! [`evaluate`] combines three parts for a family: the container row, the video row, and the
//! sound rows. When several rows of one part match, the most specific (most conditions) wins.
//! The parts combine worst first: no, then unknown, then issues (merged), then yes.

use std::sync::OnceLock;

use serde::Deserialize;

use super::{
    Confidence, Facts, FamilyResult, Issue, PlayerFamily, Plays, Reason, Source, WhyUnknown,
};

/// One row of the table.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub family: PlayerFamily,
    pub when: When,
    pub plays: RulePlays,
    #[serde(default)]
    pub reason: Option<RuleReason>,
    #[serde(default)]
    pub issue: Option<RuleIssue>,
    #[serde(default)]
    pub detail: Option<String>,
    pub confidence: Confidence,
    pub source: String,
    pub checked: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct When {
    #[serde(default)]
    pub container: Option<Vec<String>>,
    #[serde(default)]
    pub video: Option<Vec<String>>,
    #[serde(default)]
    pub label: Option<Vec<String>>,
    #[serde(default)]
    pub chroma: Option<Vec<String>>,
    #[serde(default)]
    pub min_bit_depth: Option<u32>,
    #[serde(default)]
    pub max_bit_depth: Option<u32>,
    #[serde(default)]
    pub audio: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RulePlays {
    Yes,
    No,
    Issue,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuleReason {
    Codec,
    Container,
    Label,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuleIssue {
    NeedsExtension,
    NotSmooth,
    NoSound,
}

/// Which part of the file a row is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Container,
    Video,
    Sound,
}

impl When {
    /// How many conditions the row sets.
    pub fn conditions(&self) -> usize {
        [
            self.container.is_some(),
            self.video.is_some(),
            self.label.is_some(),
            self.chroma.is_some(),
            self.min_bit_depth.is_some(),
            self.max_bit_depth.is_some(),
            self.audio.is_some(),
        ]
        .iter()
        .filter(|b| **b)
        .count()
    }

    pub fn part(&self) -> Part {
        if self.audio.is_some() {
            Part::Sound
        } else if self.video.is_some() || self.label.is_some() {
            Part::Video
        } else {
            Part::Container
        }
    }

    pub fn matches(&self, f: &Facts) -> bool {
        let one_of = |list: &Option<Vec<String>>, v: Option<&str>| match list {
            None => true,
            Some(l) => v.is_some_and(|v| l.iter().any(|x| x == v)),
        };
        one_of(&self.container, Some(&f.container))
            && one_of(&self.video, f.video.as_deref())
            && one_of(&self.label, f.label.as_deref())
            && one_of(&self.chroma, f.chroma.as_deref())
            && self
                .min_bit_depth
                .is_none_or(|m| f.bit_depth.is_some_and(|b| b >= m))
            && self
                .max_bit_depth
                .is_none_or(|m| f.bit_depth.is_none_or(|b| b <= m))
            && self
                .audio
                .as_ref()
                .is_none_or(|l| f.audio.iter().any(|a| l.contains(a)))
    }
}

impl Rule {
    /// The row as a result.
    pub fn plays(&self) -> Plays {
        let what = self.detail.clone().unwrap_or_default();
        match self.plays {
            RulePlays::Yes => Plays::Yes,
            RulePlays::Unknown => Plays::Unknown {
                why: WhyUnknown::Uncertain,
            },
            RulePlays::No => Plays::No {
                reason: match self.reason {
                    Some(RuleReason::Container) => Reason::ContainerNotSupported(what),
                    Some(RuleReason::Label) => Reason::LabelNotAccepted(what),
                    _ => Reason::CodecNotSupported(what),
                },
            },
            RulePlays::Issue => Plays::WithIssues {
                issues: vec![match self.issue {
                    Some(RuleIssue::NeedsExtension) => Issue::NeedsExtension { name: what },
                    Some(RuleIssue::NotSmooth) => Issue::NotSmooth { measured_fps: None },
                    _ => Issue::NoSound,
                }],
            },
        }
    }
}

const TABLE: &str = include_str!("../../data/playability_rules.json");

/// Parses the table. Errors name the row.
pub fn parse(json: &str) -> Result<Vec<Rule>, String> {
    serde_json::from_str(json).map_err(|e| format!("playability_rules.json: {e}"))
}

/// The built-in table.
pub fn table() -> &'static [Rule] {
    static T: OnceLock<Vec<Rule>> = OnceLock::new();
    T.get_or_init(|| parse(TABLE).expect("the built-in rule table parses (tested)"))
}

/// Worst first: no, unknown, issues, yes.
fn rank(p: &Plays) -> u8 {
    match p {
        Plays::No { .. } => 3,
        Plays::Unknown { .. } => 2,
        Plays::WithIssues { .. } => 1,
        Plays::Yes => 0,
    }
}

/// The rule result for one family.
pub fn evaluate(table: &[Rule], family: PlayerFamily, f: &Facts) -> FamilyResult {
    let mut used: Vec<&Rule> = Vec::new();
    for part in [Part::Container, Part::Video, Part::Sound] {
        let rows = table
            .iter()
            .filter(|r| r.family == family && r.when.part() == part && r.when.matches(f));
        if part == Part::Sound {
            used.extend(rows);
        } else if let Some(best) = rows.max_by_key(|r| r.when.conditions()) {
            used.push(best);
        }
    }
    // A file whose video no row knows is unknown, whatever its container says.
    let video_known = used.iter().any(|r| r.when.part() == Part::Video);
    let mut plays = Plays::Yes;
    let mut issues: Vec<Issue> = Vec::new();
    for r in &used {
        let p = r.plays();
        if let Plays::WithIssues { issues: i } = &p {
            issues.extend(i.iter().cloned());
        }
        if rank(&p) > rank(&plays) {
            plays = p;
        }
    }
    if !video_known && rank(&plays) < 2 {
        plays = Plays::Unknown {
            why: WhyUnknown::NotChecked,
        };
    } else if matches!(plays, Plays::WithIssues { .. }) {
        plays = Plays::WithIssues { issues };
    }
    let source = Source::Rule {
        id: if used.is_empty() {
            "none".into()
        } else {
            used.iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>()
                .join("+")
        },
        confidence: used
            .iter()
            .map(|r| r.confidence)
            .min()
            .unwrap_or(Confidence::Uncertain),
        checked: used
            .iter()
            .map(|r| r.checked.as_str())
            .min()
            .unwrap_or("")
            .to_string(),
    };
    FamilyResult {
        family,
        plays,
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playability::from_rules;

    fn facts(container: &str, label: &str, chroma: &str, depth: u32, audio: &[&str]) -> Facts {
        Facts {
            container: container.into(),
            video: crate::playability::video_codec(label).map(str::to_string),
            label: Some(label.into()),
            chroma: Some(chroma.into()),
            bit_depth: Some(depth),
            audio: audio.iter().map(|a| a.to_string()).collect(),
        }
    }

    #[test]
    fn every_rule_row_parses_and_is_well_formed() {
        let t = parse(TABLE).unwrap();
        assert!(t.len() > 100, "{}", t.len());
        let mut ids = std::collections::HashSet::new();
        for r in &t {
            assert!(ids.insert(r.id.clone()), "duplicate id {}", r.id);
            assert!(r.when.conditions() > 0, "{}: no condition", r.id);
            assert!(r.source.starts_with("https://"), "{}: source", r.id);
            assert_eq!(r.checked.len(), 10, "{}: checked date", r.id);
            match r.plays {
                RulePlays::No => assert!(r.reason.is_some(), "{}: no without a reason", r.id),
                RulePlays::Issue => assert!(r.issue.is_some(), "{}: issue without a kind", r.id),
                _ => {}
            }
            if r.issue == Some(RuleIssue::NeedsExtension) {
                assert!(r.detail.is_some(), "{}: which extension", r.id);
            }
        }
    }

    /// Two rows of one family with the same conditions must say the same thing: otherwise
    /// the answer depends on row order.
    #[test]
    fn no_two_rows_conflict() {
        let t = table();
        for (i, a) in t.iter().enumerate() {
            for b in &t[i + 1..] {
                if a.family == b.family && a.when == b.when {
                    assert!(
                        a.plays == b.plays && a.reason == b.reason && a.issue == b.issue,
                        "{} and {} conflict",
                        a.id,
                        b.id
                    );
                }
            }
        }
    }

    #[test]
    fn hev1_is_a_label_problem_for_apple_not_damage() {
        let p = from_rules(&facts("mp4", "hev1", "4:2:0", 8, &["mp4a"]));
        let apple = p.get(PlayerFamily::Apple).unwrap();
        assert!(
            matches!(
                &apple.plays,
                Plays::No {
                    reason: Reason::LabelNotAccepted(_)
                }
            ),
            "{apple:?}"
        );
        assert!(!apple.source.is_measured());
        assert_eq!(p.get(PlayerFamily::VlcClass).unwrap().plays, Plays::Yes);
        // The same file labelled hvc1 plays in Apple's players.
        let p = from_rules(&facts("mp4", "hvc1", "4:2:0", 8, &["mp4a"]));
        assert_eq!(p.get(PlayerFamily::Apple).unwrap().plays, Plays::Yes);
    }

    #[test]
    fn a_container_a_player_lacks_is_compatibility_and_sound_only_loses_sound() {
        let mxf = Facts {
            container: "mxf".into(),
            ..Facts::default()
        };
        let p = from_rules(&mxf);
        assert!(matches!(
            p.get(PlayerFamily::Apple).unwrap().plays,
            Plays::No {
                reason: Reason::ContainerNotSupported(_)
            }
        ));
        // The container is fine for VLC, but nothing says what the video is: unknown.
        assert!(matches!(
            p.get(PlayerFamily::VlcClass).unwrap().plays,
            Plays::Unknown { .. }
        ));
        // AC-3 sound in Chrome: plays without sound, never "won't play".
        let p = from_rules(&facts("mp4", "avc1", "4:2:0", 8, &["ac-3"]));
        assert_eq!(
            p.get(PlayerFamily::Chromium).unwrap().plays,
            Plays::WithIssues {
                issues: vec![Issue::NoSound]
            }
        );
        // No rule ever reports damage.
        for r in table() {
            assert!(!matches!(
                r.plays(),
                Plays::No {
                    reason: Reason::Damage(_)
                }
            ));
        }
    }
}
