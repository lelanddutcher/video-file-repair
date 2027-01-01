//! Memory cards for the tests: FAT32 and exFAT images written cluster by cluster, so that a test can
//! say where a camera put each part of a file, and what the list of files says about it.

#![allow(dead_code)]

/// What the card's list says about a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// An ordinary file.
    Listed,
    /// Deleted: the entry is marked, and FAT32 forgets which clusters it had.
    Deleted,
    /// 0 bytes and no cluster: the power failed before the camera wrote the size.
    Empty,
    /// No entry at all.
    Missing,
    /// No entry, but the allocation table still has the file's clusters.
    MissingWithTable,
}

pub struct Card {
    exfat: bool,
    cluster: usize,
    img: Vec<u8>,
    heap: usize,
    fat: usize,
    count: usize,
    next: usize,
    entries: Vec<u8>,
}

const ROOT: usize = 2;
const FOLDER: usize = 3;

impl Card {
    /// A card of `size` bytes, with old noise in the free space when `noise` is set.
    pub fn new(exfat: bool, cluster: usize, size: usize, noise: bool) -> Card {
        Card::large(exfat, cluster, size, size, noise)
    }

    /// A card of `size` bytes of which the image holds only the first `used`: see [`Large`].
    pub fn large(exfat: bool, cluster: usize, size: usize, used: usize, noise: bool) -> Card {
        let count = size / cluster;
        let fat_len = ((count + 2) * 4).next_multiple_of(512);
        let fat = if exfat { 64 * 512 } else { 32 * 512 };
        let heap = (fat + fat_len * 2).next_multiple_of(cluster);
        let mut img = vec![0u8; heap + used];
        if noise {
            let mut x = 0x9e37_79b9_7f4a_7c15u64;
            for w in img[heap + 2 * cluster..].chunks_exact_mut(8) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                w.copy_from_slice(&x.to_le_bytes());
            }
        }
        let b = &mut img[..512];
        let mut le32 =
            |at: usize, v: usize| b[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
        if exfat {
            le32(80, fat / 512);
            le32(84, fat_len / 512);
            le32(88, heap / 512);
            le32(92, count);
            le32(96, ROOT);
            b[3..11].copy_from_slice(b"EXFAT   ");
            b[108] = 9;
            b[109] = (cluster / 512).trailing_zeros() as u8;
        } else {
            // The reserved sectors take up what aligns the data to a cluster.
            let reserved = (heap - fat_len * 2) / 512;
            le32(32, (heap + count * cluster) / 512);
            le32(36, fat_len / 512);
            le32(44, ROOT);
            b[11..13].copy_from_slice(&512u16.to_le_bytes());
            b[13] = (cluster / 512) as u8;
            b[14..16].copy_from_slice(&(reserved as u16).to_le_bytes());
            b[16] = 2;
            b[82..90].copy_from_slice(b"FAT32   ");
        }
        b[510..512].copy_from_slice(&[0x55, 0xaa]);
        let mut c = Card {
            exfat,
            cluster,
            fat: if exfat { fat } else { heap - fat_len * 2 },
            img,
            heap,
            count,
            next: 4,
            entries: Vec::new(),
        };
        c.link(&[ROOT]);
        c.link(&[FOLDER]);
        c
    }

    /// Writes a chain into the allocation table.
    pub fn link(&mut self, clusters: &[usize]) {
        for (i, &c) in clusters.iter().enumerate() {
            let v = clusters.get(i + 1).map_or(0x0fff_ffffu32, |&n| n as u32);
            let v = if self.exfat && v == 0x0fff_ffff {
                u32::MAX
            } else {
                v
            };
            let at = self.fat + c * 4;
            self.img[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
    }

    /// Lets the table lead from one cluster to another: a broken table can lead in a circle.
    pub fn point(&mut self, from: usize, to: usize) {
        let at = self.fat + from * 4;
        self.img[at..at + 4].copy_from_slice(&(to as u32).to_le_bytes());
    }

    /// The cluster that the next file starts at.
    pub fn next(&self) -> usize {
        self.next
    }

    /// Leaves `n` clusters as they are.
    pub fn skip(&mut self, n: usize) {
        self.next += n;
    }

    pub fn offset_of(&self, cluster: usize) -> usize {
        self.heap + (cluster - 2) * self.cluster
    }

    /// Writes a file in one piece. Returns where it starts in the image.
    pub fn add(&mut self, name: &str, data: &[u8], entry: Entry) -> u64 {
        let n = data.len().div_ceil(self.cluster);
        let clusters: Vec<usize> = (self.next..self.next + n).collect();
        self.next += n;
        self.add_at(name, data, entry, &clusters)
    }

    /// Writes two files the way a camera records them: `a` clusters of the first, `b` of the
    /// second, in turn, until both are written.
    pub fn add_pair(
        &mut self,
        first: (&str, &[u8], Entry, usize),
        second: (&str, &[u8], Entry, usize),
    ) -> (u64, u64) {
        let mut need = [first.1, second.1].map(|d| d.len().div_ceil(self.cluster));
        let mut own = [Vec::new(), Vec::new()];
        while need != [0, 0] {
            for (k, turn) in [first.3, second.3].into_iter().enumerate() {
                let n = turn.min(need[k]);
                own[k].extend(self.next..self.next + n);
                self.next += n;
                need[k] -= n;
            }
        }
        (
            self.add_at(first.0, first.1, first.2, &own[0]),
            self.add_at(second.0, second.1, second.2, &own[1]),
        )
    }

    pub fn add_at(&mut self, name: &str, data: &[u8], entry: Entry, clusters: &[usize]) -> u64 {
        let room = (self.img.len() - self.heap) / self.cluster;
        assert!(clusters.iter().all(|&c| c < room), "the card is full");
        for (part, &c) in data.chunks(self.cluster).zip(clusters) {
            let at = self.offset_of(c);
            self.img[at..at + part.len()].copy_from_slice(part);
        }
        let one_piece = clusters.windows(2).all(|w| w[1] == w[0] + 1);
        let table = match entry {
            Entry::Listed | Entry::MissingWithTable => !(self.exfat && one_piece),
            // exFAT leaves the table alone when a file is deleted.
            Entry::Deleted => self.exfat && !one_piece,
            Entry::Empty | Entry::Missing => false,
        };
        if table {
            self.link(clusters);
        }
        let (first, size) = match entry {
            Entry::Empty => (0, 0),
            _ => (clusters[0], data.len()),
        };
        if !matches!(entry, Entry::Missing | Entry::MissingWithTable) {
            let deleted = entry == Entry::Deleted;
            if self.exfat {
                self.exfat_entry(name, first, size, deleted, one_piece, false);
            } else {
                self.fat_entry(name, first, size, deleted, false);
            }
        }
        self.offset_of(clusters[0]) as u64
    }

    fn exfat_entry(
        &mut self,
        name: &str,
        first: usize,
        size: usize,
        deleted: bool,
        one_piece: bool,
        folder: bool,
    ) {
        let units: Vec<u16> = name.encode_utf16().collect();
        let names = units.len().div_ceil(15);
        let mark = |t: u8| if deleted { t & 0x7f } else { t };
        let mut v = vec![0u8; 32 * (2 + names)];
        v[0] = mark(0x85);
        v[1] = 1 + names as u8;
        v[4] = if folder { 0x10 } else { 0x20 };
        // 2001-02-03 04:05:06.
        let time: u32 = ((21 << 9 | 2 << 5 | 3) << 16) | (4 << 11 | 5 << 5 | 3);
        v[8..12].copy_from_slice(&time.to_le_bytes());
        v[12..16].copy_from_slice(&time.to_le_bytes());
        v[32] = mark(0xc0);
        v[33] = 1 | if one_piece { 2 } else { 0 };
        v[35] = units.len() as u8;
        v[40..48].copy_from_slice(&(size as u64).to_le_bytes());
        v[52..56].copy_from_slice(&(first as u32).to_le_bytes());
        v[56..64].copy_from_slice(&(size as u64).to_le_bytes());
        for (k, part) in units.chunks(15).enumerate() {
            let e = &mut v[64 + 32 * k..96 + 32 * k];
            e[0] = mark(0xc1);
            for (j, u) in part.iter().enumerate() {
                e[2 + 2 * j..4 + 2 * j].copy_from_slice(&u.to_le_bytes());
            }
        }
        self.entries.extend(v);
    }

    fn fat_entry(&mut self, name: &str, first: usize, size: usize, deleted: bool, folder: bool) {
        let (stem, ext) = name.split_once('.').unwrap_or((name, ""));
        let mut e = [0u8; 32];
        e[..11].copy_from_slice(format!("{stem:<8.8}{ext:<3.3}").as_bytes());
        e[11] = if folder { 0x10 } else { 0x20 };
        if deleted {
            e[0] = 0xe5;
        }
        e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        e[28..32].copy_from_slice(&(size as u32).to_le_bytes());
        self.entries.extend(e);
    }

    /// Puts the files so far into a folder, in a folder, and so on, `n` deep.
    pub fn put_in_folders(&mut self, n: usize) {
        assert!(self.exfat);
        for _ in 0..n {
            let files = std::mem::take(&mut self.entries);
            let c = self.next;
            self.next += 1;
            let at = self.offset_of(c);
            self.img[at..at + files.len()].copy_from_slice(&files);
            self.exfat_entry("DEEP", c, self.cluster, false, true, true);
        }
    }

    /// The finished image.
    pub fn image(mut self) -> Vec<u8> {
        let files = std::mem::take(&mut self.entries);
        assert!(files.len() <= self.cluster);
        let at = self.offset_of(FOLDER);
        self.img[at..at + files.len()].copy_from_slice(&files);
        if self.exfat {
            self.exfat_entry("DCIM", FOLDER, self.cluster, false, true, true);
        } else {
            self.fat_entry("DCIM", FOLDER, 0, false, true);
        }
        let at = self.offset_of(ROOT);
        let root = std::mem::take(&mut self.entries);
        self.img[at..at + root.len()].copy_from_slice(&root);
        self.img
    }
}

/// An image that is empty from its last stored byte on, and counts what is read from it.
pub struct Large {
    img: Vec<u8>,
    size: u64,
    read: std::sync::atomic::AtomicU64,
}

impl Large {
    pub fn new(img: Vec<u8>, size: u64) -> Large {
        Large {
            img,
            size,
            read: Default::default(),
        }
    }

    /// Bytes read so far.
    pub fn read(&self) -> u64 {
        self.read.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl footagefix_core::read_at::ReadAt for Large {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        let n = self.size.saturating_sub(offset).min(buf.len() as u64) as usize;
        let stored = self.img.get(offset as usize..).unwrap_or_default();
        let k = n.min(stored.len());
        buf[..k].copy_from_slice(&stored[..k]);
        buf[k..n].fill(0);
        self.read
            .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(n)
    }
}
