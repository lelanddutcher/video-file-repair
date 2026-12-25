//! Every text the shell shows has a translation, and no text skips the translation layer.

use job_protocol::i18n::{self, Lang};
use job_protocol::{Status, key};

fn sources() -> Vec<(String, String)> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    let mut out: Vec<(String, String)> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n");
            (name, without_tests(&text))
        })
        .collect();
    out.sort();
    out
}

/// The source without its test module.
fn without_tests(s: &str) -> String {
    match s.find("#[cfg(test)]") {
        Some(a) => {
            let b = s[a..].find("\n}\n").map_or(s.len(), |i| a + i + 3);
            format!("{}{}", &s[..a], &s[b..])
        }
        None => s.to_string(),
    }
}

#[test]
fn every_text_has_a_translation() {
    let mut texts: Vec<String> = sources()
        .iter()
        .flat_map(|(_, s)| i18n::marked_texts(s))
        .collect();
    assert!(texts.len() > 200, "the sources were not read");
    texts.extend(Status::ALL.iter().map(|s| s.label().to_string()));
    let bad = i18n::missing(texts);
    assert!(
        bad.is_empty(),
        "{} texts have no translation. Add them to app/protocol/locales/*.po \
         (CONTRIBUTING.md, \"Translations\"):\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// A string that reads like words for people, outside the macros, is a text someone forgot.
#[test]
fn no_text_skips_the_translation_layer() {
    // Names and keys that are the same in every language, or never shown.
    const FINE: &[&str] = &[
        "FootageFix",
        "Escape",
        "Home",
        "End",
        "Rejected",
        "Canon",
        "Unknown",
        "Unknown camera",
        "Unknown format",
        "Mac OS X",
        "Windows",
        "Enter",
    ];
    let mut bad = Vec::new();
    for (name, src) in sources() {
        // The test hook speaks English to scripts.
        if name == "dev.rs" {
            continue;
        }
        let mut src: String = src
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for t in i18n::marked_texts(&src) {
            // Taken out by their source spelling, so only unmarked strings are left.
            for mac in ["t!(", "tf!(", "tn!(", "key!("] {
                src = src.replace(&format!("{mac}\"{}\"", t.replace('"', "\\\"")), mac);
            }
        }
        for t in i18n::literals(&src.replace("'\"'", "")) {
            let words = t
                .split(' ')
                .filter(|w| w.chars().all(char::is_alphabetic) && w.len() > 1);
            let sentence = t.chars().next().is_some_and(char::is_uppercase)
                && t.chars().filter(|c| c.is_lowercase()).count() > 2
                && words.count() > 0;
            if sentence
                && !FINE.contains(&t.as_str())
                && !t.contains("Arrow")
                && !t.starts_with("Page")
            {
                bad.push(format!("{name}: {t}"));
            }
        }
    }
    bad.retain(|b| !i18n_marked(b));
    assert!(
        bad.is_empty(),
        "texts outside t!, tf!, tn! or key!:\n{}",
        bad.join("\n")
    );
}

/// Multi-line and plural texts are marked, but their source spelling differs from the text.
fn i18n_marked(entry: &str) -> bool {
    let text = entry.split_once(": ").map_or("", |x| x.1);
    i18n::catalog(Lang::De).is_some_and(|c| c.get(text).is_some())
}

/// Labels that sit in a fixed space: a translation much longer than the English breaks the line.
/// The layout check in the browser (`app/ui/e2e`) measures the real overflow.
#[test]
fn short_labels_stay_short() {
    /// Room a label takes: a Japanese character is as wide as two Latin ones.
    fn width(s: &str) -> usize {
        s.chars()
            .map(|c| if c as u32 > 0x2e80 { 2 } else { 1 })
            .sum()
    }
    let labels = [
        key!("Strips"),
        key!("List"),
        key!("To scale"),
        key!("Previews"),
        key!("Filter"),
        key!("Camera"),
        key!("Folder"),
        key!("Flat"),
        key!("Overview"),
        key!("Strategies"),
        key!("Log"),
        key!("Resume"),
        key!("Pause"),
        key!("Stop"),
        key!("Cancel"),
        key!("New job"),
        key!("Report CSV"),
        key!("Save to"),
    ];
    let texts = labels
        .into_iter()
        .chain(Status::ALL.iter().map(|s| s.label()));
    for en in texts {
        for l in Lang::TRANSLATED {
            let t = i18n::tr_in(l, en);
            let max = width(en) * 2 + 5;
            assert!(
                width(t) <= max.max(12),
                "{}: \"{t}\" is too long for \"{en}\"",
                l.code()
            );
        }
    }
}
