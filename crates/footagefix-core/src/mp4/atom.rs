//! An in-memory tree of MP4 boxes ("atoms").
//!
//! The reference clip's `moov` box is parsed into this tree. The writer then clones the tree,
//! replaces the few boxes that describe sample positions and durations, and serializes it.
//! Every box this crate does not understand stays a [`Body::Leaf`] and is written back byte
//! for byte.

use crate::fourcc::FourCC;
use crate::read_at::ReadAt;

use super::bytes::PutBe;

/// Box types whose payload is itself a list of boxes. Everything else is kept as raw bytes.
/// `udta` and `uuid` are deliberately *not* listed: they are copied verbatim.
const CONTAINERS: [&[u8; 4]; 7] = [
    b"moov", b"trak", b"mdia", b"minf", b"stbl", b"edts", b"dinf",
];

/// One box.
#[derive(Clone, Debug, PartialEq)]
pub struct Atom {
    pub kind: FourCC,
    pub body: Body,
}

/// The payload of a box: raw bytes or child boxes.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Leaf(Vec<u8>),
    Container(Vec<Atom>),
}

impl Atom {
    /// A box holding raw bytes.
    pub fn leaf(kind: &[u8; 4], payload: Vec<u8>) -> Atom {
        Atom {
            kind: FourCC::new(kind),
            body: Body::Leaf(payload),
        }
    }

    /// A box holding other boxes.
    pub fn container(kind: &[u8; 4], children: Vec<Atom>) -> Atom {
        Atom {
            kind: FourCC::new(kind),
            body: Body::Container(children),
        }
    }

    /// Raw payload of a leaf box.
    pub fn payload(&self) -> Option<&[u8]> {
        match &self.body {
            Body::Leaf(p) => Some(p),
            Body::Container(_) => None,
        }
    }

    /// Child boxes of a container (empty for a leaf).
    pub fn children(&self) -> &[Atom] {
        match &self.body {
            Body::Container(c) => c,
            Body::Leaf(_) => &[],
        }
    }

    /// Mutable child list. Panics on a leaf; callers only use it on known containers.
    pub fn children_mut(&mut self) -> &mut Vec<Atom> {
        match &mut self.body {
            Body::Container(c) => c,
            Body::Leaf(_) => panic!("{} is not a container box", self.kind),
        }
    }

    /// First direct child of the given type.
    pub fn child(&self, kind: &[u8; 4]) -> Option<&Atom> {
        self.children().iter().find(|a| a.kind.0 == *kind)
    }

    /// Follows a path of child types, for example `["mdia", "minf", "stbl"]`.
    pub fn find(&self, path: &[&[u8; 4]]) -> Option<&Atom> {
        let mut cur = self;
        for kind in path {
            cur = cur.child(kind)?;
        }
        Some(cur)
    }

    /// Mutable version of [`Atom::find`].
    pub fn find_mut(&mut self, path: &[&[u8; 4]]) -> Option<&mut Atom> {
        let mut cur = self;
        for kind in path {
            let Body::Container(children) = &mut cur.body else {
                return None;
            };
            cur = children.iter_mut().find(|a| a.kind.0 == **kind)?;
        }
        Some(cur)
    }

    /// Payload length in bytes when serialized.
    fn payload_len(&self) -> u64 {
        match &self.body {
            Body::Leaf(p) => p.len() as u64,
            Body::Container(c) => c.iter().map(Atom::encoded_len).sum(),
        }
    }

    /// Total serialized length, header included. Boxes over 4 GiB get a 16-byte header.
    pub fn encoded_len(&self) -> u64 {
        let p = self.payload_len();
        if p + 8 > u32::MAX as u64 {
            p + 16
        } else {
            p + 8
        }
    }

    /// Appends the serialized box to `out`.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        let total = self.encoded_len();
        if total > u32::MAX as u64 {
            out.put_u32(1);
            out.extend_from_slice(&self.kind.0);
            out.put_u64(total);
        } else {
            out.put_u32(total as u32);
            out.extend_from_slice(&self.kind.0);
        }
        match &self.body {
            Body::Leaf(p) => out.extend_from_slice(p),
            Body::Container(c) => c.iter().for_each(|a| a.write_to(out)),
        }
    }

    /// Serializes the box into a new vector.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.encoded_len() as usize);
        self.write_to(&mut v);
        v
    }
}

/// Deepest box nesting accepted. Real files nest about 6 levels (`moov/trak/mdia/minf/stbl`);
/// a crafted file could nest containers until the stack overflows.
const MAX_DEPTH: usize = 32;

/// Parses a byte slice that holds a sequence of boxes.
pub fn parse_atoms(data: &[u8]) -> Result<Vec<Atom>, String> {
    parse_atoms_at(data, 0)
}

/// Parses as much of a box sequence as the bytes hold. Used for an index (`moov`) that the
/// file ends inside.
///
/// Only one box per level can be cut: the last one. What happens to it:
///
/// - A cut **container** keeps its complete children, and its own last child is handled by
///   these same rules one level down.
/// - A cut **sample table** (`stts`, `ctts`, `stsc`, `stsz`, `stco`, `co64`, `stss`) keeps
///   its complete entries; its entry count is rewritten to match. A half entry is never used.
/// - Any other cut **leaf** is left out: its layout is unknown, so a partial payload could
///   be read as wrong values.
///
/// When a cut reaches into a sample table box (`stbl`), its tables are then cut to the
/// samples that every table describes ([`reconcile_cut_stbl`]): sizes, chunk offsets and
/// durations must agree, or a sample would be placed with a guessed size or position.
pub fn parse_atoms_partial(data: &[u8]) -> Vec<Atom> {
    parse_atoms_partial_at(data, 0)
}

fn parse_atoms_partial_at(data: &[u8], depth: usize) -> Vec<Atom> {
    let mut atoms = Vec::new();
    if depth > MAX_DEPTH {
        return atoms;
    }
    let mut pos = 0usize;
    while pos < data.len() {
        if data.len() - pos < 8 {
            break;
        }
        let size32 = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let kind = FourCC::from_slice(&data[pos + 4..]);
        let (size, header) = match size32 {
            0 => ((data.len() - pos) as u64, 8),
            1 => {
                if data.len() - pos < 16 {
                    break;
                }
                let mut b = [0u8; 8];
                b.copy_from_slice(&data[pos + 8..pos + 16]);
                (u64::from_be_bytes(b), 16)
            }
            n => (n as u64, 8),
        };
        if size < header as u64 {
            break;
        }
        let left = (data.len() - pos) as u64;
        let cut = size > left;
        let take = size.min(left) as usize;
        let payload = &data[pos + header..pos + take];
        let body = if CONTAINERS.iter().any(|c| **c == kind.0) {
            let mut children = parse_atoms_partial_at(payload, depth + 1);
            if cut && kind.0 == *b"stbl" {
                reconcile_cut_stbl(&mut children);
            }
            Some(Body::Container(children))
        } else if cut {
            complete_entries(&kind.0, payload).map(Body::Leaf)
        } else {
            Some(Body::Leaf(payload.to_vec()))
        };
        if let Some(body) = body {
            atoms.push(Atom { kind, body });
        }
        pos += take;
    }
    atoms
}

/// The complete entries of a cut sample table, with the entry count rewritten. `None` for a
/// box that is not a known table, or a table cut inside its header.
fn complete_entries(kind: &[u8; 4], payload: &[u8]) -> Option<Vec<u8>> {
    // (offset of the entry count, entry size); the entries follow the count.
    let (count_at, entry) = match kind {
        b"stts" | b"ctts" | b"co64" => (4, 8),
        b"stsc" => (4, 12),
        b"stco" | b"stss" => (4, 4),
        b"stsz" => (8, 4),
        _ => return None,
    };
    let first = count_at + 4;
    let head = payload.get(..first)?;
    if kind == b"stsz" && head[4..8] != [0, 0, 0, 0] {
        // One size for every sample: there are no entries to cut.
        return Some(head.to_vec());
    }
    let claimed = u32::from_be_bytes(head[count_at..first].try_into().ok()?) as usize;
    let n = ((payload.len() - first) / entry).min(claimed);
    let mut out = payload[..first + n * entry].to_vec();
    out[count_at..first].copy_from_slice(&(n as u32).to_be_bytes());
    Some(out)
}

fn be_u32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Entries a table really holds: its count, bounded by its payload. `first` is where the
/// entries start (the count is the 4 bytes before it).
fn held(p: &[u8], first: usize, entry: usize) -> usize {
    if p.len() < first {
        return 0;
    }
    (be_u32(p, first - 4) as usize).min((p.len() - first) / entry)
}

/// Cuts the tables of a cut `stbl` to the samples that all of them describe.
///
/// The number kept is the smallest of: the sizes in `stsz`, the samples the complete chunk
/// offsets place through `stsc`, the durations in `stts`, and (when present) the
/// composition offsets in `ctts`. `stsz`, `stts`, `ctts` and `stss` are rewritten to that
/// number. A table that is missing is left alone: the track then fails to read, as before.
fn reconcile_cut_stbl(children: &mut [Atom]) {
    let leaf = |kind: &[u8; 4]| {
        children
            .iter()
            .find(|a| a.kind.0 == *kind)
            .and_then(Atom::payload)
    };
    let runs = |p: &[u8]| -> Vec<(u32, u32)> {
        (0..held(p, 8, 8))
            .map(|i| (be_u32(p, 8 + i * 8), be_u32(p, 12 + i * 8)))
            .collect()
    };
    let (Some(stsz), Some(stsc), Some(stts)) = (leaf(b"stsz"), leaf(b"stsc"), leaf(b"stts")) else {
        return;
    };
    let Some(co) = leaf(b"co64").or_else(|| leaf(b"stco")) else {
        return;
    };
    if stsz.len() < 12 || stsc.len() < 8 || stts.len() < 8 || co.len() < 8 {
        return;
    }
    let co_entry = if leaf(b"co64").is_some() { 8 } else { 4 };
    let chunks = held(co, 8, co_entry) as u64;
    let stsc_n = held(stsc, 8, 12);
    let mut placed = 0u64;
    for i in 0..stsc_n {
        let first = be_u32(stsc, 8 + i * 12) as u64;
        let per = be_u32(stsc, 12 + i * 12) as u64;
        let next = if i + 1 < stsc_n {
            be_u32(stsc, 8 + (i + 1) * 12) as u64
        } else {
            chunks + 1
        };
        let span = next.min(chunks + 1).saturating_sub(first.max(1));
        placed = placed.saturating_add(span.saturating_mul(per));
    }
    let sizes = if be_u32(stsz, 4) != 0 {
        be_u32(stsz, 8) as usize
    } else {
        held(stsz, 12, 4)
    };
    let mut keep = (sizes as u64).min(placed);
    keep = keep.min(runs(stts).iter().map(|r| r.0 as u64).sum());
    if let Some(ctts) = leaf(b"ctts").filter(|p| p.len() >= 8) {
        keep = keep.min(runs(ctts).iter().map(|r| r.0 as u64).sum());
    }
    let keep = keep as u32;

    for a in children.iter_mut() {
        let Body::Leaf(p) = &mut a.body else { continue };
        match &a.kind.0 {
            b"stsz" => {
                let fixed = be_u32(p, 4) != 0;
                p.truncate(if fixed { 12 } else { 12 + keep as usize * 4 });
                p[8..12].copy_from_slice(&keep.to_be_bytes());
            }
            b"stts" | b"ctts" if p.len() >= 8 => {
                let mut left = keep;
                let mut out: Vec<(u32, u32)> = Vec::new();
                for (count, value) in runs(p) {
                    if left == 0 {
                        break;
                    }
                    let c = count.min(left);
                    out.push((c, value));
                    left -= c;
                }
                p.truncate(8);
                p[4..8].copy_from_slice(&(out.len() as u32).to_be_bytes());
                for (c, v) in out {
                    p.extend_from_slice(&c.to_be_bytes());
                    p.extend_from_slice(&v.to_be_bytes());
                }
            }
            b"stss" if p.len() >= 8 => {
                let kept: Vec<u32> = (0..held(p, 8, 4))
                    .map(|i| be_u32(p, 8 + i * 4))
                    .filter(|&s| s >= 1 && s <= keep)
                    .collect();
                p.truncate(8);
                p[4..8].copy_from_slice(&(kept.len() as u32).to_be_bytes());
                for s in kept {
                    p.extend_from_slice(&s.to_be_bytes());
                }
            }
            _ => {}
        }
    }
}

fn parse_atoms_at(data: &[u8], depth: usize) -> Result<Vec<Atom>, String> {
    if depth > MAX_DEPTH {
        return Err("boxes are nested too deeply".into());
    }
    let mut atoms = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        // Some writers pad the end of a container with fewer than 8 zero bytes.
        if data.len() - pos < 8 {
            if data[pos..].iter().all(|&b| b == 0) {
                break;
            }
            return Err(format!(
                "{} stray bytes after the last box",
                data.len() - pos
            ));
        }
        let size32 = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let kind = FourCC::from_slice(&data[pos + 4..]);
        let (size, header) = match size32 {
            0 => ((data.len() - pos) as u64, 8),
            1 => {
                if data.len() - pos < 16 {
                    return Err(format!("box {kind} has a truncated 64-bit size"));
                }
                let mut b = [0u8; 8];
                b.copy_from_slice(&data[pos + 8..pos + 16]);
                (u64::from_be_bytes(b), 16)
            }
            n => (n as u64, 8),
        };
        if size < header as u64 || size > (data.len() - pos) as u64 {
            return Err(format!(
                "box {kind} at position {pos} claims {size} bytes but only {} are left",
                data.len() - pos
            ));
        }
        let payload = &data[pos + header..pos + size as usize];
        let body = if CONTAINERS.iter().any(|c| **c == kind.0) {
            Body::Container(
                parse_atoms_at(payload, depth + 1).map_err(|e| format!("inside {kind}: {e}"))?,
            )
        } else {
            Body::Leaf(payload.to_vec())
        };
        atoms.push(Atom { kind, body });
        pos += size as usize;
    }
    Ok(atoms)
}

/// Position of a top-level box inside a file. Used to find `ftyp`, `moov` and `mdat` without
/// reading the (possibly huge) media payload.
#[derive(Clone, Debug)]
pub struct TopBox {
    pub kind: FourCC,
    pub offset: u64,
    pub header_len: u64,
    pub size: u64,
}

/// Lists the top-level boxes of a file by hopping from header to header.
///
/// Stops at the end of the file. A last box that claims more bytes than the file has is still
/// listed (a reference copy may have been cut short after its `moov`).
pub fn scan_top_level<R: ReadAt + ?Sized>(src: &R) -> std::io::Result<Vec<TopBox>> {
    let len = src.size();
    let mut out = Vec::new();
    let mut pos = 0u64;
    while len.saturating_sub(pos) >= 8 {
        let mut h = [0u8; 16];
        let avail = (len - pos).min(16) as usize;
        src.read_exact_at(&mut h[..avail], pos)?;
        let size32 = u32::from_be_bytes([h[0], h[1], h[2], h[3]]);
        let kind = FourCC::from_slice(&h[4..8]);
        let (size, header_len) = match size32 {
            0 => (len - pos, 8),
            1 if avail == 16 => (u64::from_be_bytes(h[8..16].try_into().unwrap()), 16),
            1 => break,
            n => (n as u64, 8),
        };
        if size < header_len || !kind.is_printable() {
            break;
        }
        out.push(TopBox {
            kind,
            offset: pos,
            header_len,
            size,
        });
        pos = pos.saturating_add(size);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_nested_boxes() {
        let tree = Atom::container(
            b"moov",
            vec![
                Atom::leaf(b"mvhd", vec![1, 2, 3]),
                Atom::container(b"trak", vec![Atom::leaf(b"tkhd", vec![9; 10])]),
                Atom::leaf(b"udta", vec![0, 0, 0, 8, b'f', b'r', b'e', b'e']),
            ],
        );
        let bytes = tree.to_bytes();
        assert_eq!(bytes.len() as u64, tree.encoded_len());
        let parsed = parse_atoms(&bytes).unwrap();
        assert_eq!(parsed, vec![tree.clone()]);
        assert_eq!(
            parsed[0]
                .find(&[b"trak", b"tkhd"])
                .unwrap()
                .payload()
                .unwrap(),
            &[9; 10]
        );
    }

    #[test]
    fn rejects_box_that_overruns_parent() {
        let mut bytes = Atom::leaf(b"abcd", vec![0; 4]).to_bytes();
        bytes[3] = 100;
        assert!(parse_atoms(&bytes).is_err());
    }

    #[test]
    fn partial_parse_keeps_complete_boxes() {
        let tree = Atom::container(
            b"moov",
            vec![
                Atom::leaf(b"mvhd", vec![1, 2, 3]),
                Atom::container(b"trak", vec![Atom::leaf(b"tkhd", vec![9; 10])]),
                Atom::leaf(b"udta", vec![0, 0, 0, 8, b'f', b'r', b'e', b'e']),
            ],
        );
        let mut bytes = tree.to_bytes();
        bytes.truncate(bytes.len() - 5);
        let parsed = parse_atoms_partial(&bytes);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].kind, FourCC::new(b"moov"));
        assert!(parsed[0].find(&[b"trak", b"tkhd"]).is_some());
        assert!(parse_atoms(&bytes).is_err());
    }

    fn full(kind: &[u8; 4], count: u32, entries: &[u32]) -> Atom {
        let mut p = vec![0, 0, 0, 0];
        p.extend_from_slice(&count.to_be_bytes());
        entries
            .iter()
            .for_each(|e| p.extend_from_slice(&e.to_be_bytes()));
        Atom::leaf(kind, p)
    }

    #[test]
    fn a_cut_sample_table_keeps_its_complete_entries() {
        // 10 samples, one per chunk. The file ends in the middle of the 7th chunk offset.
        let sizes: Vec<u32> = (0..10).map(|i| 100 + i).collect();
        let mut stsz = vec![0u8; 4];
        stsz.extend_from_slice(&0u32.to_be_bytes());
        stsz.extend_from_slice(&10u32.to_be_bytes());
        sizes
            .iter()
            .for_each(|s| stsz.extend_from_slice(&s.to_be_bytes()));
        let stbl = Atom::container(
            b"stbl",
            vec![
                full(b"stts", 1, &[10, 512]),
                full(b"stss", 2, &[1, 9]),
                full(b"stsc", 1, &[1, 1, 1]),
                Atom::leaf(b"stsz", stsz),
                full(
                    b"stco",
                    10,
                    &(0..10).map(|i| 1000 + i * 200).collect::<Vec<_>>(),
                ),
            ],
        );
        let mut bytes = stbl.to_bytes();
        bytes.truncate(bytes.len() - 3 * 4 - 2);
        let parsed = parse_atoms_partial(&bytes);
        let stbl = &parsed[0];
        let p = |k: &[u8; 4]| stbl.child(k).unwrap().payload().unwrap().to_vec();
        assert_eq!(p(b"stco")[4..8], 6u32.to_be_bytes(), "half entry left out");
        assert_eq!(p(b"stco").len(), 8 + 6 * 4);
        assert_eq!(p(b"stsz")[8..12], 6u32.to_be_bytes());
        assert_eq!(p(b"stsz").len(), 12 + 6 * 4);
        assert_eq!(p(b"stts")[8..16], [0, 0, 0, 6, 0, 0, 2, 0]);
        assert_eq!(
            p(b"stss")[4..12],
            [0, 0, 0, 1, 0, 0, 0, 1],
            "sync sample 9 is gone"
        );
        let (_, count, kept) = crate::mp4::tables::parse_stsz(&p(b"stsz")).unwrap();
        assert_eq!((count, kept), (6, sizes[..6].to_vec()));
    }

    #[test]
    fn a_cut_unknown_leaf_is_left_out() {
        let tree = Atom::container(
            b"trak",
            vec![
                Atom::leaf(b"tkhd", vec![9; 10]),
                Atom::leaf(b"stsd", vec![7; 40]),
            ],
        );
        let mut bytes = tree.to_bytes();
        bytes.truncate(bytes.len() - 10);
        let parsed = parse_atoms_partial(&bytes);
        assert!(parsed[0].child(b"tkhd").is_some());
        assert!(parsed[0].child(b"stsd").is_none());
    }

    #[test]
    fn rejects_deep_nesting_and_huge_sizes_without_panicking() {
        // 100,000 nested trak boxes would overflow the stack if parsed recursively.
        let mut b: Vec<u8> = Vec::new();
        for _ in 0..100_000 {
            let mut outer = ((b.len() + 8) as u32).to_be_bytes().to_vec();
            outer.extend_from_slice(b"trak");
            outer.extend(b);
            b = outer;
        }
        assert!(parse_atoms(&b).unwrap_err().contains("nested too deeply"));
        // A 64-bit size near u64::MAX must not overflow the bounds check.
        let mut big = vec![0, 0, 0, 1];
        big.extend_from_slice(b"free");
        big.extend_from_slice(&u64::MAX.to_be_bytes());
        assert!(parse_atoms(&big).is_err());
        let boxes = scan_top_level(&big).unwrap();
        assert_eq!(boxes.len(), 1);
    }

    #[test]
    fn scans_top_level_with_large_size() {
        let mut file = Atom::leaf(b"ftyp", vec![0; 4]).to_bytes();
        // 64-bit mdat header that claims more than the buffer holds.
        file.extend_from_slice(&[0, 0, 0, 1]);
        file.extend_from_slice(b"mdat");
        file.extend_from_slice(&(1u64 << 33).to_be_bytes());
        let boxes = scan_top_level(&file).unwrap();
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[1].kind, FourCC::new(b"mdat"));
        assert_eq!(boxes[1].header_len, 16);
        assert_eq!(boxes[1].size, 1 << 33);
    }
}
