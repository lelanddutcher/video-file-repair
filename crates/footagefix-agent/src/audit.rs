//! The log of every message, for the person (`docs/design/agent-privacy.md` §10).

use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::session::own_file;

/// One message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// 1, 2, 3, … over the life of the session: a gap shows a missing line.
    pub n: u64,
    /// UTC, `2026-12-22T18:04:05Z`.
    pub time: String,
    /// True for what the agent received.
    pub to_agent: bool,
    /// Which connection, counted since the broker started.
    pub connection: u64,
    /// The exact text.
    pub text: String,
    /// The line in the file is cut or was changed: `n` is its place, and there is no text.
    #[serde(skip)]
    pub damaged: bool,
}

/// Called with each entry after it is written.
pub type Hook = Box<dyn Fn(&Entry) + Send + Sync>;

struct Log {
    file: std::fs::File,
    lines: u64,
    /// The last line was not finished: the next one starts on a new line.
    cut: bool,
}

pub struct Audit {
    file: Mutex<Log>,
    hook: Mutex<Option<Hook>>,
}

impl Audit {
    pub fn open(folder: &Path) -> io::Result<Audit> {
        let p = folder.join("audit.jsonl");
        // Windows does not say whether a file has a second name, so the log is written to a copy.
        #[cfg(windows)]
        if p.symlink_metadata().is_ok() {
            let new = folder.join("audit.jsonl.new");
            let mut old = own_file(&p, std::fs::OpenOptions::new().read(true))?;
            io::copy(&mut old, &mut crate::session::new_file(&new)?)?;
            drop(old);
            std::fs::rename(new, &p)?;
        }
        let mut o = std::fs::OpenOptions::new();
        let mut file = own_file(&p, o.read(true).append(true).create(true))?;
        let lines = io::BufReader::new(&file).split(b'\n').count() as u64;
        let mut cut = false;
        if file.metadata()?.len() > 0 {
            let mut last = [0u8];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            cut = last != *b"\n";
        }
        Ok(Audit {
            file: Mutex::new(Log { file, lines, cut }),
            hook: Mutex::new(None),
        })
    }

    pub fn on_entry(&self, hook: Hook) {
        *self.hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Writes one entry. The caller must not send `text` when this fails.
    pub fn write(&self, to_agent: bool, connection: u64, text: &str) -> io::Result<()> {
        let mut g = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let e = Entry {
            n: g.lines + 1,
            time: utc(SystemTime::now()),
            to_agent,
            connection,
            text: text.to_string(),
            damaged: false,
        };
        let mut line = if g.cut { vec![b'\n'] } else { Vec::new() };
        serde_json::to_writer(&mut line, &e).map_err(io::Error::other)?;
        line.push(b'\n');
        // A full disk can leave a part of it.
        g.cut = true;
        g.file.write_all(&line)?;
        g.cut = false;
        // On macOS and Linux a deleted file still takes text, but nobody can read it.
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&g.file.metadata()?) == 0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        g.lines += 1;
        drop(g);
        if let Some(h) = &*self.hook.lock().unwrap_or_else(|e| e.into_inner()) {
            h(&e);
        }
        Ok(())
    }

    /// Reads a session's log. A line that cannot be read is marked ([`Entry::damaged`]) and does
    /// not hide the others.
    pub fn read(folder: &Path) -> io::Result<Vec<Entry>> {
        let p = folder.join("audit.jsonl");
        let f = own_file(&p, std::fs::OpenOptions::new().read(true))?;
        io::BufReader::new(f)
            .split(b'\n')
            .zip(1..)
            .map(|(l, n)| {
                Ok(serde_json::from_slice(&l?).unwrap_or(Entry {
                    n,
                    time: String::new(),
                    to_agent: false,
                    connection: 0,
                    text: String::new(),
                    damaged: true,
                }))
            })
            .collect()
    }
}

/// `2026-12-22T18:04:05Z`.
fn utc(t: SystemTime) -> String {
    let s = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, s) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    // Days to a civil date, with years that start in March (Howard Hinnant's method).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (h, min, sec) = (s / 3600, s / 60 % 60, s % 60);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{sec:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn times() {
        let at = |s| utc(UNIX_EPOCH + Duration::from_secs(s));
        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(at(1_798_761_599), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn numbering_goes_on_after_a_restart() {
        let d = tempfile::tempdir().unwrap();
        for i in 1..=2 {
            let a = Audit::open(d.path()).unwrap();
            a.write(true, i, "{\"a\":\"\\n\"}").unwrap();
            a.write(false, i, "x\ny").unwrap();
        }
        let all = Audit::read(d.path()).unwrap();
        assert_eq!(all.iter().map(|e| e.n).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!(all[3].text, "x\ny");
    }

    #[test]
    fn a_cut_line_hides_nothing_else() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("audit.jsonl");
        let write = |t: &str| Audit::open(d.path()).unwrap().write(true, 1, t).unwrap();
        write("one");
        let mut b = std::fs::read(&p).unwrap();
        b.extend(b"{\"n\":2,\"time\":\"\xff");
        std::fs::write(&p, b).unwrap();
        write("three");
        let all = Audit::read(d.path()).unwrap();
        let shown: Vec<_> = all.iter().map(|e| (e.n, e.damaged, &*e.text)).collect();
        assert_eq!(
            shown,
            [(1, false, "one"), (2, true, ""), (3, false, "three")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_log_that_is_a_link_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let (p, other) = (d.path().join("audit.jsonl"), d.path().join("other"));
        std::fs::write(&other, "original").unwrap();
        std::os::unix::fs::symlink(&other, &p).unwrap();
        assert!(Audit::open(d.path()).is_err() && Audit::read(d.path()).is_err());
        std::fs::remove_file(&p).unwrap();
        std::fs::hard_link(&other, &p).unwrap();
        assert!(Audit::open(d.path()).is_err());
        assert_eq!(std::fs::read(&other).unwrap(), b"original");
    }
}
