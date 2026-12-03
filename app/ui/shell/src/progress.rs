//! The progress bar at the bottom of the window: a slim line with the phase, files done of
//! files to do, and the file being worked on, while the app indexes a folder, reads its
//! files, or makes preview frames. It hides when nothing runs.

use job_protocol::{Phase, ScanView};
use leptos::prelude::*;

use crate::model::thousands;
use crate::store::Store;

/// What the bar shows: the phase, done and total (`None`: not known yet), the current item.
#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    pub phase: &'static str,
    pub done: usize,
    pub total: Option<usize>,
    pub current: String,
}

/// The work running now, most important first: indexing, reading, then preview frames.
pub fn activity(store: Store) -> Option<Activity> {
    let scan = store.job.with(|j| scan_activity(j.phase, &j.scan));
    if scan.is_some() {
        return scan;
    }
    let w = store.preview_work.get()?;
    if w.total == 0 || !store.previews.get() {
        return None;
    }
    let current = w
        .current
        .and_then(|id| store.row(id))
        .map(|r| r.with(|r| r.name.clone()))
        .unwrap_or_default();
    Some(Activity {
        phase: "Building previews",
        done: w.done,
        total: Some(w.total),
        current,
    })
}

/// Indexing while the folder walk runs; reading while files wait for their diagnosis.
pub fn scan_activity(phase: Phase, s: &ScanView) -> Option<Activity> {
    if phase == Phase::Scanning && !s.walked {
        Some(Activity {
            phase: "Indexing",
            done: s.found as usize,
            total: None,
            current: s.current.clone(),
        })
    } else if s.read < s.found && phase != Phase::Empty {
        Some(Activity {
            phase: "Reading",
            done: s.read as usize,
            total: Some(s.found as usize),
            current: s.current.clone(),
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_names_the_phase_and_hides_when_idle() {
        let mut s = ScanView {
            found: 40,
            current: "card/DCIM".into(),
            ..ScanView::default()
        };
        let a = scan_activity(Phase::Scanning, &s).unwrap();
        assert_eq!((a.phase, a.done, a.total), ("Indexing", 40, None));
        s.walked = true;
        s.read = 12;
        s.current = "C0012.MP4".into();
        let a = scan_activity(Phase::Scanning, &s).unwrap();
        assert_eq!((a.phase, a.done, a.total), ("Reading", 12, Some(40)));
        assert_eq!(a.current, "C0012.MP4");
        // Files read again later (a drive that came back) show too.
        assert!(scan_activity(Phase::Ready, &s).is_some());
        s.read = 40;
        assert_eq!(scan_activity(Phase::Ready, &s), None);
        assert_eq!(scan_activity(Phase::Empty, &ScanView::default()), None);
    }
}

#[component]
pub fn Bar() -> impl IntoView {
    let store = expect_context::<Store>();
    let now = Memo::new(move |_| activity(store));
    move || {
        now.get().map(|a| {
            let frac = a.total.map(|t| a.done as f64 / t.max(1) as f64);
            let count = match a.total {
                Some(t) => format!("{} / {}", thousands(a.done), thousands(t)),
                None => format!("{} found", thousands(a.done)),
            };
            let pct = frac.map(|f| (f * 100.0).floor().to_string());
            view! {
                <div class="act" role="status" aria-live="off">
                    <div class="act-track" role="progressbar" aria-label=a.phase
                        aria-valuemin="0" aria-valuemax="100" aria-valuenow=pct>
                        {match frac {
                            Some(f) => view! { <i style=format!("width:{:.2}%", f * 100.0)></i> }.into_any(),
                            None => view! { <i class="busy"></i> }.into_any(),
                        }}
                    </div>
                    <span class="act-ph">{a.phase}</span>
                    <span class="act-n">{count}</span>
                    <span class="act-cur" title=a.current.clone()>{a.current.clone()}</span>
                </div>
            }
        })
    }
}
