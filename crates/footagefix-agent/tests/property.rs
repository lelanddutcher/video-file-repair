//! Whatever a file holds, only listed words and rounded numbers leave.
//!
//! Two ways to try to break that, both from a fixed random sequence so a failure repeats:
//! diagnoses whose every text and number is random, and real files with random bytes changed.

#[path = "../../footagefix-core/tests/common/mod.rs"]
mod common;

use std::collections::BTreeSet;
use std::path::Path;

use footagefix_agent::Level;
use footagefix_agent::facts;
use footagefix_agent::schema::{FACTS, MAP};
use footagefix_agent::wire::{IdKind, Kind, Val};
use footagefix_core::FourCC;
use footagefix_core::diagnose::{self, Container, DiagnoseOptions, Diagnosis, VendorHit};
use serde_json::Value;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
    /// Text that no list has: names, paths, words of the vocabulary with something added.
    fn text(&mut self) -> String {
        const T: [&str; 9] = [
            "Anna",
            "/Users/anna/Wedding",
            "C:\\Films\\Anna.mp4",
            "HEVC Anna",
            "AAC, Anna",
            "24-bit PCM Anna",
            "2026-05-01",
            "+52.1-004.2/",
            "canon anna",
        ];
        format!("{}{}", T[self.below(9) as usize], self.next())
    }
    fn code(&mut self) -> FourCC {
        const C: [&[u8; 4]; 6] = [b"ANNA", b"moov", b"mdat", b"vide", b"hvc1", b"\xff\0a/"];
        FourCC(*C[self.below(6) as usize])
    }
    fn size(&mut self) -> u64 {
        let shift = self.below(64);
        self.next() >> shift
    }
    fn real(&mut self) -> f64 {
        match self.below(8) {
            0 => f64::NAN,
            1 => f64::INFINITY,
            2 => -1.0,
            _ => self.size() as f64 / 997.0,
        }
    }
}

/// Every word the published schemas allow, collected from the JSON the client gets: a second
/// reading of the rule, apart from the broker's own check.
fn words(k: &Kind, level: Level) -> BTreeSet<String> {
    fn walk(v: &Value, out: &mut BTreeSet<String>) {
        match v {
            Value::Object(o) => {
                if let Some(Value::Array(e)) = o.get("enum") {
                    out.extend(e.iter().map(|w| w.as_str().unwrap().to_string()));
                }
                o.values().for_each(|v| walk(v, out));
            }
            Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    walk(&k.json_schema(level), &mut out);
    out
}

fn strings<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|v| strings(v, out)),
        Value::Object(o) => o.values().for_each(|v| strings(v, out)),
        Value::Number(n) => assert!(n.is_i64() || n.is_u64(), "not a whole number: {n}"),
        _ => {}
    }
}

fn assert_clean(kind: &Kind, v: Val, level: Level) {
    let no_ids = |_: IdKind, _: &str| false;
    let sealed = kind
        .seal(v, level, &no_ids)
        .unwrap_or_else(|b| panic!("{level:?}: the answer was blocked at {}", b.at));
    let allowed = words(kind, level);
    let mut found = Vec::new();
    strings(sealed.json(), &mut found);
    for s in found {
        assert!(allowed.contains(s), "{s:?} left the broker");
    }
}

fn diagnose(bytes: &[u8]) -> Option<Diagnosis> {
    let opts = DiagnoseOptions {
        decode_check: false,
        data_check: true,
        structure_only: true,
    };
    diagnose::diagnose_source(Path::new("/Users/anna/Wedding/Anna.mp4"), bytes, &opts).ok()
}

/// Replaces the texts and numbers of a diagnosis.
fn scramble(d: &mut Diagnosis, r: &mut Rng) {
    d.path = r.text().into();
    d.file_size = r.size();
    d.extension = Some(r.text());
    d.camera = Some(r.text());
    d.device.make = Some(r.text());
    d.device.model = Some(r.text());
    d.audio = Some(r.text());
    d.verdict.message = r.text();
    d.notes = vec![r.text()];
    d.vendors = vec![VendorHit {
        vendor: r.text(),
        evidence: r.text(),
    }];
    d.head_zero_bytes = r.size();
    d.tail_zero_bytes = r.size();
    d.container = [
        Container::Mp4,
        Container::Mov,
        Container::Unknown,
        Container::Headerless,
    ][r.below(4) as usize];
    let mut v = d.video.clone().unwrap_or_default();
    v.codec = r.text();
    v.profile = Some(r.text());
    v.chroma = Some(r.text());
    v.bit_depth = Some(r.size() as u32);
    (v.width, v.height) = (r.size() as u32, r.size() as u32);
    v.fps = Some(r.real());
    d.video = Some(v);
    if let Some(e) = &mut d.estimate {
        e.seconds = r.real();
        e.basis = r.text();
    }
    if let Some(m) = &mut d.mp4 {
        m.major_brand = Some(r.code());
        m.moov_error = Some(r.text());
        m.writer = Some(r.text());
        for b in &mut m.boxes {
            b.kind = r.code();
            b.offset = r.size();
            b.size = r.size();
        }
        for t in &mut m.tracks {
            t.codec = r.code();
            t.audio = Some(r.text());
            t.samples = r.size();
            t.samples_in_file = r.size();
            t.seconds = r.real();
            t.channels = Some(r.size() as u16);
        }
        if let Some(c) = &mut m.data_check {
            c.damaged_samples = r.size();
            c.samples_checked = r.size();
        }
    }
}

#[test]
fn random_diagnoses_give_only_listed_values() {
    let clip = common::reference(2, &common::dat(2, 2)[16..]);
    let base = diagnose(&clip).unwrap();
    let mut r = Rng(0x5eed_0001);
    for _ in 0..2000 {
        let mut d = base.clone();
        scramble(&mut d, &mut r);
        for level in [Level::Standard, Level::Strict] {
            assert_clean(&FACTS, facts::facts(&d, level), level);
            assert_clean(&MAP, facts::map(&d, &clip[..], level), level);
            assert_clean(&FACTS, facts::unreadable(r.size(), level), level);
        }
    }
}

#[test]
fn damaged_files_give_only_listed_values() {
    let sources = [
        common::reference(2, &common::dat(2, 2)[16..]),
        common::dat(3, 2),
    ];
    let mut r = Rng(0x5eed_0002);
    let mut diagnosed = 0;
    for i in 0..240 {
        let mut b = sources[i % 2].clone();
        for _ in 0..r.below(12) {
            // Mostly in the first part, where the boxes are.
            let end = if r.one_in(3) {
                b.len()
            } else {
                b.len().min(3000)
            };
            let at = r.below(end as u64) as usize;
            let n = (1 + r.below(8) as usize).min(b.len() - at);
            if r.one_in(3) {
                b[at..at + n].copy_from_slice(&b"ANNAANNA"[..n]);
            } else {
                b[at..at + n].fill_with(|| r.next() as u8);
            }
        }
        if r.one_in(3) {
            b.truncate(r.below(b.len() as u64) as usize);
        }
        let Some(d) = diagnose(&b) else { continue };
        diagnosed += 1;
        for level in [Level::Standard, Level::Strict] {
            assert_clean(&FACTS, facts::facts(&d, level), level);
            assert_clean(&MAP, facts::map(&d, &b[..], level), level);
        }
    }
    assert!(diagnosed > 160, "only {diagnosed} files were diagnosed");
}
