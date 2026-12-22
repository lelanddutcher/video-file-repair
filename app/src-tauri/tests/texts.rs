//! Every text the back-end shows by itself (menus, dialogs, notifications) has a translation.

use std::path::Path;

use job_protocol::i18n;

fn sources(dir: &Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(std::fs::read_to_string(&p).unwrap());
        }
    }
}

#[test]
fn every_marked_text_has_a_translation() {
    let mut src = Vec::new();
    sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut src);
    let texts: Vec<String> = src.iter().flat_map(|s| i18n::marked_texts(s)).collect();
    assert!(texts.len() > 40, "the sources were not read");
    let bad = i18n::missing(texts);
    assert!(
        bad.is_empty(),
        "texts without a translation (app/protocol/locales/*.po):\n{}",
        bad.join("\n")
    );
}
