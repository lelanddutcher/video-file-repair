//! The list's logic, with no web code: filter, sort, group, the virtual layout and number
//! formats. Plain functions over plain data, so `cargo test` runs them natively.

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

use job_protocol::{FileId, FileRow, Phase, Status};

/// Row height of the list, in CSS pixels. Matches `.lr { height: 28px }`.
pub const ROW_H: f64 = 28.0;
/// Height of the sticky column header (`.lh`).
pub const HEAD_H: f64 = 30.0;
/// A group header, and the extra height of its healthy-clip well.
pub const GROUP_H: f64 = 36.0;
pub const WELL_H: f64 = 50.0;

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
pub fn build_layout<'a>(
    rows: impl Iterator<Item = &'a FileRow>,
    filter: &Filter,
    sort: Option<Sort>,
    group: GroupBy,
    collapsed: &HashSet<String>,
    phase: Phase,
    show_wells: bool,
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
            out.heights.push(ROW_H);
            out.rows.push(r.id);
            if r.status.is_problem() {
                out.marks.push((y, r.status));
            }
            y += ROW_H;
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
        );
        assert_eq!(l.rows, [1, 0]);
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
