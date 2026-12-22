//! The progress bar at the bottom of the window: a slim line with the phase, files done of
//! files to do, and the file being worked on, while the app indexes a folder, reads its
//! files, or makes preview frames. When files repair while the scan goes on ("Repair as files
//! are found"), the bar shows the repairs too: files repaired of files queued, how many came
//! back, and a second small track. It hides when nothing runs.

use job_protocol::i18n::tr;
use job_protocol::{Phase, RepairView, ScanView, Status};
use job_protocol::{key, t, tn};
use leptos::prelude::*;

use crate::model::thousands;
use crate::store::Store;

/// What the bar shows: the phase, done and total (`None`: not known yet), the current item,
/// and the repairs that run beside the scan.
#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    pub phase: &'static str,
    pub done: usize,
    pub total: Option<usize>,
    pub current: String,
    pub repair: Option<RepairPart>,
}

/// Repairs running while the scan goes on.
#[derive(Clone, Debug, PartialEq)]
pub struct RepairPart {
    pub done: usize,
    pub total: usize,
    pub fraction: f64,
    pub recovered: usize,
    pub paused: bool,
}

/// The repair part of the bar: only while the scan runs and repairs are queued (otherwise the
/// footer shows the repairs).
pub fn repair_part(phase: Phase, r: &RepairView, recovered: usize) -> Option<RepairPart> {
    (phase == Phase::Repairing && r.total > 0).then_some(RepairPart {
        done: r.done as usize,
        total: r.total as usize,
        fraction: r.fraction,
        recovered,
        paused: r.paused,
    })
}

/// The work running now, most important first: indexing, reading, then preview frames.
pub fn activity(store: Store) -> Option<Activity> {
    let recovered = store.with_rows(|rows| rows.filter(|r| r.status == Status::Recovered).count());
    let scan = store.job.with(|j| {
        scan_activity(j.phase, &j.scan).map(|mut a| {
            a.repair = repair_part(j.phase, &j.repair, recovered);
            a
        })
    });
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
        phase: key!("Building previews"),
        done: w.done,
        total: Some(w.total),
        current,
        repair: None,
    })
}

/// Indexing while the folder walk runs; reading while files wait for their diagnosis. Both
/// show in any phase but Empty: files can repair while the scan goes on.
pub fn scan_activity(phase: Phase, s: &ScanView) -> Option<Activity> {
    if phase == Phase::Empty {
        None
    } else if !s.walked {
        Some(Activity {
            phase: key!("Indexing"),
            done: s.found as usize,
            total: None,
            current: s.current.clone(),
            repair: None,
        })
    } else if s.read < s.found {
        Some(Activity {
            phase: key!("Reading"),
            done: s.read as usize,
            total: Some(s.found as usize),
            current: s.current.clone(),
            repair: None,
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

    #[test]
    fn the_bar_shows_the_scan_and_the_repairs_beside_it() {
        let s = ScanView {
            found: 300,
            current: "Shoot/day2".into(),
            ..ScanView::default()
        };
        // Repairs run while the walk goes on: still "Indexing", plus the repairs.
        let a = scan_activity(Phase::Repairing, &s).unwrap();
        assert_eq!(a.phase, "Indexing");
        let r = RepairView {
            done: 12,
            total: 40,
            fraction: 0.3,
            ..RepairView::default()
        };
        let p = repair_part(Phase::Repairing, &r, 11).unwrap();
        assert_eq!((p.done, p.total, p.recovered), (12, 40, 11));
        assert_eq!(repair_part(Phase::Scanning, &r, 0), None);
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
                None => tn!(a.done, "{n} found", "{n} found"),
            };
            let pct = frac.map(|f| (f * 100.0).floor().to_string());
            view! {
                <div class="act" role="status" aria-live="off">
                    <div class="act-track" role="progressbar" aria-label=tr(a.phase)
                        aria-valuemin="0" aria-valuemax="100" aria-valuenow=pct>
                        {match frac {
                            Some(f) => view! { <i style=format!("width:{:.2}%", f * 100.0)></i> }.into_any(),
                            None => view! { <i class="busy"></i> }.into_any(),
                        }}
                    </div>
                    <span class="act-ph">{tr(a.phase)}</span>
                    <span class="act-n">{count}</span>
                    <span class="act-cur" title=a.current.clone()>{a.current.clone()}</span>
                    {a.repair.map(|r| {
                        let pct = (r.fraction * 100.0).floor().to_string();
                        view! {
                            <span class="act-rep">
                                <span class="act-ph">{if r.paused { t!("Repairs paused") } else { t!("Repairing") }}</span>
                                <span class="act-rt" role="progressbar" aria-label=t!("Repair progress")
                                    aria-valuemin="0" aria-valuemax="100" aria-valuenow=pct>
                                    <i style=format!("width:{:.2}%", r.fraction * 100.0)></i></span>
                                <span class="act-n">{format!("{} / {}", thousands(r.done), thousands(r.total))}</span>
                                <span class="act-ok">{tn!(r.recovered, "{n} recovered", "{n} recovered")}</span>
                            </span>
                        }
                    })}
                </div>
            }
        })
    }
}
