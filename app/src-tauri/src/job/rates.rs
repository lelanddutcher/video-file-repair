//! "Which frame rate did you film at?": asked when the engine had to guess.
//!
//! A repair that found no record of each frame's length gives every frame the healthy clip's
//! (`FrameTiming::Constant`). The inspector then shows the usual rates as buttons
//! ([`question`]). Pressing one sends the action [`ACTION`]`:<num>/<den>`; the file is repaired
//! again with `FixOptions::frame_rate`, into a new file.
//!
//! **The hook for better guesses:** [`likely`] returns the rates that something in the recording
//! speaks for, most likely first, each with one sentence that says why ("The sound is as long as
//! the picture at this rate."). It returns none today. When the engine works out rates (from the
//! sound's length, or from clips beside the file) and puts them in its report, read them there.
//! Nothing else has to change: the page already shows likely rates first, with the reason. Add
//! the reasons to the translations (`app/protocol/locales`).

use footagefix_core::pipeline::FixReport;
use footagefix_core::pipeline::generic::{FrameRate, FrameTiming};
use job_protocol::{RateChoice, RateQuestion};

/// The inspector action; the rate as a fraction follows a colon.
pub const ACTION: &str = "frame_rate";

/// The rates cameras, phones and screen recorders use.
const USUAL: [(u32, u32); 8] = [
    (24000, 1001),
    (24, 1),
    (25, 1),
    (30000, 1001),
    (30, 1),
    (50, 1),
    (60000, 1001),
    (60, 1),
];

/// A rate that something in the recording speaks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Likely {
    pub rate: FrameRate,
    /// One sentence for the person.
    pub why: String,
}

/// The likely rates of this report, best first. See the module's text: this is the hook.
pub fn likely(_report: &FixReport) -> Vec<Likely> {
    Vec::new()
}

/// What to ask about a repaired file, when its frame timing is a guess or was chosen before.
pub fn question(timing: Option<&FrameTiming>, likely: &[Likely]) -> Option<RateQuestion> {
    let (fps, chosen) = match timing? {
        FrameTiming::Constant { fps, .. } => (*fps, false),
        FrameTiming::Chosen { fps } => (*fps, true),
        _ => return None,
    };
    let is_now = |r: FrameRate| (r.fps() - fps).abs() < 0.005;
    let choice = |r: FrameRate, why: Option<String>| RateChoice {
        action: format!("{ACTION}:{}/{}", r.num, r.den),
        fps: r.fps(),
        now: is_now(r),
        why,
    };
    let mut choices: Vec<RateChoice> = likely
        .iter()
        .map(|l| choice(l.rate, Some(l.why.clone())))
        .collect();
    for (num, den) in USUAL {
        let r = FrameRate { num, den };
        if !likely
            .iter()
            .any(|l| (l.rate.fps() - r.fps()).abs() < 0.005)
        {
            choices.push(choice(r, None));
        }
    }
    Some(RateQuestion {
        fps,
        chosen,
        choices,
    })
}

/// The rate in an action: `frame_rate:30000/1001`.
pub fn parse(action: &str) -> Option<FrameRate> {
    let (num, den) = action
        .strip_prefix(ACTION)?
        .strip_prefix(':')?
        .split_once('/')?;
    FrameRate::new(num.parse().ok()?, den.parse().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_guess_or_a_choice_is_asked_about() {
        assert_eq!(question(None, &[]), None);
        assert_eq!(question(Some(&FrameTiming::OwnIndex), &[]), None);
        assert_eq!(
            question(Some(&FrameTiming::Headers { frames: 9, of: 10 }), &[]),
            None
        );
        let q = question(
            Some(&FrameTiming::Constant {
                fps: 30000.0 / 1001.0,
                clip_varies: false,
            }),
            &[],
        )
        .unwrap();
        assert!(!q.chosen);
        assert_eq!(q.choices.len(), USUAL.len());
        // 29.97 is what the file has now; 30 is another rate.
        let now: Vec<&str> = q
            .choices
            .iter()
            .filter(|c| c.now)
            .map(|c| c.action.as_str())
            .collect();
        assert_eq!(now, ["frame_rate:30000/1001"]);
        assert!(
            question(Some(&FrameTiming::Chosen { fps: 25.0 }), &[])
                .unwrap()
                .chosen
        );
    }

    #[test]
    fn likely_rates_come_first_with_their_reason_and_once() {
        let l = [Likely {
            rate: FrameRate::new(50, 1).unwrap(),
            why: "The sound says so.".into(),
        }];
        let q = question(
            Some(&FrameTiming::Constant {
                fps: 25.0,
                clip_varies: false,
            }),
            &l,
        )
        .unwrap();
        assert_eq!(q.choices[0].why.as_deref(), Some("The sound says so."));
        assert_eq!(q.choices.len(), USUAL.len());
    }

    #[test]
    fn actions_carry_exact_rates_and_refuse_nonsense() {
        let r = parse("frame_rate:24000/1001").unwrap();
        assert!((r.fps() - 23.976).abs() < 0.001);
        for bad in [
            "frame_rate:0/1",
            "frame_rate:25/0",
            "frame_rate:x/1",
            "frame_rate",
            "other:25/1",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }
}
