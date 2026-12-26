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

/// Where a relay connects, and the key: `ffa1-<key>@<socket path or 127.0.0.1:port>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    key: String,
    pub address: Address,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    Socket(PathBuf),
    /// `host:port`.
    Tcp(String),
}

impl Ticket {
    pub fn parse(s: &str) -> Option<Ticket> {
        let (key, address) = s.trim().strip_prefix("ffa1-")?.split_once('@')?;
        let ok = key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit());
        ok.then(|| Ticket {
            key: key.into(),
            address: if address.starts_with('/') {
                Address::Socket(address.into())
            } else {
                Address::Tcp(address.into())
            },
        })
    }
}

impl std::fmt::Display for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ffa1-{}@", self.key)?;
        match &self.address {
            Address::Socket(p) => write!(f, "{}", p.display()),
            Address::Tcp(a) => f.write_str(a),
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
    news(protection, refused);
    if refused {
        return Ok(());
    }
    s.limit(None)?;
    s.write_all(WELCOME)?;
    serve(b, &Conn { protection }, s.twin()?, s)
}

/// Called for each connection: its protection, and whether it was refused.
pub type News = Arc<dyn Fn(&'static str, bool) + Send + Sync>;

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
            address: Address::Socket(p),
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
        Address::Socket(p) => relay_on(UnixStream::connect(p)?, &t.key),
        #[cfg(not(unix))]
        Address::Socket(_) => Err(io::ErrorKind::Unsupported.into()),
    }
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
        for a in ["/tmp/footagefix-agent-x/s", "127.0.0.1:4780"] {
            let s = format!("ffa1-{k}@{a}");
            assert_eq!(Ticket::parse(&s).unwrap().to_string(), s);
        }
        assert_eq!(Ticket::parse("ffa1-short@/x"), None);
        assert_eq!(Ticket::parse(&k), None);
    }

    #[test]
    fn long_lines_end_the_connection() {
        let mut r = BufReader::new(&b"abc\ndefgh\nx"[..]);
        assert_eq!(read_line(&mut r, 5).unwrap().unwrap(), b"abc\n");
        assert_eq!(read_line(&mut r, 5).unwrap(), None);
    }
}
