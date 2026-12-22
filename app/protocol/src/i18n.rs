//! The one translation layer: every text the app shows goes through here.
//!
//! **English is the key.** The code holds the English text; `locales/<lang>.po` holds its
//! translation (the gettext format, which Poedit and most translation tools open). A text with
//! no translation shows in English, so a missing entry is never a blank. The tests at the end of
//! this file, in `app/ui/shell/tests/` and in `app/src-tauri/tests/` read the sources and fail
//! when a text has no entry in one of the languages.
//!
//! Three macros mark the texts:
//!
//! - [`t!`](crate::t): a fixed text, `t!("Retry")`.
//! - [`tf!`](crate::tf): a text with values, `tf!("Repair {n}", n = 12)`.
//! - [`tn!`](crate::tn): one or many, `tn!(n, "{n} file", "{n} files")`. Both are entries.
//!
//! [`key!`](crate::key) marks a text kept in a constant; show it with [`tr`].
//!
//! **Texts from the engine and the job** (`FileRow::line`, `FileDetail::headline`, …) reach the
//! page in English, and stay English in the log, in reports and in the saved job. The page shows
//! them through [`message`], which finds the entry a finished sentence was made from:
//! "recorded with GoPro HERO6" matches the entry `recorded with {camera}`. The engine needs no
//! translation code.
//!
//! The current language is one value for the whole program ([`set`]). The page redraws itself when
//! it changes; the back-end rebuilds the menu bar.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

/// A language the app speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Lang {
    #[default]
    En,
    Es,
    De,
    Ja,
}

impl Lang {
    pub const ALL: [Lang; 4] = [Lang::En, Lang::Es, Lang::De, Lang::Ja];
    /// The languages with a translation file.
    pub const TRANSLATED: [Lang; 3] = [Lang::Es, Lang::De, Lang::Ja];

    /// The code for `<html lang>` and the `.po` file's name.
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Es => "es",
            Lang::De => "de",
            Lang::Ja => "ja",
        }
    }

    /// The language's name in itself, for the language list.
    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Es => "Español",
            Lang::De => "Deutsch",
            Lang::Ja => "日本語",
        }
    }

    /// The language of a system locale ("de-CH", "es_MX.UTF-8", "ja"), when the app speaks it.
    pub fn from_locale(tag: &str) -> Option<Lang> {
        let primary = tag.split(['-', '_', '.']).next()?.to_ascii_lowercase();
        Lang::ALL.into_iter().find(|l| l.code() == primary)
    }

    fn source(self) -> &'static str {
        match self {
            Lang::En => "",
            Lang::Es => include_str!("../locales/es.po"),
            Lang::De => include_str!("../locales/de.po"),
            Lang::Ja => include_str!("../locales/ja.po"),
        }
    }

    /// The decimal mark and the thousands mark.
    fn marks(self) -> (char, char) {
        match self {
            Lang::En | Lang::Ja => ('.', ','),
            Lang::Es | Lang::De => (',', '.'),
        }
    }
}

/// The person's choice in Settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LangChoice {
    /// Follow the computer's language.
    #[default]
    System,
    En,
    Es,
    De,
    Ja,
}

impl LangChoice {
    pub fn of(l: Lang) -> LangChoice {
        match l {
            Lang::En => LangChoice::En,
            Lang::Es => LangChoice::Es,
            Lang::De => LangChoice::De,
            Lang::Ja => LangChoice::Ja,
        }
    }

    /// The language to show, given the system's languages, most wanted first.
    pub fn resolve(self, system: impl IntoIterator<Item = impl AsRef<str>>) -> Lang {
        match self {
            LangChoice::En => Lang::En,
            LangChoice::Es => Lang::Es,
            LangChoice::De => Lang::De,
            LangChoice::Ja => Lang::Ja,
            LangChoice::System => system
                .into_iter()
                .find_map(|t| Lang::from_locale(t.as_ref()))
                .unwrap_or_default(),
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Sets the language of the whole program.
pub fn set(l: Lang) {
    CURRENT.store(l as u8, Ordering::Relaxed);
}

pub fn current() -> Lang {
    Lang::ALL[CURRENT.load(Ordering::Relaxed) as usize % Lang::ALL.len()]
}

// ---------------------------------------------------------------------------------------------
// The catalogue
// ---------------------------------------------------------------------------------------------

/// A text with values, split at its `{…}` places, for [`message`].
struct Pattern {
    key: &'static str,
    /// The fixed parts; a value sits between each two.
    parts: Vec<&'static str>,
    names: Vec<&'static str>,
    /// Letters in the fixed parts: the pattern with the most wins.
    weight: usize,
}

/// One language's entries.
pub struct Catalog {
    entries: HashMap<&'static str, &'static str>,
    patterns: Vec<Pattern>,
}

/// Fixed letters a pattern needs before [`message`] trusts it. "{a}: {b}" would match anything.
const MIN_WEIGHT: usize = 4;
/// "{first} and {second}" has fewer; it is tried only inside another text.
const MIN_INNER_WEIGHT: usize = 3;

/// Reads the `msgid` and `msgstr` pairs of a `.po` file. Entries without a translation and the
/// header are left out.
pub fn parse_po(text: &str) -> Vec<(String, String)> {
    fn unquote(s: &str) -> String {
        let s = s.trim();
        let s = s
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or("");
        let mut out = String::with_capacity(s.len());
        let mut it = s.chars();
        while let Some(c) = it.next() {
            match c {
                '\\' => match it.next() {
                    Some('n') => out.push('\n'),
                    Some(c) => out.push(c),
                    None => {}
                },
                c => out.push(c),
            }
        }
        out
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let (mut id, mut st) = (String::new(), String::new());
    let mut in_str = false;
    for line in text.lines().chain(["msgid \"\""]) {
        let line = line.trim();
        if let Some(q) = line.strip_prefix("msgid ") {
            if in_str && !id.is_empty() && !st.is_empty() {
                out.push((std::mem::take(&mut id), std::mem::take(&mut st)));
            }
            id = unquote(q);
            st = String::new();
            in_str = false;
        } else if let Some(q) = line.strip_prefix("msgstr ") {
            st = unquote(q);
            in_str = true;
        } else if line.starts_with('"') {
            if in_str { &mut st } else { &mut id }.push_str(&unquote(line));
        }
    }
    out
}

/// Splits "a {x} b" into its fixed parts and value names.
fn split(key: &str) -> (Vec<&str>, Vec<&str>) {
    let (mut parts, mut names) = (Vec::new(), Vec::new());
    let mut rest = key;
    while let Some(a) = rest.find('{') {
        let Some(b) = rest[a..].find('}') else { break };
        parts.push(&rest[..a]);
        names.push(&rest[a + 1..a + b]);
        rest = &rest[a + b + 1..];
    }
    parts.push(rest);
    (parts, names)
}

/// The `{…}` names of a text, sorted: a translation must use the same ones.
pub fn places(text: &str) -> Vec<String> {
    let mut n: Vec<String> = split(text).1.into_iter().map(String::from).collect();
    n.sort();
    n
}

impl Catalog {
    fn build(pairs: Vec<(String, String)>) -> Catalog {
        let mut entries = HashMap::with_capacity(pairs.len());
        let mut patterns = Vec::new();
        for (id, st) in pairs {
            // The catalogues live as long as the program.
            let id: &'static str = Box::leak(id.into_boxed_str());
            let st: &'static str = Box::leak(st.into_boxed_str());
            entries.insert(id, st);
            let (parts, names) = split(id);
            let weight = parts
                .iter()
                .flat_map(|p| p.chars())
                .filter(|c| c.is_alphabetic())
                .count();
            if !names.is_empty() && weight >= MIN_INNER_WEIGHT {
                patterns.push(Pattern {
                    key: id,
                    parts,
                    names,
                    weight,
                });
            }
        }
        patterns.sort_by(|a, b| b.weight.cmp(&a.weight).then(a.key.cmp(b.key)));
        Catalog { entries, patterns }
    }

    pub fn get(&self, en: &str) -> Option<&'static str> {
        self.entries.get(en).copied()
    }

    pub fn keys(&self) -> impl Iterator<Item = &'static str> {
        self.entries.keys().copied()
    }
}

/// A language's catalogue. `None` for English.
pub fn catalog(l: Lang) -> Option<&'static Catalog> {
    static CATALOGS: [OnceLock<Catalog>; 4] = [const { OnceLock::new() }; 4];
    if l == Lang::En {
        return None;
    }
    Some(CATALOGS[l as usize].get_or_init(|| {
        let mut pairs = parse_po(l.source());
        if let Some(more) = EXTRA.get() {
            for (lang, po) in *more {
                if *lang == l {
                    pairs.extend(parse_po(po));
                }
            }
        }
        Catalog::build(pairs)
    }))
}

static EXTRA: OnceLock<&'static [(Lang, &'static str)]> = OnceLock::new();

/// Adds an app's own `.po` texts to the shared ones (DATfix has texts FootageFix lacks). Call it
/// once, before the first text is shown.
pub fn add_catalogs(more: &'static [(Lang, &'static str)]) {
    let _ = EXTRA.set(more);
}

// ---------------------------------------------------------------------------------------------
// Looking up
// ---------------------------------------------------------------------------------------------

/// The text in the current language.
pub fn tr(en: &'static str) -> &'static str {
    tr_in(current(), en)
}

pub fn tr_in(l: Lang, en: &'static str) -> &'static str {
    catalog(l).and_then(|c| c.get(en)).unwrap_or(en)
}

/// Puts values into the `{name}` places of a text.
pub fn fill(text: &str, args: &[(&str, String)]) -> String {
    let (parts, names) = split(text);
    let mut out = String::with_capacity(text.len() + 16);
    for (i, p) in parts.iter().enumerate() {
        out.push_str(p);
        if let Some(n) = names.get(i) {
            match args.iter().find(|(k, _)| k == n) {
                Some((_, v)) => out.push_str(v),
                None => {
                    out.push('{');
                    out.push_str(n);
                    out.push('}');
                }
            }
        }
    }
    out
}

/// A finished English text from the back-end, in the current language. What has no entry stays
/// English.
pub fn message(text: &str) -> String {
    message_in(current(), text).0
}

/// [`message`] in a given language, and whether every part of the text had an entry.
pub fn message_in(l: Lang, text: &str) -> (String, bool) {
    match catalog(l) {
        None => (text.to_string(), true),
        Some(c) => translate(c, l, text, 0),
    }
}

/// Text that is the same in every language: a file name, a number, a camera, a codec.
fn is_plain(s: &str) -> bool {
    !s.chars().any(char::is_alphabetic)
}

fn translate(c: &Catalog, l: Lang, text: &str, depth: u8) -> (String, bool) {
    let t = text.trim();
    if t.is_empty() {
        return (text.to_string(), true);
    }
    if let Some(e) = c.get(t) {
        return (e.to_string(), true);
    }
    if is_plain(t) {
        return (localize_number(l, t), true);
    }
    if depth > 3 {
        return (text.to_string(), false);
    }
    let min = if depth == 0 {
        MIN_WEIGHT
    } else {
        MIN_INNER_WEIGHT
    };
    for p in c.patterns.iter().filter(|p| p.weight >= min) {
        if let Some(vals) = capture(&p.parts, t) {
            // A value never runs over a sentence's end, and a short pattern ("{maker} camera")
            // takes short values, or a text with an entry of its own: else it would swallow a
            // sentence it does not know.
            let words = if p.weight < 12 { 6 } else { usize::MAX };
            // `{n}` is always a number: "Unknown camera" is not "{n} camera".
            let fits = p.names.iter().zip(&vals).all(|(name, v)| {
                !v.contains(". ")
                    && (v.split(' ').count() <= words || c.get(v).is_some())
                    && (*name != "n" || v.chars().all(|c| c.is_ascii_digit() || c == ','))
            });
            if !fits {
                continue;
            }
            let args: Vec<(&str, String)> = p
                .names
                .iter()
                .copied()
                .zip(vals.iter().map(|v| {
                    // A value can be a text of its own ("because {reason}"); a file name or a
                    // camera is not, and stays.
                    let (s, whole) = translate(c, l, v, depth + 1);
                    if whole { s } else { localize_number(l, v) }
                }))
                .collect();
            return (fill(c.get(p.key).unwrap_or(p.key), &args), true);
        }
    }
    // Several lines, or several sentences: each on its own.
    if t.contains('\n') {
        let done: Vec<(String, bool)> = t
            .split('\n')
            .map(|p| translate(c, l, p, depth + 1))
            .collect();
        let all = done.iter().all(|d| d.1);
        let v: Vec<String> = done.into_iter().map(|d| d.0).collect();
        return (v.join("\n"), all);
    }
    for (at, _) in t.match_indices(". ").collect::<Vec<_>>().into_iter().rev() {
        let (head, tail) = (&t[..at + 1], t[at + 2..].trim_start());
        let (h, ok) = translate(c, l, head, depth + 1);
        if ok {
            let (r, rest_ok) = translate(c, l, tail, depth);
            let gap = if l == Lang::Ja { "" } else { " " };
            return (format!("{h}{gap}{r}"), rest_ok);
        }
    }
    // A title used as a sentence ("No permission."), and clauses joined with "; ".
    if let Some(e) = t.strip_suffix('.').and_then(|t| c.get(t)) {
        let stop = if l == Lang::Ja { "。" } else { "." };
        return (format!("{e}{stop}"), true);
    }
    if let Some((a, b)) = t.split_once("; ") {
        let (a, ok) = translate(c, l, a, depth + 1);
        let (b, rest_ok) = translate(c, l, b, depth + 1);
        if ok || rest_ok {
            return (format!("{a}; {b}"), ok && rest_ok);
        }
    }
    (text.to_string(), false)
}

/// A finished English text with everything that came from a file or a person taken out, for a
/// public report. Only this program's own words stay (texts and patterns of the catalogue), and
/// numbers with their units. Every other value becomes `…`; a text without an entry becomes
/// [`LEFT_OUT`]. So a new kind of name cannot slip through: what is not known is not shown.
pub fn scrub(text: &str) -> String {
    let c = catalog(Lang::Es).expect("a catalogue");
    scrub_with(c, text, 0).unwrap_or_else(|| LEFT_OUT.to_string())
}

/// Stands for a text that [`scrub`] does not know.
pub const LEFT_OUT: &str = "(text left out)";

/// "1.7 s", "48 kHz", "1,284", "95 %". Not a date, a time of day or a long number, which could be
/// a serial number.
fn is_measure(v: &str) -> bool {
    const UNITS: [&str; 14] = [
        "s", "ms", "min", "h", "fps", "Hz", "kHz", "KB", "MB", "GB", "TB", "bytes", "B", "%",
    ];
    v.split([' ', '\u{a0}']).all(|w| {
        let digits = w.chars().filter(char::is_ascii_digit).count();
        UNITS.contains(&w)
            || ((1..=6).contains(&digits)
                && w.chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '%')))
    })
}

fn scrub_with(c: &Catalog, text: &str, depth: u8) -> Option<String> {
    let t = text.trim();
    if t.is_empty() {
        return Some(String::new());
    }
    if c.get(t).is_some() || is_measure(t) {
        return Some(t.to_string());
    }
    if depth > 4 {
        return None;
    }
    if t.contains('\n') {
        let lines: Vec<String> = t
            .split('\n')
            .map(|l| scrub_with(c, l, depth + 1).unwrap_or_else(|| LEFT_OUT.into()))
            .collect();
        return Some(lines.join("\n"));
    }
    for p in c.patterns.iter().filter(|p| p.weight >= MIN_WEIGHT) {
        let Some(vals) = capture(&p.parts, t) else {
            continue;
        };
        if vals.iter().any(|v| v.contains(". ")) {
            continue;
        }
        let args: Vec<(&str, String)> = p
            .names
            .iter()
            .copied()
            .zip(
                vals.iter()
                    .map(|v| scrub_with(c, v, depth + 1).unwrap_or_else(|| "…".into())),
            )
            .collect();
        return Some(fill(p.key, &args));
    }
    for (at, _) in t.match_indices(". ").collect::<Vec<_>>().into_iter().rev() {
        if let Some(head) = scrub_with(c, &t[..at + 1], depth + 1) {
            let tail =
                scrub_with(c, &t[at + 2..], depth + 1).unwrap_or_else(|| LEFT_OUT.to_string());
            return Some(format!("{head} {tail}"));
        }
    }
    if t.strip_suffix('.').is_some_and(|t| c.get(t).is_some()) {
        return Some(t.to_string());
    }
    None
}

/// The values between a pattern's fixed parts, when `t` was made from it. Each value is as short
/// as can be, not empty, and on one line.
fn capture<'a>(parts: &[&str], t: &'a str) -> Option<Vec<&'a str>> {
    fn go<'a>(parts: &[&str], t: &'a str, out: &mut Vec<&'a str>) -> bool {
        // `parts` starts after a value: find where it ends.
        let (first, rest) = (parts[0], &parts[1..]);
        if rest.is_empty() {
            let Some(v) = t.strip_suffix(first) else {
                return false;
            };
            if v.is_empty() || v.contains('\n') {
                return false;
            }
            out.push(v);
            return true;
        }
        if first.is_empty() {
            return false; // two values side by side cannot be told apart
        }
        for (at, _) in t.match_indices(first) {
            if at == 0 {
                continue;
            }
            if t[..at].contains('\n') {
                return false;
            }
            out.push(&t[..at]);
            if go(rest, &t[at + first.len()..], out) {
                return true;
            }
            out.pop();
        }
        false
    }
    let t = t.strip_prefix(parts[0])?;
    let mut out = Vec::new();
    go(&parts[1..], t, &mut out).then_some(out)
}

/// A number as people write it in the current language: "1.5" is "1,5" in German. `text` may hold
/// a unit ("3.3 s"); anything that is not one decimal number stays.
pub fn number(text: &str) -> String {
    localize_number(current(), text)
}

fn localize_number(l: Lang, text: &str) -> String {
    let (dec, tho) = l.marks();
    if dec == '.' {
        return text.to_string();
    }
    let first = text.split(' ').next().unwrap_or("");
    let digits = first.trim_start_matches(['\u{2212}', '-']);
    let decimal = digits.matches('.').count() == 1
        && !digits.starts_with('.')
        && !digits.ends_with('.')
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.');
    // "1,284" and "12,345,678".
    let grouped = digits.contains(',')
        && digits.split(',').enumerate().all(|(i, g)| {
            g.chars().all(|c| c.is_ascii_digit())
                && (g.len() == 3 || (i == 0 && !g.is_empty() && g.len() < 3))
        });
    let shown: String = if decimal {
        first.replace('.', &dec.to_string())
    } else if grouped {
        first.replace(',', &tho.to_string())
    } else {
        return text.to_string();
    };
    format!("{shown}{}", &text[first.len()..])
}

/// A fixed text in the current language.
#[macro_export]
macro_rules! t {
    ($en:literal) => {
        $crate::i18n::tr($en)
    };
}

/// Marks a text kept in a constant, so the tests see it. Show it with `i18n::tr`.
#[macro_export]
macro_rules! key {
    ($en:literal) => {
        $en
    };
}

/// A text with values, in the current language.
#[macro_export]
macro_rules! tf {
    ($en:literal $(, $name:ident = $v:expr)* $(,)?) => {
        $crate::i18n::fill($crate::i18n::tr($en), &[$((stringify!($name), $v.to_string())),*])
    };
}

/// One or many: `tn!(n, "{n} file", "{n} files")`. `{n}` is the number, with its thousands
/// marks; more values may follow.
#[macro_export]
macro_rules! tn {
    ($n:expr, $one:literal, $many:literal $(, $name:ident = $v:expr)* $(,)?) => {{
        let n: usize = $n;
        let en = if n == 1 { $crate::i18n::tr($one) } else { $crate::i18n::tr($many) };
        $crate::i18n::fill(en, &[("n", $crate::i18n::count(n)) $(, (stringify!($name), $v.to_string()))*])
    }};
}

/// `1,284`, or `1.284` in German and Spanish.
pub fn count(n: usize) -> String {
    let (_, tho) = current().marks();
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(tho);
        }
        out.push(c);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Reading the sources (for the tests of this crate, the shell and the back-end)
// ---------------------------------------------------------------------------------------------

/// The plain sentences of a Rust source that no entry covers, as they would look finished, with
/// `7` for every value. Test modules, comments and words that never reach a person (`skip`) are
/// left out. Used by tests only.
pub fn uncovered(source: &str, skip: &[&str]) -> Vec<String> {
    // Windows checks sources out with CRLF.
    let source = source.replace("\r\n", "\n");
    let code = source.split("#[cfg(test)]\nmod ").next().unwrap_or("");
    let code: String = code
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(|l| [l, "\n"])
        .collect();
    let code = code.replace("'\"'", "");
    let mut out: Vec<String> = literals(&code)
        .filter(|t| {
            let words = t
                .split(|c: char| !c.is_alphabetic())
                .filter(|w| w.len() > 1 && w.chars().skip(1).all(char::is_lowercase))
                .count();
            words >= 2 && t.contains(' ') && !skip.iter().any(|s| t.contains(s))
        })
        .map(|t| {
            let (parts, _) = split(&t);
            parts.join("7").trim().to_string()
        })
        .filter(|t| !message_in(Lang::De, t).1)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The texts a Rust source marks with `t!`, `tf!`, `tn!` and `key!`. Used by tests only.
pub fn marked_texts(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for mac in ["t!(", "tf!(", "tn!(", "key!("] {
        for (at, _) in source.match_indices(mac) {
            let before = source[..at].chars().next_back();
            let line = source[..at].rfind('\n').map_or(0, |i| i + 1);
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '`')
                || source[line..at].trim_start().starts_with("//")
            {
                continue;
            }
            let args = &source[at + mac.len()..];
            let mut lits = literals(args);
            if mac == "tn!(" {
                out.extend(lits.by_ref().take(2));
            } else {
                out.extend(lits.next());
            }
        }
    }
    out
}

/// The string literals of a piece of Rust source, unescaped, in order.
pub fn literals(src: &str) -> impl Iterator<Item = String> + '_ {
    let mut it = src.chars().peekable();
    std::iter::from_fn(move || {
        it.by_ref().find(|&c| c == '"')?;
        let mut s = String::new();
        while let Some(c) = it.next() {
            match c {
                '"' => break,
                '\\' => match it.next()? {
                    'n' => s.push('\n'),
                    '\n' => while it.next_if(|c| c.is_whitespace()).is_some() {},
                    'u' => {
                        let hex: String = it
                            .by_ref()
                            .skip_while(|&c| c == '{')
                            .take_while(|&c| c != '}')
                            .collect();
                        s.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                    }
                    c => s.push(c),
                },
                c => s.push(c),
            }
        }
        Some(s)
    })
}

/// The texts without a (matching) translation, one line each: "es: Retry". Used by tests.
pub fn missing(texts: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for t in texts {
        for l in Lang::TRANSLATED {
            match catalog(l).and_then(|c| c.get(&t)) {
                None => out.push(format!("{}: {t}", l.code())),
                Some(tr) if places(tr) != places(&t) => {
                    out.push(format!("{}: {t} (its {{…}} places differ)", l.code()))
                }
                Some(_) => {}
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat(pairs: &[(&str, &str)]) -> Catalog {
        Catalog::build(
            pairs
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        )
    }

    #[test]
    fn locales_and_choices_resolve() {
        assert_eq!(Lang::from_locale("de-CH"), Some(Lang::De));
        assert_eq!(Lang::from_locale("es_MX.UTF-8"), Some(Lang::Es));
        assert_eq!(Lang::from_locale("C"), None);
        let sys = |l: &[&str]| LangChoice::System.resolve(l.iter().copied());
        assert_eq!(sys(&["fr-FR", "ja-JP", "en-US"]), Lang::Ja);
        assert_eq!(sys(&["fr-FR"]), Lang::En);
        assert_eq!(LangChoice::De.resolve(["ja"]), Lang::De);
    }

    #[test]
    fn po_files_parse() {
        let po = "msgid \"\"\nmsgstr \"\"\n\"Language: de\\n\"\n\n# note\nmsgid \"Say \\\"hi\\\"\"\nmsgstr \"\"\n\"Sag \"\n\"\\\"hallo\\\"\"\n\nmsgid \"Later\"\nmsgstr \"\"\n";
        assert_eq!(
            parse_po(po),
            [("Say \"hi\"".to_string(), "Sag \"hallo\"".to_string())]
        );
    }

    #[test]
    fn finished_sentences_find_their_entry() {
        let c = cat(&[
            ("recorded with {camera}", "aufgenommen mit {camera}"),
            ("{maker} camera", "{maker}-Kamera"),
            ("{n} shiny camera", "{n} glänzende Kamera"),
            (
                "Saved in {folder} because {reason}.",
                "In {folder} gesichert, weil {reason}.",
            ),
            (
                "the original is on a card",
                "das Original auf einer Karte liegt",
            ),
            ("The last {time} are missing.", "Die letzten {time} fehlen."),
        ]);
        let de = |s: &str| translate(&c, Lang::De, s, 0);
        assert_eq!(
            de("recorded with GoPro HERO6 Black"),
            ("aufgenommen mit GoPro HERO6 Black".into(), true)
        );
        // A value that is a text of its own is translated too; a folder stays.
        assert_eq!(
            de("Saved in /Movies because the original is on a card."),
            (
                "In /Movies gesichert, weil das Original auf einer Karte liegt.".into(),
                true
            )
        );
        // Two sentences; the number is written as in German.
        assert_eq!(
            de("The last 3.3 s are missing. Saved in A because the original is on a card."),
            (
                "Die letzten 3,3 s fehlen. In A gesichert, weil das Original auf einer Karte liegt."
                    .into(),
                true
            )
        );
        // `{n}` takes a number only.
        assert_eq!(de("Sony shiny camera").0, "Sony shiny-Kamera");
        // A sentence without an entry stays, and is not swallowed by a short pattern.
        let s = "Choose a healthy clip that was made by the very same camera";
        assert_eq!(de(s), (s.to_string(), false));
    }

    #[test]
    fn scrub_keeps_only_our_own_words() {
        let c = cat(&[
            ("Saved in {folder} because {reason}.", "x {folder} {reason}"),
            ("the original is on a card", "x"),
            ("The last {time} are missing.", "x {time}"),
            ("No permission", "x"),
        ]);
        let s = |t: &str| scrub_with(&c, t, 0);
        assert_eq!(
            s("Saved in /Users/sam/Films because the original is on a card.").as_deref(),
            Some("Saved in … because the original is on a card.")
        );
        assert_eq!(
            s("The last 3.3 s are missing. Sam's wedding, 12 May.").as_deref(),
            Some("The last 3.3 s are missing. (text left out)")
        );
        // A date, a time and a serial number are no measures.
        for v in ["2026-05-12", "14:32:05", "0123456789"] {
            assert_eq!(
                s(&format!("The last {v} are missing.")).as_deref(),
                Some("The last … are missing.")
            );
        }
        assert_eq!(s("No permission.").as_deref(), Some("No permission."));
        assert_eq!(s("Sam's wedding"), None);
    }

    #[test]
    fn numbers_follow_the_language() {
        assert_eq!(localize_number(Lang::De, "3.3 s"), "3,3 s");
        assert_eq!(localize_number(Lang::Es, "1,284"), "1.284");
        assert_eq!(localize_number(Lang::Ja, "3.3 s"), "3.3 s");
        assert_eq!(localize_number(Lang::De, "1.2.3"), "1.2.3");
        assert_eq!(localize_number(Lang::De, "0:39"), "0:39");
        assert_eq!(localize_number(Lang::De, "\u{2212}0.5 s"), "\u{2212}0,5 s");
    }

    #[test]
    fn marked_texts_are_found_in_sources() {
        let src = "a(t!(\"One\")); tn!(n, \"{n} file\", \"{n} files\", x = \"no\");\n// t!(\"comment\")\nformat!(\"no\"); key!(\"A \\\n   b\")";
        let mut got = marked_texts(src);
        got.sort();
        assert_eq!(got, ["A b", "One", "{n} file", "{n} files"]);
    }

    /// Every entry keeps its values, and no entry is left without a translation.
    #[test]
    fn the_catalogues_agree() {
        let mut all: Vec<Vec<String>> = Vec::new();
        for l in Lang::TRANSLATED {
            let mut ids = Vec::new();
            let mut id = String::new();
            for line in l.source().lines() {
                if let Some(q) = line.strip_prefix("msgid ") {
                    id = q.to_string();
                } else if line.starts_with("msgstr ") && id != "\"\"" {
                    ids.push(id.clone());
                }
            }
            let n = ids.len();
            ids.sort();
            ids.dedup();
            assert_eq!(ids.len(), n, "{}: an entry appears twice", l.code());
            assert_eq!(
                parse_po(l.source()).len(),
                n,
                "{}: an entry has no translation",
                l.code()
            );
            all.push(ids);
        }
        assert_eq!(all[0], all[1], "es and de have different entries");
        assert_eq!(all[0], all[2], "es and ja have different entries");
        let keys = parse_po(Lang::De.source()).into_iter().map(|p| p.0);
        let bad = missing(keys);
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}
