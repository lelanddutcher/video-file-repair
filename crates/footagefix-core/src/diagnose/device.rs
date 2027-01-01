//! Which device recorded a file: the maker and, when the file says so, the model.
//!
//! The app groups files by camera, and a healthy clip must come from the same camera. Fewer
//! than one file in six carries plain `Make` and `Model` tags, so this module reads every
//! signal a recording keeps about its device, strongest first:
//!
//! 1. **Tags**: QuickTime user data (`©mak`, `©mod`), Apple's metadata keys
//!    (`com.apple.quicktime.make`, `.model`), Sony's XML (`modelName="…"`), GoPro's firmware
//!    (`FIRM`, which names the HERO model), and maker strings that carry a model ("Canon EOS
//!    R5", "NIKON Z f", "DC-GH6").
//! 2. **Writer signals**: the names of the stream handlers ("GoPro AVC", "Ambarella",
//!    "DJI.AVC", "Core Media Video"), the compressor name and the encoder string ("Lavf",
//!    "Mainconcept"). These name a maker or an app, not a model.
//!
//! Only the index (`moov`), the top-level boxes in the first and last bytes of the file, and
//! nothing from the media data, are read. A file whose index is gone usually says nothing; the
//! app then looks at healthy files beside it.

use serde::Serialize;

/// What a file says about the device that made it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Device {
    /// "Canon", "Sony", "Apple", "GoPro", "DJI".
    pub make: Option<String>,
    /// "EOS R5", "ILCE-7M4", "iPhone 15 Pro", "HERO6 Black".
    pub model: Option<String>,
    /// A writing app, when the file was exported rather than recorded ("FFmpeg", "Adobe").
    pub writer: Option<String>,
    /// `model` was found by searching the header for a maker's prefix. It may stand in a title, with
    /// other words after it.
    #[serde(skip)]
    pub model_searched: bool,
    /// Where each fact came from, for the technical details.
    pub evidence: Vec<String>,
}

impl Device {
    /// The name for a camera group: "Canon EOS R5", "iPhone 15 Pro", "GoPro HERO6 Black",
    /// "Sony camera", "Exported with FFmpeg". `None` when nothing is known.
    pub fn name(&self) -> Option<String> {
        let make = self.make.as_deref();
        if let Some(model) = self.model.as_deref() {
            let m = model.trim();
            let starts = |p: &str| m.to_ascii_lowercase().starts_with(&p.to_ascii_lowercase());
            return Some(match make {
                Some("Apple") => apple_model(m),
                // "NIKON D5" → "Nikon D5": the maker as the app spells it.
                Some(mk) if starts(mk) => format!("{mk}{}", &m[mk.len()..]),
                Some(mk) => format!("{mk} {m}"),
                None => m.to_string(),
            });
        }
        if let Some(mk) = make {
            return Some(match mk {
                "Apple" => "Apple device".into(),
                other => format!("{other} camera"),
            });
        }
        self.writer.as_ref().map(|w| format!("Exported with {w}"))
    }
}

/// Apple model identifiers that are not marketing names ("Mac14,10") get "Mac" in front.
fn apple_model(m: &str) -> String {
    let lower = m.to_ascii_lowercase();
    if lower.starts_with("iphone") || lower.starts_with("ipad") || lower.starts_with("ipod") {
        m.to_string()
    } else if lower.starts_with("mac") || lower.contains(',') {
        format!("Mac ({m})")
    } else {
        format!("Apple {m}")
    }
}

/// Makers as files spell them, and the name the app shows.
fn normalize_make(raw: &str) -> Option<String> {
    let t = raw.trim().trim_matches('\0').trim();
    if t.is_empty() {
        return None;
    }
    let l = t.to_ascii_lowercase();
    let known = [
        ("canon", "Canon"),
        ("sony", "Sony"),
        ("nikon", "Nikon"),
        ("fujifilm", "Fujifilm"),
        ("panasonic", "Panasonic"),
        ("olympus", "OM System"),
        ("om digital", "OM System"),
        ("gopro", "GoPro"),
        ("dji", "DJI"),
        ("apple", "Apple"),
        ("insta360", "Insta360"),
        ("arashi", "Insta360"),
        ("blackmagic", "Blackmagic"),
        ("samsung", "Samsung"),
        ("google", "Google"),
        ("leica", "Leica"),
        ("ricoh", "Ricoh"),
        ("zcam", "Z CAM"),
        ("z cam", "Z CAM"),
        ("red", "RED"),
        ("arri", "ARRI"),
    ];
    for (k, v) in known {
        if l == k || l.starts_with(&format!("{k} ")) || l.starts_with(k) && k.len() >= 4 {
            return Some(v.to_string());
        }
    }
    Some(t.to_string())
}

/// GoPro firmware ("HD6.01.02.01.00", "H22.01.01.10.00") to the camera model.
fn gopro_model(firm: &str) -> Option<&'static str> {
    let f = firm.trim();
    let table: &[(&str, &str)] = &[
        ("HD3.", "HERO3"),
        ("HD4.", "HERO4"),
        ("HD5.", "HERO5 Black"),
        ("HD6.", "HERO6 Black"),
        ("HD7.", "HERO7 Black"),
        ("HD8.", "HERO8 Black"),
        ("HD9.", "HERO9 Black"),
        ("H19.", "HERO8 Black"),
        ("H21.", "HERO10 Black"),
        ("H22.", "HERO11 Black"),
        ("H23.", "HERO12 Black"),
        ("H24.", "HERO13 Black"),
        ("HX.", "MAX"),
        ("H18.", "MAX"),
    ];
    table
        .iter()
        .find(|(p, _)| f.starts_with(p))
        .map(|(_, m)| *m)
}

/// The firmware string in GoPro's `GPRO` block, which GoPro cameras write at the start of the
/// media data: `GPRO`, 4 bytes, then the firmware ("HD6.01.02.01.00").
fn gpro_firmware(head: &[u8]) -> Option<String> {
    let h = &head[..head.len().min(64 << 10)];
    let i = super::probe::find(h, b"mdatGPRO")? + 8;
    let body = h.get(i + 4..h.len().min(i + 4 + 32))?;
    let n = body
        .iter()
        .position(|&b| !(b.is_ascii_alphanumeric() || b == b'.'))
        .unwrap_or(body.len());
    let f = std::str::from_utf8(&body[..n]).ok()?;
    (f.len() >= 6 && f.starts_with('H')).then(|| f.to_string())
}

/// The brands of a file's `ftyp` box.
#[derive(Clone, Debug, PartialEq)]
pub struct FtypBrands {
    pub major: [u8; 4],
    pub minor: u32,
    /// Compatible brands, without the zero padding some cameras write.
    pub compatible: Vec<[u8; 4]>,
}

/// Reads the `ftyp` box at the start of `buf` (a box with its header, or the file's first
/// bytes).
pub fn ftyp_brands(buf: &[u8]) -> Option<FtypBrands> {
    if buf.get(4..8)? != b"ftyp" {
        return None;
    }
    let size = u32::from_be_bytes(buf.get(0..4)?.try_into().ok()?) as usize;
    let body = buf.get(8..size.min(buf.len()).max(8))?;
    let major: [u8; 4] = body.get(0..4)?.try_into().ok()?;
    let minor = u32::from_be_bytes(body.get(4..8)?.try_into().ok()?);
    let compatible = body
        .get(8..)
        .unwrap_or(&[])
        .chunks_exact(4)
        .filter(|c| c.iter().any(|&b| b != 0))
        .filter_map(|c| c.try_into().ok())
        .collect();
    Some(FtypBrands {
        major,
        minor,
        compatible,
    })
}

/// A file type signature for matching files from one camera: the `ftyp` brands and minor
/// version ("qt  /20140200/qt  "). Cameras write a date or firmware code as the minor version,
/// so two files with the same distinctive signature very likely come from the same camera
/// model. `None` when the signature is one many devices share (an ISO brand with a zero or
/// default minor version and only standard compatible brands): it says nothing.
pub fn ftyp_signature(buf: &[u8]) -> Option<String> {
    const COMMON: [&[u8; 4]; 14] = [
        b"qt  ", b"isom", b"iso2", b"iso4", b"iso5", b"iso6", b"mp41", b"mp42", b"avc1", b"hvc1",
        b"M4V ", b"3gp4", b"3gp5", b"MSNV",
    ];
    let b = ftyp_brands(buf)?;
    let vendor = |x: &[u8; 4]| !COMMON.contains(&x);
    let dated = (b.minor >> 24) == 0x20;
    if !dated && !vendor(&b.major) && !b.compatible.iter().any(vendor) {
        return None;
    }
    let s = |x: &[u8; 4]| String::from_utf8_lossy(x).into_owned();
    Some(format!(
        "{}/{:08x}/{}",
        s(&b.major),
        b.minor,
        b.compatible.iter().map(s).collect::<Vec<_>>().join(",")
    ))
}

/// Facts gathered from the boxes.
#[derive(Debug, Default)]
struct Tags {
    make: Option<(String, String)>,
    model: Option<(String, String)>,
    encoder: Vec<String>,
    handlers: Vec<String>,
    compressors: Vec<String>,
    firmware: Option<String>,
}

/// Boxes that hold other boxes.
fn is_container(kind: &[u8; 4]) -> bool {
    matches!(
        kind,
        b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"udta" | b"ilst" | b"edts" | b"dinf"
    )
}

/// A printable string from tag bytes: QuickTime's `[len u16][lang u16][text]`, an iTunes
/// `data` box, or plain text.
fn tag_text(body: &[u8]) -> Option<String> {
    if body.len() >= 16 && &body[4..8] == b"data" {
        return printable(&body[16..]);
    }
    if body.len() >= 4 {
        let n = u16::from_be_bytes([body[0], body[1]]) as usize;
        if n > 0 && 4 + n <= body.len() {
            return printable(&body[4..4 + n]);
        }
    }
    printable(body)
}

fn printable(b: &[u8]) -> Option<String> {
    let s: String = String::from_utf8_lossy(b)
        .chars()
        .take_while(|c| *c != '\0')
        .collect();
    let s = s.trim().to_string();
    (!s.is_empty() && s.chars().all(|c| !c.is_control())).then_some(s)
}

/// Walks boxes in `buf` and collects tags. `depth` limits recursion.
fn walk(buf: &[u8], depth: u32, t: &mut Tags, keys: &mut Vec<String>) {
    let mut i = 0usize;
    while i + 8 <= buf.len() {
        let size = u32::from_be_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]) as usize;
        let kind: [u8; 4] = [buf[i + 4], buf[i + 5], buf[i + 6], buf[i + 7]];
        let (hdr, size) = if size == 1 && i + 16 <= buf.len() {
            let s = u64::from_be_bytes(buf[i + 8..i + 16].try_into().unwrap_or([0; 8]));
            (16, s.min(usize::MAX as u64) as usize)
        } else if size == 0 {
            (8, buf.len() - i)
        } else {
            (8, size)
        };
        // The size is 64 bits of input: compare, never add.
        if size < hdr || size > buf.len() - i {
            break;
        }
        let body = &buf[i + hdr..i + size];
        match &kind {
            k if is_container(k) && depth < 8 => walk(body, depth + 1, t, keys),
            b"meta" if depth < 8 => {
                // ISO `meta` has 4 bytes of version and flags; QuickTime's does not.
                let skip = if body.len() >= 8 && &body[4..8] == b"hdlr" {
                    0
                } else {
                    4
                };
                if body.len() > skip {
                    walk(&body[skip..], depth + 1, t, keys);
                }
            }
            b"keys" => {
                keys.clear();
                let mut j = 8usize;
                while j + 8 <= body.len() {
                    let n =
                        u32::from_be_bytes(body[j..j + 4].try_into().unwrap_or([0; 4])) as usize;
                    if n < 8 || j + n > body.len() {
                        break;
                    }
                    keys.push(String::from_utf8_lossy(&body[j + 8..j + n]).into_owned());
                    j += n;
                }
            }
            b"hdlr" => {
                // version/flags, pre_defined, handler type, 12 reserved, then the name (C or
                // Pascal string).
                if body.len() > 24 {
                    let mut name = &body[24..];
                    if let Some(&n) = name.first() {
                        if (n as usize) + 1 == name.len() || (n as usize) < name.len() && n > 0 {
                            let p = &name[1..];
                            if printable(&p[..(n as usize).min(p.len())]).is_some() {
                                name = &p[..(n as usize).min(p.len())];
                            }
                        }
                    }
                    if let Some(s) = printable(name) {
                        t.handlers.push(s);
                    }
                }
            }
            b"stsd" => {
                // The first visual sample entry's compressor name: 32 bytes, Pascal string, at
                // offset 8 (stsd) + 8 (entry header) + 42.
                let off = 8 + 8 + 42;
                if body.len() > off + 32 {
                    let n = body[off] as usize;
                    if n > 0 && n < 32 {
                        if let Some(s) = printable(&body[off + 1..off + 1 + n]) {
                            t.compressors.push(s);
                        }
                    }
                }
            }
            _ => {
                let k = &kind;
                let text = || tag_text(body);
                if k == b"\xa9mak" {
                    if let Some(s) = text() {
                        t.make.get_or_insert((s, "QuickTime tag \u{a9}mak".into()));
                    }
                } else if k == b"\xa9mod" || k == b"\xa9mdl" {
                    if let Some(s) = text() {
                        t.model.get_or_insert((s, "QuickTime tag \u{a9}mod".into()));
                    }
                } else if k == b"\xa9enc" || k == b"\xa9swr" || k == b"\xa9too" {
                    if let Some(s) = text() {
                        t.encoder.push(s);
                    }
                } else if k == b"FIRM" {
                    if let Some(s) = printable(body) {
                        t.firmware.get_or_insert(s);
                    }
                } else if depth > 0 && u32::from_be_bytes(*k) as usize <= keys.len() {
                    // An `ilst` item: its type is the 1-based number of a key.
                    let idx = u32::from_be_bytes(*k) as usize;
                    if idx > 0 {
                        let key = keys[idx - 1].clone();
                        if let Some(s) = text() {
                            match key.as_str() {
                                "com.apple.quicktime.make" => {
                                    t.make.get_or_insert((s, key));
                                }
                                "com.apple.quicktime.model" => {
                                    t.model.get_or_insert((s, key));
                                }
                                "com.apple.quicktime.software"
                                | "com.apple.quicktime.encoder"
                                | "com.android.manufacturer" => t.encoder.push(s),
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        i += size;
    }
}

/// The text after `needle` up to a quote, a NUL or a non-printable byte.
fn after<'a>(hay: &'a [u8], needle: &[u8]) -> Option<&'a str> {
    let at = super::probe::find(hay, needle)? + needle.len();
    let rest = &hay[at..hay.len().min(at + 64)];
    let end = rest
        .iter()
        .position(|&b| b == b'"' || !(0x20..=0x7e).contains(&b))
        .unwrap_or(rest.len());
    std::str::from_utf8(&rest[..end]).ok().map(str::trim)
}

/// A model string that starts with `prefix` ("Canon EOS ", "NIKON ", "DC-"), up to a NUL.
fn model_string(hay: &[u8], prefix: &[u8]) -> Option<String> {
    let at = super::probe::find(hay, prefix)?;
    let rest = &hay[at..hay.len().min(at + 40)];
    let end = rest
        .iter()
        .position(|&b| !(0x20..=0x7e).contains(&b) || b == b'"')
        .unwrap_or(rest.len());
    let s = std::str::from_utf8(&rest[..end]).ok()?.trim();
    // A model name is letters, digits, spaces and a few marks; anything else is media bytes
    // that happen to spell the prefix.
    let tail = &s[prefix.len().min(s.len())..];
    let clean = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '/'));
    (clean && tail.chars().any(|c| c.is_ascii_alphanumeric())).then(|| s.to_string())
}

/// The top-level boxes of `buf` that are not media data, concatenated.
fn top_boxes(buf: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 8 <= buf.len() {
        let size = u32::from_be_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]) as usize;
        let kind = &buf[i + 4..i + 8];
        if size < 8 || !kind.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
            break;
        }
        if kind == b"mdat" || kind == b"moov" || i + size > buf.len() {
            break;
        }
        out.extend_from_slice(&buf[i..i + size]);
        i += size;
    }
    out
}

/// An MXF Identification set's UTF-16 string for local tag `tag` (0x3C01 company name, 0x3C02
/// product name).
fn mxf_string(head: &[u8], tag: u16) -> Option<String> {
    let t = tag.to_be_bytes();
    let mut i = 0;
    while i + 4 < head.len() {
        if head[i] == t[0] && head[i + 1] == t[1] {
            let n = u16::from_be_bytes([head[i + 2], head[i + 3]]) as usize;
            if (2..=128).contains(&n) && n % 2 == 0 && i + 4 + n <= head.len() {
                let units: Vec<u16> = head[i + 4..i + 4 + n]
                    .chunks(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                if let Ok(s) = String::from_utf16(&units) {
                    if let Some(s) = printable(s.as_bytes()) {
                        if s.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
                            return Some(s);
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Identifies the device from the index (`moov` bytes), the first bytes of the file (`head`,
/// whose top-level boxes are read) and its last bytes (`tail`, searched for maker strings: Sony
/// writes its XML there).
pub fn identify(moov: &[u8], head: &[u8], tail: &[u8]) -> Device {
    let mut t = Tags::default();
    let mut keys = Vec::new();
    walk(moov, 0, &mut t, &mut keys);
    let extra = top_boxes(head);
    walk(&extra, 0, &mut t, &mut keys);

    let mut d = Device::default();
    // The index and the boxes at the start: structured data, where maker strings are tags.
    let blob: Vec<u8> = [moov, &extra].concat();
    // Sony's XML can sit after the media data; only its `<Device …/>` element is read there.
    let xml: Vec<u8> = [&blob[..], tail].concat();
    if let Some((m, why)) = &t.make {
        d.make = normalize_make(m);
        d.evidence.push(format!("make \"{m}\" ({why})"));
    }
    if let Some((m, why)) = &t.model {
        d.model = Some(m.clone());
        d.evidence.push(format!("model \"{m}\" ({why})"));
    }
    // Sony XML: <Device manufacturer="Sony" modelName="ILCE-7M4" .../>
    if d.model.is_none() {
        let device = super::probe::find(&xml, b"<Device ").map(|i| &xml[i..xml.len().min(i + 256)]);
        if let Some(el) = device {
            if let Some(m) = after(el, b"modelName=\"").filter(|m| !m.is_empty()) {
                d.model = Some(m.to_string());
                d.evidence.push(format!("model \"{m}\" (XML metadata)"));
                if d.make.is_none() {
                    d.make = after(el, b"manufacturer=\"").and_then(normalize_make);
                }
            }
        }
    }
    if let Some(f) = &t.firmware {
        if let Some(m) = gopro_model(f) {
            d.make.get_or_insert_with(|| "GoPro".into());
            if d.model.is_none() {
                d.model = Some(m.into());
                d.evidence.push(format!("GoPro firmware \"{f}\""));
            }
        }
    }
    // GoPro: a `GPRO` block at the start of the media data holds the firmware too. It
    // survives when the index is gone.
    if d.model.is_none() {
        if let Some(f) = gpro_firmware(head) {
            if let Some(m) = gopro_model(&f) {
                d.make.get_or_insert_with(|| "GoPro".into());
                d.model = Some(m.into());
                d.evidence.push(format!(
                    "GoPro firmware \"{f}\" (GPRO block in the media data)"
                ));
            }
        }
    }
    // Compatible brands in `ftyp` that only one maker writes.
    if d.make.is_none() {
        if let Some(b) = ftyp_brands(head) {
            for (brand, make) in [(b"CAEP", "Canon"), (b"niko", "Nikon")] {
                if b.compatible.iter().any(|c| c == brand) {
                    d.make = Some(make.into());
                    d.evidence.push(format!(
                        "ftyp compatible brand \"{}\"",
                        String::from_utf8_lossy(brand)
                    ));
                    break;
                }
            }
        }
    }
    // MXF: the Identification set names the company and the product that wrote the file.
    if d.make.is_none() && head.len() >= 16 && head[..4] == [0x06, 0x0e, 0x2b, 0x34] {
        let h = &head[..head.len().min(256 << 10)];
        if let Some(company) = mxf_string(h, 0x3c01) {
            let product = mxf_string(h, 0x3c02).unwrap_or_default();
            let p = product.to_ascii_lowercase();
            if p.contains("catalyst") || p.contains("browse") || p.contains("premiere") {
                d.writer = Some(format!("{company} {product}").trim().to_string());
            } else {
                d.make = normalize_make(&company);
            }
            d.evidence
                .push(format!("MXF identification \"{company}\" \"{product}\""));
        }
    }
    // Fujifilm: "FUJIFILM DIGITAL CAMERA X-H2S".
    if d.model.is_none() {
        if let Some(m) = model_string(&blob, b"FUJIFILM DIGITAL CAMERA ") {
            let m = m["FUJIFILM DIGITAL CAMERA ".len()..].trim().to_string();
            d.make = Some("Fujifilm".into());
            d.evidence.push(format!("model string \"{m}\""));
            d.model = Some(m);
            d.model_searched = true;
        }
    }
    // Maker strings that carry the model.
    if d.model.is_none() {
        for (prefix, make) in [
            (&b"Canon EOS "[..], "Canon"),
            (b"NIKON Z", "Nikon"),
            (b"NIKON D", "Nikon"),
            (b"DC-GH", "Panasonic"),
            (b"DC-S", "Panasonic"),
            (b"DC-G", "Panasonic"),
            (b"DMC-", "Panasonic"),
            (b"ILCE-", "Sony"),
            (b"ILME-", "Sony"),
            (b"FDR-", "Sony"),
            (b"HDR-", "Sony"),
            (b"ZV-", "Sony"),
        ] {
            if let Some(m) = model_string(&blob, prefix) {
                d.make.get_or_insert_with(|| make.into());
                d.evidence.push(format!("model string \"{m}\""));
                d.model = Some(m);
                d.model_searched = true;
                break;
            }
        }
    }
    // Handler and compressor names name the maker.
    let names: Vec<&String> = t.handlers.iter().chain(&t.compressors).collect();
    let has = |s: &str| {
        names
            .iter()
            .any(|n| n.to_ascii_lowercase().contains(&s.to_ascii_lowercase()))
    };
    if d.make.is_none() {
        let by_name = [
            ("GoPro", "GoPro"),
            ("DJI", "DJI"),
            ("Insta360", "Insta360"),
            ("Ambarella", "Ambarella"),
            ("Core Media", "Apple"),
            ("Apple", "Apple"),
            ("Panasonic", "Panasonic"),
            ("Blackmagic", "Blackmagic"),
        ];
        for (needle, make) in by_name {
            if has(needle) {
                d.evidence
                    .push(format!("stream handler or compressor name \"{needle}\""));
                // Ambarella chips sit in many action cameras: not a maker on its own.
                if make != "Ambarella" {
                    d.make = Some(make.into());
                }
                break;
            }
        }
    }
    // Encoder strings: a camera or an editing app.
    for e in &t.encoder {
        let l = e.to_ascii_lowercase();
        if d.make.as_deref().is_none_or(|m| m == "DJI") && l.starts_with("dji") {
            d.make = Some("DJI".into());
            let m = e[3..].trim();
            if d.model.is_none() && !m.is_empty() {
                d.model = Some(m.to_string());
            }
            d.evidence.push(format!("encoder \"{e}\""));
        } else if d.make.is_none() && l.contains("insta360") {
            d.make = Some("Insta360".into());
            d.evidence.push(format!("encoder \"{e}\""));
        } else if d.writer.is_none() {
            let w = if l.starts_with("lavf") || l.contains("ffmpeg") {
                Some("FFmpeg")
            } else if l.contains("premiere") || l.contains("adobe") || l.contains("media encoder") {
                Some("Adobe")
            } else if l.contains("davinci") || l.contains("resolve") {
                Some("DaVinci Resolve")
            } else if l.contains("final cut") || l.contains("compressor") {
                Some("Final Cut Pro")
            } else if l.contains("obs") {
                Some("OBS Studio")
            } else if l.contains("handbrake") {
                Some("HandBrake")
            } else {
                None
            };
            if let Some(w) = w {
                d.writer = Some(w.into());
                d.evidence.push(format!("encoder \"{e}\""));
            }
        }
    }
    if d.writer.is_none() && has("Mainconcept") {
        d.writer = Some("an editing app".into());
        d.evidence.push("stream handler \"Mainconcept\"".into());
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Found by fuzzing (`fuzz/fuzz_targets/codec_units.rs`): a box after the first one that claims
    /// almost 2^64 bytes wrapped around, and the diagnosis stopped.
    #[test]
    fn a_huge_box_size_is_not_a_crash() {
        let mut moov = vec![0, 0, 0, 8];
        moov.extend(b"free");
        moov.extend([0, 0, 0, 1]);
        moov.extend(b"udta");
        for size in [u64::MAX, u64::MAX - 7, u64::MAX - 15] {
            let mut m = moov.clone();
            m.extend(size.to_be_bytes());
            m.extend([0; 32]);
            assert_eq!(identify(&m, &[], &[]).name(), None);
        }
    }

    fn bx(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn qt_text(s: &str) -> Vec<u8> {
        let mut v = (s.len() as u16).to_be_bytes().to_vec();
        v.extend_from_slice(&[0x15, 0xc7]);
        v.extend_from_slice(s.as_bytes());
        v
    }

    #[test]
    fn gopro_firmware_in_the_media_data_names_the_model() {
        // A GoPro file whose index is gone: ftyp, then mdat starting with the GPRO block.
        let mut head = bx(b"ftyp", b"mp41\x20\x13\x10\x18mp41");
        head.extend_from_slice(&[0, 0x7a, 0xde, 0x08]);
        head.extend_from_slice(b"mdatGPRO0\x02\0\0HD6.01.02.01.00LAJ7052616600");
        let d = identify(&[], &head, &[]);
        assert_eq!(d.name().as_deref(), Some("GoPro HERO6 Black"));
    }

    #[test]
    fn ftyp_brands_name_the_maker_and_sign_the_camera() {
        let nikon = bx(b"ftyp", b"qt  \x20\x16\x09\0qt  niko");
        assert_eq!(
            identify(&[], &nikon, &[]).name().as_deref(),
            Some("Nikon camera")
        );
        assert_eq!(
            ftyp_signature(&nikon).as_deref(),
            Some("qt  /20160900/qt  ,niko")
        );
        // DJI pads its compatible brands with zeros; the date still signs it.
        let dji = bx(b"ftyp", b"qt  \x20\x14\x02\0qt  \0\0\0\0\0\0\0\0");
        assert_eq!(ftyp_signature(&dji).as_deref(), Some("qt  /20140200/qt  "));
        // Apple and plain ISO files share their brands: no signature.
        assert_eq!(ftyp_signature(&bx(b"ftyp", b"qt  \0\0\0\0qt  ")), None);
        assert_eq!(
            ftyp_signature(&bx(b"ftyp", b"isom\0\0\x02\0isomiso2mp41")),
            None
        );
    }

    #[test]
    fn apple_keys_name_the_iphone() {
        let mut keys = vec![0, 0, 0, 0, 0, 0, 0, 2];
        for k in ["com.apple.quicktime.make", "com.apple.quicktime.model"] {
            keys.extend(bx(b"mdta", k.as_bytes()));
        }
        let data = |s: &str| {
            let mut b = vec![0, 0, 0, 1, 0, 0, 0, 0];
            b.extend_from_slice(s.as_bytes());
            bx(b"data", &b)
        };
        let ilst = [
            bx(&1u32.to_be_bytes(), &data("Apple")),
            bx(&2u32.to_be_bytes(), &data("iPhone 15 Pro")),
        ]
        .concat();
        let hdlr = bx(b"hdlr", &[0u8; 24]);
        let meta = bx(
            b"meta",
            &[hdlr, bx(b"keys", &keys), bx(b"ilst", &ilst)].concat(),
        );
        let moov = bx(b"moov", &meta);
        let d = identify(&moov, &[], &[]);
        assert_eq!(d.name().as_deref(), Some("iPhone 15 Pro"));
    }

    #[test]
    fn quicktime_tags_firmware_and_xml() {
        let udta = bx(
            b"udta",
            &[
                bx(b"\xa9mak", &qt_text("Canon")),
                bx(b"\xa9mod", &qt_text("Canon EOS R5")),
            ]
            .concat(),
        );
        let d = identify(&bx(b"moov", &udta), &[], &[]);
        assert_eq!(d.name().as_deref(), Some("Canon EOS R5"));

        let udta = bx(b"udta", &bx(b"FIRM", b"HD6.01.02.01.00"));
        let d = identify(&bx(b"moov", &udta), &[], &[]);
        assert_eq!(d.name().as_deref(), Some("GoPro HERO6 Black"));

        let xml = br#"<?xml version="1.0"?><Device manufacturer="Sony" modelName="ILCE-7M4" serialNo="1"/>"#;
        let head = [
            bx(b"ftyp", b"XAVC\0\0\0\0"),
            bx(b"uuid", &[&[0u8; 16][..], xml].concat()),
            bx(b"mdat", b""),
        ]
        .concat();
        let d = identify(&[], &head, &[]);
        assert_eq!(d.name().as_deref(), Some("Sony ILCE-7M4"));
    }

    #[test]
    fn handlers_and_encoders_name_the_maker_or_the_app() {
        let mut h = vec![0u8; 24];
        h.extend_from_slice(b"\x09GoPro AVC");
        let moov = bx(b"moov", &bx(b"trak", &bx(b"mdia", &bx(b"hdlr", &h))));
        assert_eq!(
            identify(&moov, &[], &[]).name().as_deref(),
            Some("GoPro camera")
        );

        let udta = bx(b"udta", &bx(b"\xa9too", &qt_text("Lavf60.3.100")));
        let d = identify(&bx(b"moov", &udta), &[], &[]);
        assert_eq!(d.name().as_deref(), Some("Exported with FFmpeg"));
        assert!(identify(&[], &[], &[]).name().is_none());
        // Sony's XML at the end of the file; Nikon's maker spelling.
        let tail = br#"<Device manufacturer="Sony" modelName="ILCE-6300" serialNo="1"/>"#;
        // Media bytes that spell a prefix are not a model.
        assert!(identify(&[], &[], b"\x00ZV-|W\x01").name().is_none());
        assert!(identify(b"ZV-%\x02", &[], &[]).name().is_none());
        assert_eq!(
            identify(&[], &[], tail).name().as_deref(),
            Some("Sony ILCE-6300")
        );
        let udta = bx(
            b"udta",
            &[
                bx(b"\xa9mak", &qt_text("NIKON CORPORATION")),
                bx(b"\xa9mod", &qt_text("NIKON D5")),
            ]
            .concat(),
        );
        let d = identify(&bx(b"moov", &udta), &[], &[]);
        assert_eq!(d.name().as_deref(), Some("Nikon D5"));
        let fuji = b"xxFUJIFILM DIGITAL CAMERA X-H2S\0\0";
        assert_eq!(
            identify(fuji, &[], &[]).name().as_deref(),
            Some("Fujifilm X-H2S")
        );
    }

    #[test]
    #[ignore = "needs FOOTAGEFIX_DEVICE_FILE"]
    fn device_of_a_file() {
        let Some(p) = std::env::var_os("FOOTAGEFIX_DEVICE_FILE") else {
            return;
        };
        let d = crate::diagnose::diagnose(std::path::Path::new(&p)).unwrap();
        let moov = d.moov.as_ref().map(|m| m.to_bytes()).unwrap_or_default();
        let mut t = Tags::default();
        let mut keys = Vec::new();
        walk(&moov, 0, &mut t, &mut keys);
        println!(
            "moov {} bytes\n{t:#?}\nkeys {keys:?}\n{:?}",
            moov.len(),
            d.device
        );
    }
}
