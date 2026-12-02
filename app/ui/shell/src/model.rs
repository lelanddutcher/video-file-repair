//! The list's logic, with no web code: filter, sort, group, the virtual layout and number
//! formats. Plain functions over plain data, so `cargo test` runs them natively.

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

use job_protocol::{FileId, FileRow, LossKind, Phase, Status};

/// Row height of the list, in CSS pixels. Matches `.lr { height: 28px }`.
pub const ROW_H: f64 = 28.0;
/// Height of the sticky column header (`.lh`).
pub const HEAD_H: f64 = 30.0;
/// A group header, and the extra height of its healthy-clip well.
pub const GROUP_H: f64 = 36.0;
pub const WELL_H: f64 = 50.0;
/// The detail band under the selected strip.
pub const BAND_H: f64 = 206.0;

/// The Strips view's zoom stops, from full rows to a dense barcode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zoom(pub u8);

impl Zoom {
    pub const MAX: u8 = 4;

    /// Row height in CSS pixels: two-line rows, compact rows, then barcodes of 10 and 7 px.
    pub fn row_h(self) -> f64 {
        match self.0 {
            4 => 52.0,
            3 => 26.0,
            2 => 20.0,
            1 => 10.0,
            _ => 7.0,
        }
    }

    /// "full", "compact" or "barcode": the CSS class of the view.
    pub fn class(self) -> &'static str {
        match self.0 {
            4 => "z3",
            2 | 3 => "z2",
            _ => "z1",
        }
    }

    pub fn barcode(self) -> bool {
        self.0 <= 1
    }
}

// ---------------------------------------------------------------------------------------------
// Strip geometry
// ---------------------------------------------------------------------------------------------

/// What one strip draws, in fractions of the bar's own width.
#[derive(Clone, Debug, PartialEq)]
pub struct StripGeom {
    /// The bar's length as a share of the longest bar in the view (0..=1). Files with no
    /// known length draw at full width.
    pub len: f64,
    /// Lost spans as `(from, to)` shares of the bar, with their kind.
    pub spans: Vec<GeomSpan>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeomSpan {
    pub from: f64,
    pub to: f64,
    pub cutoff: bool,
    pub audio_only: bool,
}

/// The geometry of a row's strip. `longest` is the longest recording in the view, seconds.
/// A span narrower than `min_frac` of the bar is widened to it, so a one-frame loss stays
/// visible (it is centred on its place).
pub fn strip_geom(r: &FileRow, longest: f64, min_frac: f64) -> StripGeom {
    let total = r.bar_seconds().filter(|&s| s > 0.0);
    let len = match total {
        Some(t) if longest > 0.0 => (t / longest).clamp(0.02, 1.0),
        _ => 1.0,
    };
    let spans = match total {
        Some(t) => r
            .spans
            .iter()
            .map(|s| {
                let (mut a, mut b) = ((s.from / t).clamp(0.0, 1.0), (s.to / t).clamp(0.0, 1.0));
                if b - a < min_frac {
                    let mid = (a + b) / 2.0;
                    a = (mid - min_frac / 2.0).clamp(0.0, 1.0 - min_frac);
                    b = a + min_frac;
                }
                GeomSpan {
                    from: a,
                    to: b,
                    cutoff: s.kind == LossKind::Cutoff,
                    audio_only: s.audio_only,
                }
            })
            .collect(),
        None => Vec::new(),
    };
    StripGeom { len, spans }
}

/// The text beside a strip: "−6.3 s" for lost time inside the file, "ends −3.3 s" for a
/// recording that stopped early, nothing when nothing is lost.
pub fn loss_text(r: &FileRow) -> Option<(String, bool)> {
    let damaged: f64 = r
        .spans
        .iter()
        .filter(|s| !s.audio_only && s.kind != LossKind::Cutoff)
        .map(|s| s.to - s.from)
        .sum();
    let cut: f64 = r
        .spans
        .iter()
        .filter(|s| !s.audio_only && s.kind == LossKind::Cutoff)
        .map(|s| s.to - s.from)
        .sum();
    if damaged > 0.05 {
        Some((format!("\u{2212}{}", secs(damaged)), false))
    } else if cut > 0.05 {
        Some((format!("ends \u{2212}{}", secs(cut)), true))
    } else {
        None
    }
}

/// "6.3 s", "1:04".
pub fn secs(s: f64) -> String {
    if s < 60.0 {
        format!("{s:.1} s")
    } else {
        clock(s)
    }
}

/// Ruler ticks for a timeline `total` seconds long: `(seconds, major)`. About 5 labelled
/// ticks, at a round step (1, 2, 5, 10, 15, 30 s, 1, 2, 5, 10 min …), with 4 minor ticks between.
pub fn ruler_ticks(total: f64) -> Vec<(f64, bool)> {
    if total <= 0.0 {
        return Vec::new();
    }
    const STEPS: [f64; 14] = [
        0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0,
    ];
    let step = STEPS
        .iter()
        .copied()
        .find(|s| total / s <= 6.0)
        .unwrap_or(3600.0);
    let minor = step / 5.0;
    let mut out = Vec::new();
    let mut k = 0u32;
    loop {
        let t = k as f64 * minor;
        if t > total + 1e-9 {
            break;
        }
        out.push((t, k.is_multiple_of(5)));
        k += 1;
    }
    out
}

/// A ruler label: "0:05", "1:02:00"; tenths below 10 s steps are not needed.
pub fn tick_label(t: f64) -> String {
    if (t - t.round()).abs() > 1e-6 {
        format!("{t:.1} s")
    } else {
        clock(t)
    }
}

/// The recording's timecode at its end, "00:00:24:00" (frames at 25 when unknown).
pub fn timecode(seconds: f64, fps: f64) -> String {
    let fps = if fps > 0.0 { fps } else { 25.0 };
    let total = seconds.max(0.0);
    let s = total.floor() as u64;
    let f = ((total - s as f64) * fps).floor() as u64;
    format!(
        "{:02}:{:02}:{:02}:{:02}",
        s / 3600,
        (s % 3600) / 60,
        s % 60,
        f
    )
}

// ---------------------------------------------------------------------------------------------
// Filter, sort, group
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SortKey {
    Name,
    Folder,
    Camera,
    Size,
    Length,
    Status,
}

impl SortKey {
    pub const ALL: [SortKey; 6] = [
        SortKey::Name,
        SortKey::Folder,
        SortKey::Camera,
        SortKey::Size,
        SortKey::Length,
        SortKey::Status,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "Name",
            SortKey::Folder => "Folder",
            SortKey::Camera => "Camera",
            SortKey::Size => "Size",
            SortKey::Length => "Length",
            SortKey::Status => "Status",
        }
    }

    /// Numbers line up on the right.
    pub fn right(self) -> bool {
        matches!(self, SortKey::Size | SortKey::Length)
    }
}

/// A column sort. Clicking a column cycles ascending, descending, off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub ascending: bool,
}

/// The next sort after a click on `key`.
pub fn cycle_sort(current: Option<Sort>, key: SortKey) -> Option<Sort> {
    match current {
        Some(s) if s.key == key && s.ascending => Some(Sort {
            key,
            ascending: false,
        }),
        Some(s) if s.key == key => None,
        _ => Some(Sort {
            key,
            ascending: true,
        }),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupBy {
    Camera,
    Folder,
    Flat,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    pub status: Option<Status>,
    /// Lower-case text matched against name, folder and camera.
    pub query: String,
    pub camera: Option<String>,
    /// A folder and everything below it.
    pub folder: Option<String>,
}

impl Filter {
    pub fn matches(&self, r: &FileRow) -> bool {
        if self.status.is_some_and(|s| s != r.status) {
            return false;
        }
        if self.camera.as_ref().is_some_and(|c| *c != r.camera) {
            return false;
        }
        if let Some(f) = &self.folder
            && !(r.folder == *f || r.folder.starts_with(&format!("{f}/")))
        {
            return false;
        }
        if !self.query.is_empty() {
            let q = &self.query;
            let hit = |s: &str| s.to_lowercase().contains(q);
            if !(hit(&r.name) || hit(&r.folder) || hit(&r.camera)) {
                return false;
            }
        }
        true
    }

    /// The same filter without the status chip, for the chip counts.
    pub fn without_status(&self) -> Filter {
        Filter {
            status: None,
            ..self.clone()
        }
    }
}

/// Natural order for names: `CLIP2` before `CLIP10`.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    loop {
        match (x.first(), y.first()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let na = x.iter().take_while(|b| b.is_ascii_digit()).count();
                let nb = y.iter().take_while(|b| b.is_ascii_digit()).count();
                let (da, db) = (&x[..na], &y[..nb]);
                let ta = da.iter().skip_while(|&&b| b == b'0').count();
                let tb = db.iter().skip_while(|&&b| b == b'0').count();
                let o = ta
                    .cmp(&tb)
                    .then_with(|| da[na - ta..].cmp(&db[nb - tb..]))
                    .then(na.cmp(&nb));
                if o.is_ne() {
                    return o;
                }
                x = &x[na..];
                y = &y[nb..];
            }
            (Some(c), Some(d)) => {
                let o = c.to_ascii_lowercase().cmp(&d.to_ascii_lowercase());
                if o.is_ne() {
                    return o;
                }
                x = &x[1..];
                y = &y[1..];
            }
        }
    }
}

/// Sorts rows. Without a column sort: problems first once repairs have finished, otherwise
/// folder then name.
pub fn sort_rows(rows: &mut [&FileRow], sort: Option<Sort>, phase: Phase) {
    let path = |a: &FileRow, b: &FileRow| {
        natural_cmp(&a.folder, &b.folder).then_with(|| natural_cmp(&a.name, &b.name))
    };
    match sort {
        None if phase == Phase::Done => rows.sort_by(|a, b| {
            a.status
                .rank()
                .cmp(&b.status.rank())
                .then_with(|| path(a, b))
        }),
        None => rows.sort_by(|a, b| path(a, b)),
        Some(s) => {
            rows.sort_by(|a, b| {
                let o = match s.key {
                    SortKey::Name => natural_cmp(&a.name, &b.name),
                    SortKey::Folder => natural_cmp(&a.folder, &b.folder),
                    SortKey::Camera => a.camera.cmp(&b.camera),
                    SortKey::Size => a.size.cmp(&b.size),
                    SortKey::Length => a
                        .seconds
                        .unwrap_or(-1.0)
                        .total_cmp(&b.seconds.unwrap_or(-1.0)),
                    SortKey::Status => a.status.rank().cmp(&b.status.rank()),
                };
                let o = if s.ascending { o } else { o.reverse() };
                o.then_with(|| path(a, b))
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Virtual layout
// ---------------------------------------------------------------------------------------------

/// A group header in the list.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupHead {
    pub key: String,
    pub count: usize,
    /// Files per status, for the small outcome bar.
    pub mix: Vec<(Status, usize)>,
    /// Files of the group that need a healthy clip (camera groups only).
    pub needs_clip: usize,
    /// The header shows the healthy-clip well.
    pub well: bool,
    pub collapsed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Group(GroupHead),
    Row(FileId),
    /// The detail band under a selected strip.
    Band(FileId),
}

/// How tall the items are: the List's rows, or the Strips' rows at a zoom, with or without the
/// detail band under one row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub row_h: f64,
    /// The band under this row, when one is open.
    pub band: Option<FileId>,
}

impl Metrics {
    pub const LIST: Metrics = Metrics {
        row_h: ROW_H,
        band: None,
    };
}

/// The list as positioned items. `offsets[i]` is the top of `items[i]` below the column header.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub items: Vec<Item>,
    pub offsets: Vec<f64>,
    pub heights: Vec<f64>,
    pub total: f64,
    /// The file rows in display order (for keyboard moves).
    pub rows: Vec<FileId>,
    /// Problem rows: (top, status), for the marker strip beside the scrollbar.
    pub marks: Vec<(f64, Status)>,
}

/// Builds the list: filter, sort, group. `well` says whether a camera group with files that
/// need a clip shows the clip well.
#[allow(clippy::too_many_arguments)]
pub fn build_layout<'a>(
    rows: impl Iterator<Item = &'a FileRow>,
    filter: &Filter,
    sort: Option<Sort>,
    group: GroupBy,
    collapsed: &HashSet<String>,
    phase: Phase,
    show_wells: bool,
    m: Metrics,
) -> Layout {
    let mut rows: Vec<&FileRow> = rows.filter(|r| filter.matches(r)).collect();
    sort_rows(&mut rows, sort, phase);
    let mut groups: Vec<(String, Vec<&FileRow>)> = Vec::new();
    match group {
        GroupBy::Flat => groups.push((String::new(), rows)),
        GroupBy::Camera | GroupBy::Folder => {
            let mut map: BTreeMap<String, Vec<&FileRow>> = BTreeMap::new();
            for r in rows {
                let k = if group == GroupBy::Camera {
                    r.camera.clone()
                } else {
                    r.folder.clone()
                };
                map.entry(k).or_default().push(r);
            }
            let mut g: Vec<(String, Vec<&FileRow>)> = map.into_iter().collect();
            if group == GroupBy::Camera {
                // Largest camera first; the unknown group last.
                g.sort_by(|a, b| {
                    let ua = crate::is_unknown(&a.0);
                    let ub = crate::is_unknown(&b.0);
                    ua.cmp(&ub)
                        .then(b.1.len().cmp(&a.1.len()))
                        .then(a.0.cmp(&b.0))
                });
            } else {
                g.sort_by(|a, b| natural_cmp(&a.0, &b.0));
            }
            groups = g;
        }
    }
    let mut out = Layout::default();
    let mut y = 0.0;
    for (key, members) in groups {
        if group != GroupBy::Flat {
            let mut mix: BTreeMap<u8, (Status, usize)> = BTreeMap::new();
            for r in &members {
                mix.entry(r.status.rank()).or_insert((r.status, 0)).1 += 1;
            }
            let needs_clip = members
                .iter()
                .filter(|r| r.status == Status::NeedsClip)
                .count();
            let well = show_wells && group == GroupBy::Camera && needs_clip > 0;
            let collapsed = collapsed.contains(&key);
            let h = GROUP_H + if well { WELL_H } else { 0.0 };
            out.items.push(Item::Group(GroupHead {
                key,
                count: members.len(),
                mix: mix.into_values().collect(),
                needs_clip,
                well,
                collapsed,
            }));
            out.offsets.push(y);
            out.heights.push(h);
            y += h;
            if collapsed {
                continue;
            }
        }
        for r in members {
            out.items.push(Item::Row(r.id));
            out.offsets.push(y);
            out.heights.push(m.row_h);
            out.rows.push(r.id);
            if r.status.is_problem() {
                out.marks.push((y, r.status));
            }
            y += m.row_h;
            if m.band == Some(r.id) {
                out.items.push(Item::Band(r.id));
                out.offsets.push(y);
                out.heights.push(BAND_H);
                y += BAND_H;
            }
        }
    }
    out.total = y;
    out
}

/// The items that intersect the viewport, plus `overscan` rows of margin on each side.
/// `top` is the list's scroll offset minus the column header.
pub fn visible(layout: &Layout, top: f64, height: f64, overscan: f64) -> Range<usize> {
    let n = layout.items.len();
    if n == 0 {
        return 0..0;
    }
    let lo_y = (top - overscan).max(0.0);
    let hi_y = top + height + overscan;
    // The item that holds `lo_y` (items are contiguous), and the first item below `hi_y`.
    let start = layout
        .offsets
        .partition_point(|&o| o <= lo_y)
        .saturating_sub(1);
    let end = layout.offsets.partition_point(|&o| o < hi_y);
    start..end.max(start)
}

// ---------------------------------------------------------------------------------------------
// The rail's folder tree
// ---------------------------------------------------------------------------------------------

/// One line of the folder tree.
#[derive(Clone, Debug, PartialEq)]
pub struct TreeLine {
    /// The full folder path the line filters on.
    pub key: String,
    /// The shown label; single-child chains are joined (`card-1/DCIM`).
    pub label: String,
    pub depth: usize,
    pub count: usize,
    pub has_children: bool,
}

#[derive(Default)]
struct Node {
    own: usize,
    total: usize,
    children: BTreeMap<String, Node>,
}

/// The folder tree, flattened in display order. Lines under a key in `closed` are hidden.
pub fn folder_tree<'a>(
    folders: impl Iterator<Item = &'a str>,
    closed: &HashSet<String>,
) -> Vec<TreeLine> {
    let mut root = Node::default();
    for f in folders {
        let mut n = &mut root;
        n.total += 1;
        for seg in f.split('/').filter(|s| !s.is_empty()) {
            n = n.children.entry(seg.to_string()).or_default();
            n.total += 1;
        }
        n.own += 1;
    }
    let mut out = Vec::new();
    fn walk(
        n: &Node,
        prefix: &str,
        depth: usize,
        closed: &HashSet<String>,
        out: &mut Vec<TreeLine>,
    ) {
        let mut kids: Vec<(&String, &Node)> = n.children.iter().collect();
        kids.sort_by(|a, b| natural_cmp(a.0, b.0));
        for (name, child) in kids {
            let mut label = name.clone();
            let mut key = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let mut node = child;
            // Join a chain of folders that hold nothing but one folder.
            while node.own == 0 && node.children.len() == 1 {
                let (n2, c2) = node.children.iter().next().expect("one child");
                label = format!("{label}/{n2}");
                key = format!("{key}/{n2}");
                node = c2;
            }
            let has_children = !node.children.is_empty();
            out.push(TreeLine {
                key: key.clone(),
                label,
                depth,
                count: node.total,
                has_children,
            });
            if has_children && !closed.contains(&key) {
                walk(node, &key, depth + 1, closed, out);
            }
        }
    }
    walk(&root, "", 0, closed, &mut out);
    out
}

// ---------------------------------------------------------------------------------------------
// Formats
// ---------------------------------------------------------------------------------------------

/// `1,284`.
pub fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `178 MB`, `1.3 GB`, `529 GB` (decimal units, as Finder shows them).
pub fn size_text(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e12 {
        format!("{:.1} TB", b / 1e12)
    } else if b >= 1e10 {
        format!("{:.0} GB", b / 1e9)
    } else if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} KB", b / 1e3)
    } else {
        format!("{bytes} B")
    }
}

/// `0:39`, `2:27`, `1:04:05`.
pub fn clock(seconds: f64) -> String {
    let t = seconds.max(0.0).round() as u64;
    let (h, m, s) = (t / 3600, (t % 3600) / 60, t % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// `about 5 min`, `under a minute`, `1 h 20 min`.
pub fn eta_text(seconds: u64) -> String {
    if seconds < 60 {
        "under a minute".into()
    } else if seconds < 3600 {
        format!("{} min", seconds.div_ceil(60))
    } else {
        format!("{} h {} min", seconds / 3600, (seconds % 3600) / 60)
    }
}

/// `("DJI_0092_D", ".MP4")`.
pub fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// The last two folders, as the list's Folder column shows them.
pub fn folder_tail(folder: &str) -> &str {
    let mut cut = folder.len();
    for _ in 0..2 {
        match folder[..cut].rfind('/') {
            Some(i) => cut = i,
            None => return folder,
        }
    }
    &folder[cut + 1..]
}

/// Files per status, in chip order for the phase. Only statuses with files.
pub fn chip_order(phase: Phase) -> &'static [Status] {
    use Status::*;
    match phase {
        Phase::Scanning => &[Reading, Ready, NeedsClip, Unsupported, Healthy],
        Phase::Ready | Phase::Empty => &[
            Ready,
            NeedsClip,
            Unsupported,
            Healthy,
            Recovered,
            Partly,
            Failed,
        ],
        Phase::Repairing => &[
            Repairing,
            Waiting,
            Recovered,
            Partly,
            Failed,
            NeedsClip,
            Ready,
            Unsupported,
            Healthy,
        ],
        Phase::Done => &[
            Recovered,
            Partly,
            Failed,
            Unsupported,
            NeedsClip,
            Ready,
            Healthy,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: FileId, name: &str, folder: &str, status: Status) -> FileRow {
        FileRow {
            id,
            name: name.into(),
            folder: folder.into(),
            camera: if name.starts_with("GX") {
                "GoPro camera".into()
            } else {
                "Unknown camera".into()
            },
            size: id as u64 * 10,
            seconds: Some(id as f64),
            status,
            progress: 0.0,
            note: None,
            line: String::new(),
            recording: None,
            spans: Vec::new(),
        }
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["CLIP10", "clip2", "CLIP1", "CLIP02"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["CLIP1", "clip2", "CLIP02", "CLIP10"]);
    }

    #[test]
    fn layout_groups_filters_and_marks_problems() {
        let rows = [
            row(0, "GX02.MP4", "S/A", Status::Ready),
            row(1, "GX01.MP4", "S/A", Status::NeedsClip),
            row(2, "B.MOV", "S/B", Status::Failed),
        ];
        let l = build_layout(
            rows.iter(),
            &Filter::default(),
            None,
            GroupBy::Camera,
            &HashSet::new(),
            Phase::Ready,
            true,
            Metrics::LIST,
        );
        // GoPro group (2 files, with a clip well) first, then Unknown.
        assert!(matches!(&l.items[0], Item::Group(g) if g.key == "GoPro camera" && g.well));
        assert_eq!(l.items[1], Item::Row(1));
        assert_eq!(l.items[2], Item::Row(0));
        assert!(matches!(&l.items[3], Item::Group(g) if g.key == "Unknown camera" && !g.well));
        assert_eq!(l.rows, [1, 0, 2]);
        assert_eq!(l.total, 2.0 * GROUP_H + WELL_H + 3.0 * ROW_H);
        assert_eq!(l.marks.len(), 2);

        let f = Filter {
            query: "gx".into(),
            ..Filter::default()
        };
        let flat = build_layout(
            rows.iter(),
            &f,
            None,
            GroupBy::Flat,
            &HashSet::new(),
            Phase::Ready,
            true,
            Metrics::LIST,
        );
        assert_eq!(flat.rows, [1, 0]);
        let f = Filter {
            folder: Some("S/B".into()),
            ..Filter::default()
        };
        let flat = build_layout(
            rows.iter(),
            &f,
            None,
            GroupBy::Flat,
            &HashSet::new(),
            Phase::Ready,
            true,
            Metrics::LIST,
        );
        assert_eq!(flat.rows, [2]);
    }

    #[test]
    fn done_puts_problems_first_and_sort_cycles() {
        let rows = [
            row(0, "A.MP4", "S", Status::Recovered),
            row(1, "B.MP4", "S", Status::Failed),
        ];
        let l = build_layout(
            rows.iter(),
            &Filter::default(),
            None,
            GroupBy::Flat,
            &HashSet::new(),
            Phase::Done,
            false,
            Metrics::LIST,
        );
        assert_eq!(l.rows, [1, 0]);
        let s = cycle_sort(None, SortKey::Size);
        assert_eq!(
            s,
            Some(Sort {
                key: SortKey::Size,
                ascending: true
            })
        );
        let s = cycle_sort(s, SortKey::Size);
        assert_eq!(s.map(|s| s.ascending), Some(false));
        assert_eq!(cycle_sort(s, SortKey::Size), None);
        let l = build_layout(
            rows.iter(),
            &Filter::default(),
            Some(Sort {
                key: SortKey::Size,
                ascending: false,
            }),
            GroupBy::Flat,
            &HashSet::new(),
            Phase::Done,
            false,
            Metrics::LIST,
        );
        assert_eq!(l.rows, [1, 0]);
    }

    fn span(from: f64, to: f64, kind: LossKind) -> job_protocol::Span {
        job_protocol::Span {
            from,
            to,
            kind,
            audio_only: false,
            held: false,
        }
    }

    #[test]
    fn strips_place_lost_spans_at_their_time() {
        // 17 s recovered of a 24 s recording; 7 s lost at 9.01–15.98 s (a damaged stretch).
        let mut r = row(1, "IMG_1473.MOV", "S", Status::Partly);
        r.seconds = Some(17.0);
        r.recording = Some(24.0);
        r.spans = vec![span(9.01, 15.98, LossKind::Damaged)];
        let g = strip_geom(&r, 48.0, 0.0);
        assert_eq!(g.len, 0.5);
        let s = g.spans[0];
        // One frame at 60 fps of a 24 s bar is 1/1440 of it.
        assert!((s.from - 9.01 / 24.0).abs() < 1.0 / 1440.0);
        assert!((s.to - 15.98 / 24.0).abs() < 1.0 / 1440.0);
        assert!(!s.cutoff);
        assert_eq!(loss_text(&r), Some(("\u{2212}7.0 s".into(), false)));

        // A cut-off tail: recovered 18 s, the last 3.3 s never saved.
        let mut c = row(2, "A.MP4", "S", Status::Recovered);
        c.seconds = Some(18.0);
        c.recording = Some(21.3);
        c.spans = vec![span(18.0, 21.3, LossKind::Cutoff)];
        let g = strip_geom(&c, 21.3, 0.004);
        assert_eq!(g.len, 1.0);
        assert!(g.spans[0].cutoff);
        assert!((g.spans[0].to - 1.0).abs() < 1e-9);
        assert_eq!(loss_text(&c), Some(("ends \u{2212}3.3 s".into(), true)));

        // A one-frame loss is widened to stay visible, inside the bar.
        let mut t = row(3, "B.MP4", "S", Status::Partly);
        t.seconds = Some(100.0);
        t.spans = vec![span(99.99, 100.0, LossKind::Damaged)];
        let g = strip_geom(&t, 100.0, 0.01);
        assert!((g.spans[0].to - g.spans[0].from - 0.01).abs() < 1e-9);
        assert!(g.spans[0].to <= 1.0);
        // No length: full width, nothing placed.
        let mut u = row(4, "C.MXF", "S", Status::Unsupported);
        u.seconds = None;
        assert_eq!(strip_geom(&u, 100.0, 0.0).len, 1.0);
    }

    #[test]
    fn the_band_opens_under_its_row() {
        let rows = [
            row(0, "A.MP4", "S", Status::Ready),
            row(1, "B.MP4", "S", Status::Ready),
        ];
        let m = Metrics {
            row_h: Zoom(4).row_h(),
            band: Some(0),
        };
        let l = build_layout(
            rows.iter(),
            &Filter::default(),
            None,
            GroupBy::Flat,
            &HashSet::new(),
            Phase::Ready,
            false,
            m,
        );
        assert_eq!(l.items, [Item::Row(0), Item::Band(0), Item::Row(1)]);
        assert_eq!(l.offsets, [0.0, 52.0, 52.0 + BAND_H]);
        assert_eq!(l.rows, [0, 1]);
        assert_eq!(l.total, 2.0 * 52.0 + BAND_H);
    }

    #[test]
    fn rulers_tick_at_round_steps() {
        let t = ruler_ticks(24.0);
        let majors: Vec<f64> = t.iter().filter(|x| x.1).map(|x| x.0).collect();
        assert_eq!(majors, [0.0, 5.0, 10.0, 15.0, 20.0]);
        assert_eq!(t.len(), 25);
        let majors: Vec<f64> = ruler_ticks(600.0)
            .iter()
            .filter(|x| x.1)
            .map(|x| x.0)
            .collect();
        assert_eq!(majors, [0.0, 120.0, 240.0, 360.0, 480.0, 600.0]);
        assert_eq!(timecode(24.0, 25.0), "00:00:24:00");
        assert_eq!(tick_label(1.5), "1.5 s");
        assert_eq!(tick_label(65.0), "1:05");
        assert_eq!(timecode(61.5, 30.0), "00:01:01:15");
        assert_eq!(Zoom(0).row_h(), 7.0);
        assert!(Zoom(1).barcode() && !Zoom(2).barcode());
    }

    #[test]
    fn window_covers_the_viewport() {
        let rows: Vec<FileRow> = (0..2000)
            .map(|i| row(i, &format!("F{i:04}.MP4"), "S", Status::Ready))
            .collect();
        let l = build_layout(
            rows.iter(),
            &Filter::default(),
            None,
            GroupBy::Flat,
            &HashSet::new(),
            Phase::Ready,
            false,
            Metrics::LIST,
        );
        let r = visible(&l, 0.0, 560.0, 0.0);
        assert_eq!(r, 0..20);
        let r = visible(&l, 28.0 * 1000.0 + 5.0, 560.0, 56.0);
        assert!(r.start <= 998 && r.end >= 1021, "{r:?}");
        assert!(r.len() < 30);
        let r = visible(&l, l.total, 560.0, 0.0);
        assert!(r.end == 2000);
    }

    #[test]
    fn folder_tree_joins_chains() {
        let folders = [
            "Shoot/card-1/DCIM/100EOSR5",
            "Shoot/card-1/DCIM/101EOSR5",
            "Shoot/A-cam/Day1",
        ];
        let t = folder_tree(folders.iter().copied(), &HashSet::new());
        let labels: Vec<(&str, usize, usize)> = t
            .iter()
            .map(|l| (l.label.as_str(), l.depth, l.count))
            .collect();
        assert_eq!(
            labels,
            [
                ("Shoot", 0, 3),
                ("A-cam/Day1", 1, 1),
                ("card-1/DCIM", 1, 2),
                ("100EOSR5", 2, 1),
                ("101EOSR5", 2, 1)
            ]
        );
        assert_eq!(t[2].key, "Shoot/card-1/DCIM");
        let closed: HashSet<String> = ["Shoot/card-1/DCIM".to_string()].into();
        assert_eq!(folder_tree(folders.iter().copied(), &closed).len(), 3);
    }

    #[test]
    fn formats() {
        assert_eq!(thousands(1284), "1,284");
        assert_eq!(thousands(12), "12");
        assert_eq!(thousands(1_000_000), "1,000,000");
        assert_eq!(size_text(178_000_000), "178 MB");
        assert_eq!(size_text(1_300_000_000), "1.3 GB");
        assert_eq!(size_text(529_000_000_000), "529 GB");
        assert_eq!(clock(39.4), "0:39");
        assert_eq!(clock(3845.0), "1:04:05");
        assert_eq!(split_name("DJI_0092_D.MP4"), ("DJI_0092_D", ".MP4"));
        assert_eq!(split_name(".hidden"), (".hidden", ""));
        assert_eq!(folder_tail("Shoot/card-1/DCIM/100EOSR5"), "DCIM/100EOSR5");
        assert_eq!(folder_tail("A"), "A");
        assert_eq!(eta_text(30), "under a minute");
        assert_eq!(eta_text(1900), "32 min");
    }
}
