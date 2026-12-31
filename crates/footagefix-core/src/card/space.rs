//! Which parts of a card belong to files that are still there, and which are free.
//!
//! A lost recording lies in space that no listed file owns. So the search first works out what
//! the listed files own, from the card's list of files and its allocation table (FAT), and looks
//! only at the rest. That does two things: a healthy file is never mistaken for a lost one, and a
//! recording that the camera wrote around another file reads as one stretch.
//!
//! The deleted entries help too. They keep the name and the first cluster, and on exFAT also the
//! size and whether the file lay in one piece.

use std::collections::HashSet;
use std::io;

use crate::carve::fs::{FsKind, FsTime, find_volumes, parse_exfat_dir, parse_fat32_dir};
use crate::read_at::ReadAt;

/// Deepest folder looked into, and most entries read.
const MAX_DEPTH: usize = 10;
const MAX_FILES: usize = 200_000;
/// A folder's own data is never larger.
const MAX_FOLDER: u64 = 64 << 20;
/// Largest allocation table kept in memory: a card of 2 TB with clusters of 32 KB.
const MAX_FAT: u64 = 256 << 20;

/// A stretch of the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub offset: u64,
    pub length: u64,
}

impl Extent {
    pub fn end(&self) -> u64 {
        self.offset + self.length
    }
}

/// A file in the card's list, listed or deleted.
#[derive(Clone, Debug)]
pub struct CardFile {
    pub path: String,
    pub size: u64,
    pub deleted: bool,
    /// Image offset of its first cluster.
    pub start: Option<u64>,
    /// Where its data lies. For a deleted file: where it lay, when the card still says so.
    /// Empty when it does not.
    pub extents: Vec<Extent>,
    pub created: Option<FsTime>,
    pub modified: Option<FsTime>,
    /// FAT32: a deleted entry may have lost the upper half of its first cluster.
    low_half: Option<(usize, u16)>,
}

impl CardFile {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// The extension in small letters.
    pub fn extension(&self) -> String {
        let name = self.name();
        name.rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default()
    }
}

/// One FAT32 or exFAT file system.
struct Volume {
    kind: FsKind,
    cluster: u64,
    /// Image offset of cluster 2.
    heap: u64,
    count: u32,
    /// The allocation table, when it could be read.
    fat: Vec<u8>,
}

impl Volume {
    fn offset_of(&self, cluster: u32) -> Option<u64> {
        (cluster >= 2 && cluster - 2 < self.count)
            .then(|| self.heap + (cluster - 2) as u64 * self.cluster)
    }

    fn entry(&self, cluster: u32) -> Option<u32> {
        let at = cluster as usize * 4;
        let v = u32::from_le_bytes(self.fat.get(at..at + 4)?.try_into().ok()?);
        Some(match self.kind {
            FsKind::Fat32 => v & 0x0fff_ffff,
            FsKind::ExFat => v,
        })
    }

    /// Follows the allocation table from `first`, for at most `most` clusters. The flag says
    /// whether it came to an end mark or to `most`.
    fn chain(&self, first: u32, most: u64) -> (Vec<Extent>, bool) {
        let end = match self.kind {
            FsKind::Fat32 => 0x0fff_fff8,
            FsKind::ExFat => 0xffff_fff8,
        };
        let mut out: Vec<Extent> = Vec::new();
        let mut c = first;
        for n in 1..=most.min(self.count as u64) {
            let Some(at) = self.offset_of(c) else {
                return (out, false);
            };
            match out.last_mut() {
                Some(e) if e.end() == at => e.length += self.cluster,
                _ => out.push(Extent {
                    offset: at,
                    length: self.cluster,
                }),
            }
            if n == most {
                return (out, true);
            }
            match self.entry(c) {
                Some(v) if v >= end => return (out, true),
                Some(v) => c = v,
                None => return (out, false),
            }
        }
        (out, false)
    }

    /// `bytes` in one piece from cluster `first` on.
    fn stretch(&self, first: u32, bytes: u64) -> Option<Vec<Extent>> {
        let offset = self.offset_of(first)?;
        let clusters = bytes.div_ceil(self.cluster);
        (clusters <= (self.count - (first - 2)) as u64).then(|| {
            vec![Extent {
                offset,
                length: clusters * self.cluster,
            }]
        })
    }
}

/// What the card holds and what is free.
pub struct Space {
    volumes: Vec<Volume>,
    pub files: Vec<CardFile>,
    /// Free stretches, in order, never touching.
    free: Vec<Extent>,
}

impl Space {
    /// Reads the file systems of the image. Without one that it can read, everything is free.
    pub fn read<R: ReadAt + ?Sized>(src: &R) -> Space {
        let mut s = Space {
            volumes: Vec::new(),
            files: Vec::new(),
            free: Vec::new(),
        };
        let mut owned: Vec<Extent> = Vec::new();
        for v in find_volumes(src) {
            let Ok(boot) = src.read_vec(v.offset, 512) else {
                continue;
            };
            let le32 = |at: usize| u32::from_le_bytes(boot[at..at + 4].try_into().unwrap());
            let (fat_at, root) = match v.kind {
                FsKind::ExFat => (v.offset + ((le32(80) as u64) << boot[108]), le32(96)),
                FsKind::Fat32 => {
                    let sector = u16::from_le_bytes([boot[11], boot[12]]) as u64;
                    let reserved = u16::from_le_bytes([boot[14], boot[15]]) as u64;
                    (v.offset + reserved * sector, le32(44))
                }
            };
            let fat_len = (v.cluster_count as u64 + 2) * 4;
            let fat = if fat_len <= MAX_FAT {
                src.read_vec(fat_at, fat_len as usize).unwrap_or_default()
            } else {
                Vec::new()
            };
            let vol = Volume {
                kind: v.kind,
                cluster: v.cluster_size,
                heap: v.heap_offset,
                count: v.cluster_count,
                fat,
            };
            let at = s.volumes.len();
            let (root_at, _) = vol.chain(root, MAX_FOLDER / vol.cluster.max(1) + 1);
            owned.extend(&root_at);
            let mut walk = Walk {
                src,
                vol: &vol,
                at,
                files: &mut s.files,
                owned: &mut owned,
                seen: HashSet::new(),
            };
            walk.folder(&root_at, "", 0, false);
            let end = (vol.heap + vol.count as u64 * vol.cluster).min(src.size());
            if vol.heap < end {
                s.free.push(Extent {
                    offset: vol.heap,
                    length: end - vol.heap,
                });
            }
            s.volumes.push(vol);
        }
        if s.volumes.is_empty() && src.size() > 0 {
            s.free.push(Extent {
                offset: 0,
                length: src.size(),
            });
        }
        s.free.sort_by_key(|e| e.offset);
        s.take(&owned);
        s
    }

    /// Whether the card's list of files could be read.
    pub fn has_list(&self) -> bool {
        !self.volumes.is_empty()
    }

    /// The size of a cluster at `offset`; without a file system the smallest that cards use.
    pub fn unit(&self, offset: u64) -> u64 {
        self.volumes
            .iter()
            .find(|v| {
                offset >= v.heap
                    && offset < v.heap + v.count as u64 * v.cluster
                    && (offset - v.heap) % v.cluster == 0
            })
            .map_or(4096, |v| v.cluster)
    }

    /// Takes stretches out of the free space.
    pub fn take(&mut self, extents: &[Extent]) {
        let mut gone: Vec<Extent> = extents.iter().copied().filter(|e| e.length > 0).collect();
        gone.sort_by_key(|e| e.offset);
        let mut out = Vec::with_capacity(self.free.len() + gone.len());
        let mut g = 0;
        for f in &self.free {
            let (mut at, end) = (f.offset, f.end());
            while g < gone.len() && gone[g].end() <= at {
                g += 1;
            }
            let mut k = g;
            while at < end {
                match gone.get(k) {
                    Some(x) if x.offset < end => {
                        if x.offset > at {
                            out.push(Extent {
                                offset: at,
                                length: x.offset - at,
                            });
                        }
                        at = at.max(x.end());
                        k += 1;
                    }
                    _ => {
                        out.push(Extent {
                            offset: at,
                            length: end - at,
                        });
                        at = end;
                    }
                }
            }
        }
        self.free = out;
    }

    /// Whether `offset` is free.
    pub fn is_free(&self, offset: u64) -> bool {
        self.run(offset).is_some()
    }

    fn run(&self, offset: u64) -> Option<usize> {
        let i = self.free.partition_point(|e| e.end() <= offset);
        self.free
            .get(i)
            .is_some_and(|e| e.offset <= offset)
            .then_some(i)
    }

    /// All free stretches from `offset` on. Empty when `offset` is not free.
    pub fn free_from(&self, offset: u64) -> Vec<Extent> {
        let Some(i) = self.run(offset) else {
            return Vec::new();
        };
        let mut v = self.free[i..].to_vec();
        v[0] = Extent {
            offset,
            length: v[0].end() - offset,
        };
        v
    }

    /// Bytes of `extents` that are not free.
    pub fn not_free(&self, extents: &[Extent]) -> u64 {
        extents
            .iter()
            .map(|e| {
                let from = self.free.partition_point(|f| f.end() <= e.offset);
                let free: u64 = self.free[from..]
                    .iter()
                    .take_while(|f| f.offset < e.end())
                    .map(|f| f.end().min(e.end()) - f.offset.max(e.offset))
                    .sum();
                e.length - free
            })
            .sum()
    }

    /// Splits `extents` at the borders of the free space: `(stretch, free)`.
    pub fn split(&self, extents: &[Extent]) -> Vec<(Extent, bool)> {
        let mut out = Vec::new();
        for e in extents {
            let mut at = e.offset;
            while at < e.end() {
                let i = self.free.partition_point(|f| f.end() <= at);
                let (end, free) = match self.free.get(i) {
                    Some(f) if f.offset <= at => (f.end(), true),
                    Some(f) => (f.offset, false),
                    None => (u64::MAX, false),
                };
                let end = end.min(e.end());
                out.push((
                    Extent {
                        offset: at,
                        length: end - at,
                    },
                    free,
                ));
                at = end;
            }
        }
        out
    }

    /// What the allocation table says of a file that starts at `offset`: its stretches, when it
    /// names more than one cluster and comes to an end.
    pub fn chain_at(&self, offset: u64) -> Option<Vec<Extent>> {
        let v = self.volumes.iter().find(|v| {
            offset >= v.heap
                && offset < v.heap + v.count as u64 * v.cluster
                && (offset - v.heap) % v.cluster == 0
        })?;
        let first = 2 + ((offset - v.heap) / v.cluster) as u32;
        let (extents, whole) = v.chain(first, v.count as u64);
        (whole && extents.iter().map(|e| e.length).sum::<u64>() > v.cluster).then_some(extents)
    }

    /// The entry in the card's list for a recording that starts at `offset`. A listed one goes
    /// before a deleted one, then the newest.
    pub fn entry_at(&self, offset: u64) -> Option<&CardFile> {
        let exact = self
            .files
            .iter()
            .filter(|f| f.start == Some(offset) && is_video_name(f))
            .max_by_key(|f| (!f.deleted, f.created.map(|t| t.local)));
        if exact.is_some() {
            return exact;
        }
        // Windows clears the upper half of the first cluster when it deletes a file on FAT32.
        let mut half = self.files.iter().filter(|f| {
            f.low_half.is_some_and(|(v, low)| {
                let v = &self.volumes[v];
                offset >= v.heap
                    && (offset - v.heap) % v.cluster == 0
                    && (2 + (offset - v.heap) / v.cluster) & 0xffff == low as u64
            }) && is_video_name(f)
        });
        match (half.next(), half.next()) {
            (Some(f), None) => Some(f),
            _ => None,
        }
    }
}

/// Whether the file has the name of a video that this search looks for.
pub fn is_video_name(f: &CardFile) -> bool {
    !f.name().starts_with("._")
        && matches!(
            f.extension().as_str(),
            "mp4" | "mov" | "m4v" | "lrv" | "lrf" | "insv" | "360" | "rsv" | "mdt" | "3gp" | "sec"
        )
}

struct Walk<'a, R: ReadAt + ?Sized> {
    src: &'a R,
    vol: &'a Volume,
    at: usize,
    files: &'a mut Vec<CardFile>,
    owned: &'a mut Vec<Extent>,
    seen: HashSet<u64>,
}

impl<R: ReadAt + ?Sized> Walk<'_, R> {
    fn folder(&mut self, extents: &[Extent], prefix: &str, depth: usize, deleted: bool) {
        let Some(first) = extents.first() else { return };
        if depth > MAX_DEPTH || !self.seen.insert(first.offset) {
            return;
        }
        let mut data = Vec::new();
        for e in extents {
            let n = e
                .length
                .min(MAX_FOLDER - (data.len() as u64).min(MAX_FOLDER));
            match self.src.read_vec(e.offset, n as usize) {
                Ok(b) => data.extend(b),
                Err(_) => break,
            }
        }
        let found = match self.vol.kind {
            FsKind::ExFat => parse_exfat_dir(&data),
            FsKind::Fat32 => parse_fat32_dir(&data),
        };
        for (e, in_one_piece) in found {
            if self.files.len() >= MAX_FILES {
                return;
            }
            let gone = deleted || e.deleted;
            let clusters = e.size.div_ceil(self.vol.cluster);
            let start = self.vol.offset_of(e.first_cluster);
            let exfat = self.vol.kind == FsKind::ExFat;
            let whole = |(x, ok): (Vec<Extent>, bool)| if ok { x } else { Vec::new() };
            let extents = if start.is_none() {
                Vec::new()
            } else if e.is_dir && !exfat {
                if gone {
                    // The table forgot the folder; its first cluster is still there.
                    self.vol.stretch(e.first_cluster, 1).unwrap_or_default()
                } else {
                    self.vol.chain(e.first_cluster, u64::MAX).0
                }
            } else if exfat && in_one_piece {
                self.vol
                    .stretch(e.first_cluster, e.size)
                    .unwrap_or_default()
            } else if e.size == 0 {
                Vec::new()
            } else if gone {
                // exFAT leaves the table as it was. FAT32 wipes it.
                if exfat {
                    whole(self.vol.chain(e.first_cluster, clusters))
                } else {
                    Vec::new()
                }
            } else if self.vol.fat.is_empty() {
                // No table: cameras write most files in one piece.
                self.vol
                    .stretch(e.first_cluster, e.size)
                    .unwrap_or_default()
            } else {
                self.vol.chain(e.first_cluster, clusters).0
            };
            let path = format!("{prefix}/{}", e.path);
            if !gone {
                self.owned.extend(&extents);
            }
            if e.is_dir {
                self.folder(&extents, &path, depth + 1, gone);
                continue;
            }
            self.files.push(CardFile {
                path,
                size: e.size,
                deleted: gone,
                start,
                extents,
                created: e.created,
                modified: e.modified,
                low_half: (gone && !exfat && e.first_cluster >> 16 == 0)
                    .then_some((self.at, e.first_cluster as u16)),
            });
        }
    }
}

/// Stretches of the image read as one, in order.
pub struct Joined<'a> {
    src: &'a (dyn ReadAt + Sync),
    /// `(offset in the whole, stretch)`.
    parts: Vec<(u64, Extent)>,
    size: u64,
}

impl<'a> Joined<'a> {
    pub fn new(src: &'a (dyn ReadAt + Sync), extents: &[Extent]) -> Self {
        let mut size = 0;
        let parts = extents
            .iter()
            .map(|&e| {
                let at = size;
                size += e.length;
                (at, e)
            })
            .collect();
        Joined { src, parts, size }
    }

    /// The stretches of the image behind `from..to`.
    pub fn extents(&self, from: u64, to: u64) -> Vec<Extent> {
        let mut out: Vec<Extent> = Vec::new();
        let first = self.parts.partition_point(|(at, e)| at + e.length <= from);
        for (at, e) in &self.parts[first.min(self.parts.len())..] {
            if *at >= to {
                break;
            }
            let a = from.max(*at) - at;
            let z = (to - at).min(e.length);
            out.push(Extent {
                offset: e.offset + a,
                length: z - a,
            });
        }
        out
    }

    /// Where the byte at `image` of the image lies in the whole.
    pub fn place_of(&self, image: u64) -> Option<u64> {
        self.parts
            .iter()
            .find(|(_, e)| (e.offset..e.end()).contains(&image))
            .map(|(at, e)| at + image - e.offset)
    }
}

impl ReadAt for Joined<'_> {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let i = self.parts.partition_point(|(at, _)| *at <= offset) - 1;
        let (at, e) = self.parts[i];
        let skip = offset - at;
        let n = (e.length - skip).min(buf.len() as u64) as usize;
        self.src.read_at(&mut buf[..n], e.offset + skip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(offset: u64, length: u64) -> Extent {
        Extent { offset, length }
    }

    fn space(free: Vec<Extent>) -> Space {
        Space {
            volumes: Vec::new(),
            files: Vec::new(),
            free,
        }
    }

    #[test]
    fn taking_space_splits_the_free_stretches() {
        let mut s = space(vec![ext(0, 100), ext(200, 100)]);
        s.take(&[ext(10, 10), ext(90, 120), ext(250, 10), ext(290, 50)]);
        assert_eq!(
            s.free,
            [ext(0, 10), ext(20, 70), ext(210, 40), ext(260, 30)]
        );
        assert!(s.is_free(20) && !s.is_free(19) && !s.is_free(100));
        assert_eq!(s.free_from(215), [ext(215, 35), ext(260, 30)]);
        assert!(s.free_from(255).is_empty());
        assert_eq!(s.not_free(&[ext(0, 30), ext(205, 10)]), 15);
        assert_eq!(
            s.split(&[ext(5, 20)]),
            [(ext(5, 5), true), (ext(10, 10), false), (ext(20, 5), true)]
        );
    }

    #[test]
    fn stretches_read_as_one() {
        let img: Vec<u8> = (0..100).collect();
        let j = Joined::new(&img, &[ext(10, 5), ext(50, 3)]);
        assert_eq!(j.read_vec(0, 8).unwrap(), [10, 11, 12, 13, 14, 50, 51, 52]);
        assert_eq!(j.extents(3, 7), [ext(13, 2), ext(50, 2)]);
        assert_eq!(j.place_of(51), Some(6));
        assert_eq!(j.place_of(20), None);
    }
}
