//! The parameter sets and slice headers of HEVC (ITU-T H.265 §7.3.2, §7.3.6), with every field the slice
//! data depends on. [`crate::codec::hevc`] reads less of them.

use crate::codec::bits::BitReader;

pub(super) type Read<T> = Result<T, String>;

fn unknown<T>(what: &str) -> Read<T> {
    Err(format!("unknown: {what}"))
}

/// The error says "this check does not follow it", not "it is broken".
pub(super) fn is_unknown(e: &str) -> bool {
    e.starts_with("unknown")
}

fn within(v: u32, most: u32, what: &str) -> Read<u32> {
    if v <= most {
        Ok(v)
    } else {
        Err(format!("{what} out of range"))
    }
}

/// Bits that hold the numbers below `n`.
fn width(n: u32) -> u32 {
    n.max(1).next_power_of_two().trailing_zeros()
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Rps {
    /// (distance, used by this picture), those before the picture and then those after it.
    pictures: Vec<(i32, bool)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Sps {
    pub id: u32,
    /// `ChromaArrayType`.
    pub chroma: u32,
    separate: bool,
    pub width: u32,
    pub height: u32,
    pub depth: [u32; 2],
    poc_bits: u32,
    pub min_cb: u32,
    pub ctb: u32,
    pub min_tb: u32,
    pub max_tb: u32,
    pub tree_inter: u32,
    pub tree_intra: u32,
    pub amp: bool,
    pub sao: bool,
    pub pcm: Option<Pcm>,
    rps: Vec<Rps>,
    long_term: Option<Vec<bool>>,
    temporal_mvp: bool,
    pub skip_context: bool,
    pub implicit_rdpcm: bool,
    pub explicit_rdpcm: bool,
    pub persistent_rice: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pcm {
    pub depth: [u32; 2],
    pub min: u32,
    pub max: u32,
}

impl Sps {
    pub fn columns(&self) -> u32 {
        self.width.div_ceil(1 << self.ctb)
    }

    pub fn rows(&self) -> u32 {
        self.height.div_ceil(1 << self.ctb)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Pps {
    pub id: u32,
    sps: u32,
    dependent: bool,
    output_flag: bool,
    extra_bits: u32,
    pub sign_hiding: bool,
    cabac_init: bool,
    refs: [u32; 2],
    qp: i32,
    pub transform_skip: bool,
    /// Largest depth with a quantizer change of its own.
    pub qp_delta: Option<u32>,
    chroma_qp: bool,
    weighted: [bool; 2],
    pub bypass: bool,
    pub sync: bool,
    tiles: Option<Tiles>,
    across_slices: bool,
    deblocking_override: bool,
    deblocking_off: bool,
    lists: bool,
    header_extension: bool,
    pub max_skip: u32,
    pub cross_component: bool,
    /// (depth, entries less one).
    pub chroma_offsets: Option<(u32, u32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Tiles {
    columns: u32,
    rows: u32,
    /// Column widths and row heights, when they are not even.
    sizes: Option<(Vec<u32>, Vec<u32>)>,
}

impl Pps {
    /// Where the tiles begin: columns and rows, each with the end of the picture.
    pub fn tile_bounds(&self, w: u32, h: u32) -> Read<(Vec<u32>, Vec<u32>)> {
        let Some(t) = &self.tiles else {
            return Ok((vec![0, w], vec![0, h]));
        };
        let bounds = |n: u32, all: u32, sizes: Option<&Vec<u32>>| -> Read<Vec<u32>> {
            let mut out = vec![0];
            match sizes {
                None => out.extend((1..=n).map(|i| i * all / n)),
                Some(s) => {
                    let mut at = 0u32;
                    for v in s {
                        at = at.saturating_add(*v);
                        out.push(at);
                    }
                    out.push(all);
                }
            }
            if out.windows(2).all(|w| w[1] > w[0]) {
                Ok(out)
            } else {
                Err("tiles do not fit the picture".into())
            }
        };
        let (a, b) = match &t.sizes {
            Some((a, b)) => (Some(a), Some(b)),
            None => (None, None),
        };
        Ok((bounds(t.columns, w, a)?, bounds(t.rows, h, b)?))
    }

    pub fn has_tiles(&self) -> bool {
        self.tiles.is_some()
    }
}

fn profile_tier_level(r: &mut BitReader, layers: u32) -> Read<()> {
    r.skip(88)?;
    r.skip(8)?;
    let mut has = Vec::new();
    for _ in 0..layers {
        has.push((r.flag()?, r.flag()?));
    }
    if layers > 0 {
        r.skip(2 * (8 - layers as usize))?;
    }
    for (profile, level) in has {
        r.skip(if profile { 88 } else { 0 })?;
        r.skip(if level { 8 } else { 0 })?;
    }
    Ok(())
}

fn scaling_lists(r: &mut BitReader) -> Read<()> {
    for size in 0..4 {
        for _ in (0..6).step_by(if size == 3 { 3 } else { 1 }) {
            if !r.flag()? {
                r.ue()?;
            } else {
                if size > 1 {
                    r.se()?;
                }
                for _ in 0..(1 << (4 + (size << 1))).min(64) {
                    r.se()?;
                }
            }
        }
    }
    Ok(())
}

fn rps(r: &mut BitReader, index: usize, sets: &[Rps]) -> Read<Rps> {
    let mut out = Rps::default();
    if index > 0 && r.flag()? {
        let back = if index == sets.len() {
            r.ue()? as usize + 1
        } else {
            1
        };
        let from = index
            .checked_sub(back)
            .ok_or("reference set out of range")?;
        let base = &sets[from].pictures;
        let sign = r.flag()?;
        let size = within(r.ue()?, 32767, "distance")? as i32 + 1;
        let delta = if sign { -size } else { size };
        let mut keep = Vec::new();
        // One entry for each picture of the other set, and one for that set's own picture.
        for i in 0..=base.len() {
            let used = r.flag()?;
            let kept = used || r.flag()?;
            if kept {
                let d = base.get(i).map_or(0, |p| p.0) + delta;
                if d != 0 {
                    keep.push((d, used));
                }
            }
        }
        let mut before: Vec<_> = keep.iter().copied().filter(|p| p.0 < 0).collect();
        let mut after: Vec<_> = keep.iter().copied().filter(|p| p.0 > 0).collect();
        before.sort_by_key(|p| -p.0);
        after.sort_by_key(|p| p.0);
        out.pictures = before.into_iter().chain(after).collect();
    } else {
        let before = within(r.ue()?, 16, "reference pictures")?;
        let after = within(r.ue()?, 16, "reference pictures")?;
        for (n, sign) in [(before, -1), (after, 1)] {
            let mut d = 0i32;
            for _ in 0..n {
                d += sign * (within(r.ue()?, 32767, "distance")? as i32 + 1);
                out.pictures.push((d, r.flag()?));
            }
        }
    }
    if out.pictures.len() > 16 {
        return Err("too many reference pictures".into());
    }
    Ok(out)
}

fn hrd(r: &mut BitReader, common: bool, layers: u32) -> Read<()> {
    let (mut nal, mut vcl, mut sub) = (false, false, false);
    if common {
        nal = r.flag()?;
        vcl = r.flag()?;
        if nal || vcl {
            sub = r.flag()?;
            if sub {
                r.skip(19)?;
            }
            r.skip(8)?;
            if sub {
                r.skip(4)?;
            }
            r.skip(15)?;
        }
    }
    for _ in 0..=layers {
        let general = r.flag()?;
        let within_cvs = general || r.flag()?;
        let mut low_delay = false;
        let mut count = 1;
        if within_cvs {
            r.ue()?;
        } else {
            low_delay = r.flag()?;
        }
        if !low_delay {
            count = within(r.ue()?, 31, "buffer count")? + 1;
        }
        for _ in 0..(nal as u32 + vcl as u32) * count {
            r.ue()?;
            r.ue()?;
            if sub {
                r.ue()?;
                r.ue()?;
            }
            r.flag()?;
        }
    }
    Ok(())
}

fn vui(r: &mut BitReader, layers: u32) -> Read<()> {
    if r.flag()? && r.u(8)? == 255 {
        r.skip(32)?;
    }
    if r.flag()? {
        r.flag()?;
    }
    if r.flag()? {
        r.skip(4)?;
        if r.flag()? {
            r.skip(24)?;
        }
    }
    if r.flag()? {
        r.ue()?;
        r.ue()?;
    }
    r.skip(3)?;
    if r.flag()? {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    if r.flag()? {
        r.skip(64)?;
        if r.flag()? {
            r.ue()?;
        }
        if r.flag()? {
            hrd(r, true, layers)?;
        }
    }
    if r.flag()? {
        r.skip(3)?;
        for _ in 0..5 {
            r.ue()?;
        }
    }
    Ok(())
}

/// `rbsp`: the bytes behind the two header bytes, without emulation prevention.
pub(super) fn sps(rbsp: &[u8]) -> Read<Sps> {
    let r = &mut BitReader::new(rbsp);
    let mut s = Sps::default();
    r.skip(4)?;
    let layers = within(r.u(3)?, 6, "layers")?;
    r.skip(1)?;
    profile_tier_level(r, layers)?;
    s.id = within(r.ue()?, 15, "sps id")?;
    s.chroma = within(r.ue()?, 3, "chroma format")?;
    if s.chroma == 3 && r.flag()? {
        s.separate = true;
        s.chroma = 0;
    }
    s.width = within(r.ue()?, 1 << 15, "width")?;
    s.height = within(r.ue()?, 1 << 15, "height")?;
    if s.width == 0 || s.height == 0 {
        return Err("no picture size".into());
    }
    if r.flag()? {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    s.depth = [
        within(r.ue()?, 8, "bit depth")? + 8,
        within(r.ue()?, 8, "bit depth")? + 8,
    ];
    s.poc_bits = within(r.ue()?, 12, "picture order bits")? + 4;
    let all = r.flag()?;
    for _ in (if all { 0 } else { layers })..=layers {
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    s.min_cb = within(r.ue()?, 3, "block size")? + 3;
    s.ctb = s.min_cb + within(r.ue()?, 3, "block size")?;
    s.min_tb = within(r.ue()?, 3, "block size")? + 2;
    s.max_tb = s.min_tb + within(r.ue()?, 3, "block size")?;
    if !(4..=6).contains(&s.ctb) || s.max_tb > s.ctb.min(5) || s.min_tb >= s.min_cb {
        return Err("block sizes do not fit".into());
    }
    s.tree_inter = within(r.ue()?, 4, "tree depth")?;
    s.tree_intra = within(r.ue()?, 4, "tree depth")?;
    if r.flag()? && r.flag()? {
        scaling_lists(r)?;
    }
    s.amp = r.flag()?;
    s.sao = r.flag()?;
    if r.flag()? {
        let depth = [r.u(4)? + 1, r.u(4)? + 1];
        let min = within(r.ue()?, 2, "raw block size")? + 3;
        let max = min + within(r.ue()?, 2, "raw block size")?;
        r.flag()?;
        s.pcm = Some(Pcm { depth, min, max });
    }
    let sets = within(r.ue()?, 64, "reference sets")? as usize;
    for i in 0..sets {
        // Inside the parameter set the other set is always the one before.
        let one = rps(r, i, &{
            let mut v = s.rps.clone();
            v.push(Rps::default());
            v
        })?;
        s.rps.push(one);
    }
    if r.flag()? {
        let n = within(r.ue()?, 32, "long-term pictures")?;
        let mut used = Vec::new();
        for _ in 0..n {
            r.skip(s.poc_bits as usize)?;
            used.push(r.flag()?);
        }
        s.long_term = Some(used);
    }
    s.temporal_mvp = r.flag()?;
    r.flag()?;
    if r.flag()? {
        vui(r, layers)?;
    }
    if r.flag()? {
        let range = r.flag()?;
        r.flag()?; // several layers: one flag that changes nothing here
        r.flag()?;
        let screen = r.flag()?;
        r.skip(4)?;
        if range {
            r.flag()?;
            s.skip_context = r.flag()?;
            s.implicit_rdpcm = r.flag()?;
            s.explicit_rdpcm = r.flag()?;
            if r.flag()? {
                return unknown("extended precision");
            }
            r.flag()?;
            r.flag()?;
            s.persistent_rice = r.flag()?;
            if r.flag()? {
                return unknown("aligned bypass");
            }
        }
        if screen {
            return unknown("screen content tools");
        }
    }
    Ok(s)
}

pub(super) fn pps(rbsp: &[u8]) -> Read<Pps> {
    let r = &mut BitReader::new(rbsp);
    let mut p = Pps {
        id: within(r.ue()?, 63, "pps id")?,
        sps: within(r.ue()?, 15, "sps id")?,
        dependent: r.flag()?,
        output_flag: r.flag()?,
        extra_bits: r.u(3)?,
        sign_hiding: r.flag()?,
        cabac_init: r.flag()?,
        refs: [
            within(r.ue()?, 14, "references")? + 1,
            within(r.ue()?, 14, "references")? + 1,
        ],
        qp: 26 + r.se()?,
        max_skip: 2,
        ..Default::default()
    };
    r.flag()?;
    p.transform_skip = r.flag()?;
    if r.flag()? {
        p.qp_delta = Some(within(r.ue()?, 3, "quantizer depth")?);
    }
    r.se()?;
    r.se()?;
    p.chroma_qp = r.flag()?;
    p.weighted = [r.flag()?, r.flag()?];
    p.bypass = r.flag()?;
    let tiles = r.flag()?;
    p.sync = r.flag()?;
    if tiles {
        let (columns, rows) = (
            within(r.ue()?, 63, "tile columns")? + 1,
            within(r.ue()?, 63, "tile rows")? + 1,
        );
        let mut sizes = None;
        if !r.flag()? {
            let mut list = |n: u32| -> Read<Vec<u32>> { (1..n).map(|_| Ok(r.ue()? + 1)).collect() };
            sizes = Some((list(columns)?, list(rows)?));
        }
        r.flag()?;
        p.tiles = Some(Tiles {
            columns,
            rows,
            sizes,
        });
    }
    p.across_slices = r.flag()?;
    if r.flag()? {
        p.deblocking_override = r.flag()?;
        p.deblocking_off = r.flag()?;
        if !p.deblocking_off {
            r.se()?;
            r.se()?;
        }
    }
    if r.flag()? {
        scaling_lists(r)?;
    }
    p.lists = r.flag()?;
    r.ue()?;
    p.header_extension = r.flag()?;
    if r.flag()? {
        let range = r.flag()?;
        r.flag()?;
        r.flag()?;
        let screen = r.flag()?;
        r.skip(4)?;
        if screen {
            return unknown("screen content tools");
        }
        if range {
            if p.transform_skip {
                p.max_skip = within(r.ue()?, 3, "transform skip size")? + 2;
            }
            p.cross_component = r.flag()?;
            if r.flag()? {
                let depth = within(r.ue()?, 3, "chroma offset depth")?;
                let n = within(r.ue()?, 5, "chroma offsets")?;
                for _ in 0..=n {
                    r.se()?;
                    r.se()?;
                }
                p.chroma_offsets = Some((depth, n));
            }
        }
    }
    Ok(p)
}

#[derive(Clone, Debug, Default)]
pub(super) struct Slice {
    pub first: bool,
    pub dependent: bool,
    /// The first block (CTB), in raster order.
    pub address: u32,
    /// 0: B, 1: P, 2: I.
    pub kind: u32,
    pub sao: [bool; 2],
    /// Reference pictures in each list.
    pub refs: [u32; 2],
    pub mvd_l1_zero: bool,
    pub merge: u32,
    pub qp: i32,
    /// Which of the three tables of start values.
    pub table: usize,
    pub chroma_offsets: bool,
    /// Coded bytes of each part but the last.
    pub entry: Vec<u32>,
    pub pps: usize,
    pub sps: usize,
    /// Bytes of the header, with the two of the unit's own.
    pub bytes: usize,
}

/// Reads a slice header. `rbsp` starts with the two header bytes. `before`: the last header of the
/// picture that was not a dependent one.
pub(super) fn slice(
    rbsp: &[u8],
    spss: &[Sps],
    ppss: &[Pps],
    before: Option<&Slice>,
) -> Read<Slice> {
    let kind = rbsp.first().ok_or("empty")? >> 1 & 63;
    let r = &mut BitReader::new(rbsp.get(2..).ok_or("empty")?);
    let first = r.flag()?;
    if (16..24).contains(&kind) {
        r.flag()?;
    }
    let id = r.ue()?;
    let pi = ppss
        .iter()
        .position(|p| p.id == id)
        .ok_or("picture settings that are not there")?;
    let p = &ppss[pi];
    let si = spss
        .iter()
        .position(|s| s.id == p.sps)
        .ok_or("sequence settings that are not there")?;
    let s = &spss[si];
    let blocks = s.columns() * s.rows();
    let mut dependent = false;
    let mut address = 0;
    if !first {
        dependent = p.dependent && r.flag()?;
        address = within(r.u(width(blocks))?, blocks - 1, "address")?;
        if address == 0 {
            return Err("two first slices".into());
        }
    }
    let mut h = Slice::default();
    if dependent {
        h = before.ok_or("no slice to depend on")?.clone();
        h.entry.clear();
    }
    (h.first, h.dependent, h.address) = (first, dependent, address);
    (h.pps, h.sps) = (pi, si);
    if !dependent {
        r.skip(p.extra_bits as usize)?;
        h.kind = within(r.ue()?, 2, "slice type")?;
        if (16..24).contains(&kind) && h.kind != 2 {
            return Err("a keyframe that needs other pictures".into());
        }
        if p.output_flag {
            r.flag()?;
        }
        if s.separate {
            r.skip(2)?;
        }
        let mut in_use = 0;
        let mut temporal = false;
        if kind != 19 && kind != 20 {
            r.skip(s.poc_bits as usize)?;
            let own;
            let set = if !r.flag()? {
                own = rps(r, s.rps.len(), &s.rps)?;
                Some(&own)
            } else {
                let i = r.u(width(s.rps.len() as u32))? as usize;
                Some(s.rps.get(i).ok_or("reference set out of range")?)
            };
            in_use += set.map_or(0, |s| s.pictures.iter().filter(|p| p.1).count());
            if let Some(known) = &s.long_term {
                let listed = if known.is_empty() {
                    0
                } else {
                    within(r.ue()?, known.len() as u32, "long-term pictures")?
                };
                let more = within(r.ue()?, 32, "long-term pictures")?;
                for i in 0..listed + more {
                    in_use += if i < listed {
                        let k = r.u(width(known.len() as u32))? as usize;
                        *known.get(k).ok_or("long-term picture out of range")? as usize
                    } else {
                        r.skip(s.poc_bits as usize)?;
                        r.flag()? as usize
                    };
                    if r.flag()? {
                        r.ue()?;
                    }
                }
            }
            temporal = s.temporal_mvp && r.flag()?;
        }
        if s.sao {
            h.sao[0] = r.flag()?;
            h.sao[1] = s.chroma != 0 && r.flag()?;
        }
        if h.kind != 2 {
            h.refs = p.refs;
            if r.flag()? {
                h.refs[0] = within(r.ue()?, 14, "references")? + 1;
                if h.kind == 0 {
                    h.refs[1] = within(r.ue()?, 14, "references")? + 1;
                }
            }
            if h.kind == 1 {
                h.refs[1] = 0;
            }
            if in_use == 0 {
                return Err("a picture without references".into());
            }
            let lists = if h.kind == 0 { 2 } else { 1 };
            if p.lists && in_use > 1 {
                for &count in h.refs.iter().take(lists) {
                    if r.flag()? {
                        for _ in 0..count {
                            within(r.u(width(in_use as u32))?, in_use as u32 - 1, "list entry")?;
                        }
                    }
                }
            }
            h.mvd_l1_zero = h.kind == 0 && r.flag()?;
            let swap = p.cabac_init && r.flag()?;
            h.table = if (h.kind == 0) != swap { 2 } else { 1 };
            if temporal {
                let from_first = h.kind == 1 || r.flag()?;
                let n = h.refs[!from_first as usize];
                if n > 1 {
                    within(r.ue()?, n - 1, "reference")?;
                }
            }
            if p.weighted[(h.kind == 0) as usize] {
                weights(r, &h.refs[..lists], s.chroma != 0)?;
            }
            h.merge = 5 - within(r.ue()?, 4, "merge candidates")?;
        }
        h.qp = p.qp + r.se()?;
        if h.qp > 51 || h.qp < -(6 * (s.depth[0] as i32 - 8)) {
            return Err("quantizer out of range".into());
        }
        if p.chroma_qp {
            for _ in 0..2 {
                if !(-12..=12).contains(&r.se()?) {
                    return Err("quantizer out of range".into());
                }
            }
        }
        h.chroma_offsets = p.chroma_offsets.is_some() && r.flag()?;
        let mut off = p.deblocking_off;
        if p.deblocking_override && r.flag()? {
            off = r.flag()?;
            if !off {
                r.se()?;
                r.se()?;
            }
        }
        if p.across_slices && (h.sao[0] || h.sao[1] || !off) {
            r.flag()?;
        }
    }
    if p.has_tiles() || p.sync {
        let n = within(r.ue()?, blocks, "entry points")?;
        if n > 0 {
            let len = within(r.ue()?, 31, "entry point size")? + 1;
            for _ in 0..n {
                h.entry.push(r.u(len)?.wrapping_add(1));
            }
        }
    }
    if p.header_extension {
        let n = within(r.ue()?, 256, "header extension")?;
        r.skip(8 * n as usize)?;
    }
    if !r.flag()? {
        return Err("the header does not end".into());
    }
    while r.bit_pos() % 8 != 0 {
        if r.flag()? {
            return Err("the header does not end".into());
        }
    }
    h.bytes = 2 + r.bit_pos() / 8;
    Ok(h)
}

fn weights(r: &mut BitReader, refs: &[u32], chroma: bool) -> Read<()> {
    within(r.ue()?, 7, "weight")?;
    if chroma {
        r.se()?;
    }
    for &n in refs {
        let luma = (0..n).map(|_| r.flag()).collect::<Read<Vec<_>>>()?;
        let mut both = vec![false; n as usize];
        if chroma {
            for c in &mut both {
                *c = r.flag()?;
            }
        }
        for (l, c) in luma.into_iter().zip(both) {
            for _ in 0..if l { 2 } else { 0 } + if c { 4 } else { 0 } {
                r.se()?;
            }
        }
    }
    Ok(())
}
