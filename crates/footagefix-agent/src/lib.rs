//! Agent mode: an AI agent repairs a folder of videos and never sees a name, a path, a date, a
//! picture, a sound or a byte of them.
//!
//! The design and the threat model are in `docs/design/agent-privacy.md`. In short:
//!
//! - [`wire`] is the only way to build an answer. Its leaves are listed words, rounded whole
//!   numbers, yes/no and random ids. There is no leaf for text made at run time.
//! - [`precision`] rounds the numbers, coarser at [`Level::Strict`].
//! - [`facts`] turns the engine's diagnosis into such an answer; `attempt` does it for a repair.
//! - [`Broker`] holds the real paths and does the work. It answers over the Model Context
//!   Protocol, on standard input and output or on a local socket.
//!
//! [`cli`] is `footagefix agent …`, for the command-line tool and for the app's program. The app
//! runs the broker in a process of its own, with [`host`]. Another program uses it like this:
//!
//! ```no_run
//! # use footagefix_agent::{Broker, Config, Level, Rules};
//! let broker = Broker::open(Config {
//!     inputs: vec!["/films/broken".into()],
//!     healthy: vec![],
//!     out: "/films/repaired".into(),
//!     level: Level::Standard,
//!     attempts: None,
//!     same_inputs: true,
//! })?;
//! broker.on_audit(Box::new(|entry| { /* show it to the person */ }));
//! let ticket = broker.listen_tcp(0, Rules::default(), std::sync::Arc::new(|contact| {}))?;
//! // Show `ticket` and `broker.names()` to the person.
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod attempt;
pub mod audit;
mod broker;
pub mod cli;
pub mod facts;
pub mod host;
mod links;
mod mcp;
mod places;
pub mod precision;
pub mod protect;
mod quality;
pub mod schema;
pub mod session;
#[cfg(unix)]
mod signals;
mod tools;
mod transport;
pub mod vocab;
pub mod wire;

pub use broker::{Broker, Config, MAX_ATTEMPTS, Named, names_of};
pub use links::BASE_ENV;
#[cfg(unix)]
pub use links::private_temp;
pub use precision::Level;
pub use tools::{Counts, Place, counts};
pub use transport::{Address, Contact, News, Rules, Ticket, relay};

/// Deletes a session: the names, the log, the results that were not accepted. Accepted files
/// stay. Refuses while a broker runs on it: that broker would go on without a log.
///
/// Returns the temporary folders of the session that another program still uses. They stay, and
/// the session's folder stays with a note of them: the next `forget` or start deletes them.
pub fn forget(out: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    let folder = session::Session::folder_in(out);
    if folder.is_symlink() {
        return Err(std::io::Error::other("the session folder is a link"));
    }
    let lock = broker::lock(&folder.join("lock")).map_err(|e| match e {
        session::OpenError::Io(_, e) => e,
        e => std::io::Error::other(format!("{e}. Stop it first")),
    })?;
    #[cfg(unix)]
    {
        let left = links::clean_up(&folder);
        if !left.is_empty() {
            for e in std::fs::read_dir(&folder)?.flatten() {
                if e.file_name() == "lock" {
                    continue;
                }
                if e.file_type()?.is_dir() {
                    std::fs::remove_dir_all(e.path())?;
                } else {
                    std::fs::remove_file(e.path())?;
                }
            }
            links::write_left(&folder, &left)?;
            return Ok(left.iter().flat_map(links::Left::folders).collect());
        }
    }
    // Windows does not delete an open file.
    #[cfg(windows)]
    drop(lock);
    std::fs::remove_dir_all(folder)?;
    #[cfg(not(windows))]
    drop(lock);
    Ok(Vec::new())
}
