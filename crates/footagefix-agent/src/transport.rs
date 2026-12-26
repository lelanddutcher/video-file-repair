//! How messages travel: standard input and output, a local socket, or 127.0.0.1.
//!
//! Every outgoing message goes through [`serve`], which logs it first. A message that cannot
//! be logged is not sent.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::broker::Broker;
use crate::mcp::{self, Conn};
use crate::protect::{self, Peer};

/// The longest message an agent may send.
const MAX_LINE: u64 = 1 << 20;
/// Connections at the same time.
const MAX_CONNECTIONS: usize = 16;
/// First line of a connection, before the key.
const HELLO: &str = "footagefix-agent 1 ";
const WELCOME: &[u8] = b"welcome\n";

/// Which connections to serve.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rules {
    /// Refuse every connection except a checked separate user.
    pub require_separate_user: bool,
}

/// Reads one line of at most `max` bytes. `Ok(None)` at the end or when the line is too long.
fn read_line(r: &mut impl BufRead, max: u64) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    r.take(max).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') && (line.is_empty() || line.len() as u64 >= max) {
        return Ok(None);
    }
    Ok(Some(line))
}

/// Answers messages until the input ends.
fn serve(b: &Broker, c: &Conn, input: impl Read, mut output: impl Write) -> io::Result<()> {
    let n = b.0.connections.fetch_add(1, Ordering::Relaxed) + 1;
    let mut input = BufReader::new(input);
    while let Some(line) = read_line(&mut input, MAX_LINE)? {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let text = String::from_utf8_lossy(&line);
        b.0.audit.write(false, n, text.trim_end())?;
        if let Some(mut out) = mcp::answer(b, c, &line) {
            b.0.audit.write(true, n, &out)?;
            out.push('\n');
            output.write_all(out.as_bytes())?;
            output.flush()?;
        }
    }
    Ok(())
}

/// Where a relay connects, and the key: `ffa1-<key>@127.0.0.1:<port>`, or
/// `ffa1-<key>-<user>@<socket path>`. The user is the person's number in the system: the relay
/// gives the key to nobody else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    key: String,
    pub address: Address,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    Socket {
        path: PathBuf,
        /// Who must listen there.
        user: u32,
    },
    /// `host:port`.
    Tcp(String),
}

impl Ticket {
    pub fn parse(s: &str) -> Option<Ticket> {
        let (key, address) = s.trim().strip_prefix("ffa1-")?.split_once('@')?;
        let (key, address) = if address.starts_with('/') {
            let (key, user) = key.split_once('-')?;
            let (path, user) = (address.into(), user.parse().ok()?);
            (key, Address::Socket { path, user })
        } else {
            (key, Address::Tcp(address.into()))
        };
        let ok = key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit());
        ok.then(|| Ticket {
            key: key.into(),
            address,
        })
    }
}

impl std::fmt::Display for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ffa1-{}", self.key)?;
        match &self.address {
            Address::Socket { path, user } => write!(f, "-{user}@{}", path.display()),
            Address::Tcp(a) => write!(f, "@{a}"),
        }
    }
}

/// A two-way stream with a second handle for writing.
trait Stream: Read + Write + Send + Sized + 'static {
    fn twin(&self) -> io::Result<Self>;
    fn limit(&self, t: Option<Duration>) -> io::Result<()>;
    fn hang_up(&self);
    /// Ends only this side's sending: answers can still arrive.
    fn finish(&self);
    fn peer(&self) -> Peer;
}

impl Stream for TcpStream {
    fn twin(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn limit(&self, t: Option<Duration>) -> io::Result<()> {
        self.set_read_timeout(t)
    }
    fn hang_up(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
    fn finish(&self) {
        let _ = self.shutdown(std::net::Shutdown::Write);
    }
    fn peer(&self) -> Peer {
        Peer::Unknown
    }
}

#[cfg(unix)]
impl Stream for UnixStream {
    fn twin(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn limit(&self, t: Option<Duration>) -> io::Result<()> {
        self.set_read_timeout(t)
    }
    fn hang_up(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
    fn finish(&self) {
        let _ = self.shutdown(std::net::Shutdown::Write);
    }

    /// The system's own record of who connected.
    #[cfg(target_os = "linux")]
    fn peer(&self) -> Peer {
        use std::os::fd::AsRawFd;
        // SAFETY: a zeroed ucred is valid, and the call writes at most `len` bytes into it.
        unsafe {
            let mut c: libc::ucred = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            let r = libc::getsockopt(
                self.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut c).cast(),
                &mut len,
            );
            if r == 0 {
                Peer::User(c.uid)
            } else {
                Peer::Unknown
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn peer(&self) -> Peer {
        use std::os::fd::AsRawFd;
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: both pointers are valid for the call.
        if unsafe { libc::getpeereid(self.as_raw_fd(), &mut uid, &mut gid) } == 0 {
            Peer::User(uid)
        } else {
            Peer::Unknown
        }
    }
}

/// Compares without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn greet<S: Stream>(b: &Broker, key: &str, mut s: S, rules: Rules, news: &News) -> io::Result<()> {
    s.limit(Some(Duration::from_secs(10)))?;
    // Byte by byte, so that nothing after the first line is taken.
    let mut hello = Vec::new();
    let mut one = [0u8];
    let start = Instant::now();
    // The limit above is for each byte: slow senders must not hold every connection.
    while start.elapsed() < Duration::from_secs(10)
        && hello.len() < 200
        && s.read(&mut one)? == 1
        && one[0] != b'\n'
    {
        hello.push(one[0]);
    }
    let want = format!("{HELLO}{key}");
    if !same(&hello, want.as_bytes()) {
        return Ok(());
    }
    let protection = protect::judge(s.peer(), b.folders());
    let refused = rules.require_separate_user && protection != "separate_user";
    if refused {
        news(Contact::Refused(protection));
        return Ok(());
    }
    s.limit(None)?;
    s.write_all(WELCOME)?;
    let open = Open::new(b, protection);
    news(Contact::Opened(protection));
    let r = s
        .twin()
        .and_then(|input| serve(b, &Conn { protection }, input, s));
    news(Contact::Ended {
        weakest: open.end(),
    });
    r
}

/// A connection in the broker's list, also when serving it panics.
struct Open<'a>(&'a Broker, u64);

impl<'a> Open<'a> {
    fn new(b: &'a Broker, protection: &'static str) -> Open<'a> {
        let mut all = b.0.open.lock().unwrap_or_else(|e| e.into_inner());
        let n = all.keys().last().map_or(0, |n| n + 1);
        all.insert(n, protection);
        Open(b, n)
    }

    /// Takes it off the list. Returns the weakest protection of the others.
    fn end(self) -> Option<&'static str> {
        let b = self.0;
        drop(self);
        b.protection()
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        let mut all = self.0.0.open.lock().unwrap_or_else(|e| e.into_inner());
        all.remove(&self.1);
    }
}

/// What happened to a connection, with a word of [`protect::PROTECTION`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contact {
    Opened(&'static str),
    Refused(&'static str),
    Ended {
        /// The weakest protection of the connections that are still open, or `None` without one.
        weakest: Option<&'static str>,
    },
}

/// Called for each connection, and when one ends.
pub type News = Arc<dyn Fn(Contact) + Send + Sync>;

fn accept<S: Stream>(
    b: Broker,
    key: String,
    rules: Rules,
    news: News,
    next: impl Fn() -> io::Result<S> + Send + 'static,
) {
    let open = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        loop {
            let Ok(s) = next() else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            if open.fetch_add(1, Ordering::Relaxed) >= MAX_CONNECTIONS {
                open.fetch_sub(1, Ordering::Relaxed);
                s.hang_up();
                continue;
            }
            let (b, key, news, open) = (b.clone(), key.clone(), news.clone(), open.clone());
            std::thread::spawn(move || {
                let end = s.twin();
                let _ = greet(&b, &key, s, rules, &news);
                if let Ok(e) = end {
                    e.hang_up();
                }
                open.fetch_sub(1, Ordering::Relaxed);
            });
        }
    });
}

impl Broker {
    /// Serves one client on this process's standard input and output, until the input ends. That
    /// client started this program, so it runs as the same user and knows the folder.
    pub fn serve_stdio(&self) -> io::Result<()> {
        let c = Conn { protection: "none" };
        serve(self, &c, io::stdin().lock(), io::stdout().lock())
    }

    /// Serves one client on any pair of streams (tests, an app with its own pipe).
    pub fn serve_on(&self, input: impl Read, output: impl Write) -> io::Result<()> {
        let c = Conn {
            protection: "not_checked",
        };
        serve(self, &c, input, output)
    }

    /// The weakest protection of the open connections, or `None` without one.
    pub fn protection(&self) -> Option<&'static str> {
        let all = self.0.open.lock().unwrap_or_else(|e| e.into_inner());
        protect::weakest(all.values().copied())
    }

    /// Listens on the local socket (macOS, Linux). The system says who connects.
    #[cfg(unix)]
    pub fn listen(&self, rules: Rules, news: News) -> io::Result<Ticket> {
        let p = self
            .socket()
            .ok_or(io::Error::from(io::ErrorKind::NotFound))?;
        let _ = std::fs::remove_file(&p);
        let l = UnixListener::bind(&p)?;
        // Anyone may knock; only the key opens.
        crate::session::set_mode(&p, 0o666)?;
        let key = self.state().key.clone();
        accept(self.clone(), key.clone(), rules, news, move || {
            l.accept().map(|x| x.0)
        });
        Ok(Ticket {
            key,
            address: Address::Socket {
                path: p,
                // SAFETY: no arguments, cannot fail.
                user: unsafe { libc::geteuid() },
            },
        })
    }

    /// Listens on 127.0.0.1, for Windows, containers and SSH tunnels. `port` 0: the port of the
    /// last time, or a free one.
    pub fn listen_tcp(&self, port: u16, rules: Rules, news: News) -> io::Result<Ticket> {
        let before = self.state().port.filter(|_| port == 0);
        let l = before
            .and_then(|p| TcpListener::bind((Ipv4Addr::LOCALHOST, p)).ok())
            .map_or_else(|| TcpListener::bind((Ipv4Addr::LOCALHOST, port)), Ok)?;
        let port = l.local_addr()?.port();
        let key = {
            let mut s = self.state();
            s.set_port(port);
            s.save()?;
            s.port_key.clone()
        };
        accept(self.clone(), key.clone(), rules, news, move || {
            l.accept().map(|x| x.0)
        });
        Ok(Ticket {
            key,
            address: Address::Tcp(format!("127.0.0.1:{port}")),
        })
    }
}

/// Connects to a broker and copies standard input and output until one side ends. This is what
/// an MCP client starts; it knows no path to a video.
pub fn relay(t: &Ticket) -> io::Result<()> {
    match &t.address {
        Address::Tcp(a) => relay_on(TcpStream::connect(a.as_str())?, &t.key),
        #[cfg(unix)]
        Address::Socket { path, user } => relay_on(connect_to(path, *user)?, &t.key),
        #[cfg(not(unix))]
        Address::Socket { .. } => Err(io::ErrorKind::Unsupported.into()),
    }
}

/// Connects only when the folder, the socket and the program that listens belong to `user`.
/// Somebody else can make a folder in `/tmp` with the name of one that was deleted, and would
/// get the key.
#[cfg(unix)]
fn connect_to(path: &std::path::Path, user: u32) -> io::Result<UnixStream> {
    use std::os::unix::fs::MetadataExt;
    let user = seen_here(user);
    let stranger = || io::Error::from(io::ErrorKind::InvalidInput);
    let dir = path.parent().ok_or_else(stranger)?.symlink_metadata()?;
    // Nobody else may put a socket into the folder.
    if !dir.is_dir() || dir.uid() != user || dir.mode() & 0o022 != 0 {
        return Err(stranger());
    }
    if path.symlink_metadata()?.uid() != user {
        return Err(stranger());
    }
    let s = UnixStream::connect(path)?;
    // The system's own record of who listens: the files could have been changed since.
    if s.peer() != Peer::User(user) {
        return Err(stranger());
    }
    Ok(s)
}

/// The number that `user` has for this process. A container can count its users in another way
/// (a user namespace); a user who has no number there is shown as "nobody".
#[cfg(unix)]
fn seen_here(user: u32) -> u32 {
    if !cfg!(target_os = "linux") {
        return user;
    }
    let Ok(map) = std::fs::read_to_string("/proc/self/uid_map") else {
        return user;
    };
    let nobody = std::fs::read_to_string("/proc/sys/kernel/overflowuid");
    let nobody = nobody
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(65_534);
    in_map(&map, user).unwrap_or(nobody)
}

#[cfg(unix)]
fn in_map(map: &str, user: u32) -> Option<u32> {
    map.lines().find_map(|l| {
        let mut n = l.split_whitespace().map(|x| x.parse::<u64>().ok());
        let (inside, outside, count) = (n.next()??, n.next()??, n.next()??);
        let at = u64::from(user).checked_sub(outside)?;
        (at < count).then(|| u32::try_from(inside + at).ok())?
    })
}

fn relay_on<S: Stream>(mut s: S, key: &str) -> io::Result<()> {
    s.write_all(format!("{HELLO}{key}\n").as_bytes())?;
    let mut w = vec![0u8; WELCOME.len()];
    s.read_exact(&mut w)
        .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?;
    let mut up = s.twin()?;
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        let mut b = [0u8; 16 << 10];
        while let Ok(n) = input.read(&mut b) {
            if n == 0 || up.write_all(&b[..n]).is_err() {
                break;
            }
        }
        up.finish();
    });
    let mut out = io::stdout().lock();
    let mut b = [0u8; 16 << 10];
    loop {
        let n = s.read(&mut b)?;
        if n == 0 {
            return Ok(());
        }
        out.write_all(&b[..n])?;
        out.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tickets() {
        let k = "0123456789abcdef".repeat(4);
        for a in ["-501@/tmp/footagefix-agent-x/s", "@127.0.0.1:4780"] {
            let s = format!("ffa1-{k}{a}");
            assert_eq!(Ticket::parse(&s).unwrap().to_string(), s);
        }
        assert_eq!(Ticket::parse("ffa1-short@/x"), None);
        assert_eq!(Ticket::parse(&k), None);
        // A socket without the user who must listen there.
        assert_eq!(Ticket::parse(&format!("ffa1-{k}@/tmp/x/s")), None);
    }

    #[cfg(unix)]
    #[test]
    fn users_in_a_container() {
        assert_eq!(in_map("0 0 4294967295\n", 501), Some(501));
        // Rootless: the person is the container's root.
        let map = "         0       1000          1\n         1     100000      65536\n";
        assert_eq!(in_map(map, 1000), Some(0));
        assert_eq!(in_map(map, 1001), None);
    }

    /// The key goes only to the user in the ticket.
    #[cfg(unix)]
    #[test]
    fn a_stranger_gets_no_key() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        // SAFETY: no arguments, cannot fail.
        let me = unsafe { libc::geteuid() };
        let dir = t.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        let mode = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o711);
        let l = UnixListener::bind(dir.join("s")).unwrap();
        l.set_nonblocking(true).unwrap();
        assert!(connect_to(&dir.join("s"), me).is_ok());
        assert!(l.accept().is_ok());
        assert!(connect_to(&dir.join("s"), me + 1).is_err());
        mode(0o777);
        assert!(connect_to(&dir.join("s"), me).is_err());
        mode(0o711);
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(connect_to(&link.join("s"), me).is_err());
        assert!(l.accept().is_err(), "it connected all the same");
    }

    #[test]
    fn long_lines_end_the_connection() {
        let mut r = BufReader::new(&b"abc\ndefgh\nx"[..]);
        assert_eq!(read_line(&mut r, 5).unwrap().unwrap(), b"abc\n");
        assert_eq!(read_line(&mut r, 5).unwrap(), None);
    }
}
