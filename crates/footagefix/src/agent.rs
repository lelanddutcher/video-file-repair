//! `footagefix agent`: the person's side (`start`, `names`, `log`, `forget`) and the agent's side
//! (`connect`) of agent mode. The work is in the `footagefix-agent` crate.
//!
//! Standard error can end up in the agent's own log when an MCP client starts the program, so
//! nothing printed there in `connect` or with `--stdio` holds a path.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Subcommand};
use footagefix_agent::{
    Broker, Config, Contact, Level, MAX_ATTEMPTS, Rules, Ticket, audit, names_of, protect,
    session::Session,
};
use serde::{Deserialize, Serialize};

/// The ticket, for `connect`.
const TICKET_ENV: &str = "FOOTAGEFIX_AGENT_TICKET";
/// The person's command, for the program that replaces it ([`hide_arguments`]).
const START_ENV: &str = "FOOTAGEFIX_AGENT_START";

#[derive(Subcommand)]
pub enum AgentCommand {
    /// For you: open a folder for an agent. Keep it running while the agent works.
    Start(StartArgs),
    /// Used by the commands for you: the same, without your folders in the process list.
    #[command(hide = true)]
    Hidden,
    /// For the agent's program (the MCP client): connect to a running `start`. Takes the ticket
    /// that `start` printed from FOOTAGEFIX_AGENT_TICKET.
    Connect {
        /// The ticket. The variable is better: other users can see arguments.
        ticket: Option<String>,
    },
    /// For you: which id is which file.
    Names {
        /// The folder given to `start --out`.
        out: PathBuf,
    },
    /// For you: everything that was sent to the agent and received from it.
    Log {
        /// The folder given to `start --out`.
        out: PathBuf,
    },
    /// For you: delete the ids, the log and the results that were not accepted. Accepted
    /// files stay.
    Forget {
        /// The folder given to `start --out`.
        out: PathBuf,
    },
}

#[derive(Args, Serialize, Deserialize)]
pub struct StartArgs {
    /// The folder of broken videos, with its subfolders, or one file. It is only read. Only what
    /// you give at this start takes part.
    #[arg(required = true)]
    input: Vec<PathBuf>,
    /// Where the repaired files go. It must not be inside the input folder.
    #[arg(short, long)]
    out: PathBuf,
    /// A folder of healthy videos from the same cameras. They only lend their settings.
    #[arg(long)]
    healthy: Vec<PathBuf>,
    /// Coarser numbers, fewer attempts, and no camera maker.
    #[arg(long)]
    strict: bool,
    /// Repair attempts allowed for each file. Default: 24, or 8 with --strict.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=MAX_ATTEMPTS as i64))]
    attempts: Option<u32>,
    /// Refuse every connection unless the agent runs as another user who cannot open your
    /// folders (macOS, Linux).
    #[arg(long, conflicts_with_all = ["tcp", "stdio"])]
    require_separate_user: bool,
    /// Listen on 127.0.0.1 and this port, for a container or an SSH tunnel. Without a number:
    /// any free port, the same one each time. Always used on Windows.
    #[arg(long, value_name = "PORT", num_args = 0..=1, default_missing_value = "0")]
    tcp: Option<u16>,
    /// Serve one client on standard input and output instead. The client that starts the
    /// program then knows this command line, and with it your folder.
    #[arg(long, conflicts_with = "tcp")]
    stdio: bool,
}

/// A command with folders in it.
#[derive(Serialize, Deserialize)]
enum Private {
    Start(StartArgs),
    Names(PathBuf),
    Log(PathBuf),
    Forget(PathBuf),
}

impl Private {
    fn run(self) -> Result<(), String> {
        // `.` is a good way to name the folder: it says nothing in the process list.
        let full = |p: PathBuf| std::path::absolute(&p).unwrap_or(p);
        match self {
            Private::Start(a) => start(&a),
            Private::Names(out) => names(&full(out)),
            Private::Log(out) => log(&full(out)),
            Private::Forget(out) => footagefix_agent::forget(&full(out))
                .map(|()| println!("The session is deleted. Accepted files are still there."))
                .map_err(|e| format!("cannot delete the session: {e}")),
        }
    }
}

pub fn run(c: AgentCommand) -> ExitCode {
    let r = match c {
        AgentCommand::Start(a) => hide_arguments(Private::Start(a)),
        AgentCommand::Names { out } => hide_arguments(Private::Names(out)),
        AgentCommand::Log { out } => hide_arguments(Private::Log(out)),
        AgentCommand::Forget { out } => hide_arguments(Private::Forget(out)),
        AgentCommand::Hidden => match std::env::var(START_ENV)
            .ok()
            .and_then(|s| serde_json::from_str::<Private>(&s).ok())
        {
            Some(p) => p.run(),
            None => Err("use `footagefix agent start`".into()),
        },
        AgentCommand::Connect { ticket } => connect(ticket),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(m) => {
            eprintln!("error: {m}");
            ExitCode::FAILURE
        }
    }
}

/// Every user can see every process's arguments on macOS and Linux. This replaces the program
/// by itself, with the folders in its environment, which only this user can read. `start` also
/// gets a private folder for scratch files, which hold real sound and pictures.
#[cfg(unix)]
fn hide_arguments(p: Private) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| format!("cannot start: {e}"))?;
    let text = serde_json::to_string(&p)
        .map_err(|_| "a folder's name is not valid Unicode text. Rename the folder first")?;
    let mut c = std::process::Command::new(exe);
    c.args(["agent", "hidden"]).env(START_ENV, text);
    if matches!(p, Private::Start(_)) {
        let temp = footagefix_agent::private_temp()
            .map_err(|e| format!("cannot make a private temporary folder: {e}"))?;
        c.env("TMPDIR", temp);
    }
    Err(format!("cannot start: {}", c.exec()))
}

/// Windows does not show arguments to other users, and its temporary folder is the user's own.
#[cfg(not(unix))]
fn hide_arguments(p: Private) -> Result<(), String> {
    p.run()
}

fn start(a: &StartArgs) -> Result<(), String> {
    if a.require_separate_user && cfg!(windows) {
        return Err("--require-separate-user works only on macOS and Linux".into());
    }
    crate::private::no_names_on_stderr()?;
    let broker = Broker::open(Config {
        inputs: a.input.clone(),
        healthy: a.healthy.clone(),
        out: a.out.clone(),
        level: if a.strict {
            Level::Strict
        } else {
            Level::Standard
        },
        attempts: a.attempts,
    })
    .map_err(|e| {
        // The folder that `hide_arguments` made for this run, when nothing used it. (This never
        // deletes a folder that holds something.)
        #[cfg(unix)]
        let _ = std::fs::remove_dir(std::env::temp_dir());
        if a.stdio {
            "agent mode cannot start on these folders. Run it without --stdio to see why".into()
        } else {
            e.to_string()
        }
    })?;
    if a.stdio {
        eprintln!("FootageFix agent mode: {}", protect::sentence("none"));
        let r = broker.serve_stdio();
        broker.close();
        return r.map_err(|_| "the connection or the log failed".into());
    }
    let rules = Rules {
        require_separate_user: a.require_separate_user,
    };
    let news: footagefix_agent::News = Arc::new(|c| {
        println!();
        let (what, protection) = match c {
            Contact::Refused(p) => ("Refused a connection:", Some(p)),
            Contact::Opened(p) => ("An agent connected.", Some(p)),
            Contact::Ended { weakest: None } => {
                ("An agent disconnected. No agent is connected now.", None)
            }
            Contact::Ended { weakest } => (
                "An agent disconnected. For the others that are still connected:",
                weakest,
            ),
        };
        println!("{what}");
        if let Some(p) = protection {
            println!("  {}", protect::sentence(p));
        }
    });
    let ticket =
        listen(&broker, a, rules, news).map_err(|e| format!("cannot listen for the agent: {e}"))?;
    print_start(&broker, a, &ticket);
    broker.on_audit(Box::new(show));
    loop {
        std::thread::park();
    }
}

#[cfg(unix)]
fn listen(
    b: &Broker,
    a: &StartArgs,
    rules: Rules,
    news: footagefix_agent::News,
) -> std::io::Result<Ticket> {
    match a.tcp {
        Some(port) => b.listen_tcp(port, rules, news),
        None => b.listen(rules, news),
    }
}

#[cfg(not(unix))]
fn listen(
    b: &Broker,
    a: &StartArgs,
    rules: Rules,
    news: footagefix_agent::News,
) -> std::io::Result<Ticket> {
    b.listen_tcp(a.tcp.unwrap_or(0), rules, news)
}

fn print_start(b: &Broker, a: &StartArgs, ticket: &Ticket) {
    // Complete, because the next commands are typed in another window.
    let out = std::path::absolute(&a.out).unwrap_or_else(|_| a.out.clone());
    println!("FootageFix agent mode is running. Stop it with Ctrl-C; start it again to go on.");
    println!();
    println!("Protection");
    println!("  These tools never send a name, a path, a date, a picture or a sound.");
    println!("  They cannot stop an agent that can open your files itself.");
    println!(
        "  Other users on this computer {} enter your folders.",
        if cfg!(windows) {
            "may be able to (not checked)"
        } else if b.folders_closed() {
            "cannot"
        } else {
            "CAN"
        }
    );
    println!("  What is in force is shown here when an agent connects.");
    println!();
    const SERVER: &str =
        r#"'{"mcpServers":{"footagefix":{"command":"footagefix","args":["agent","connect"]}}}'"#;
    // `--restricted` leaves out the person's own instructions, hooks and settings, which can name
    // folders. The folder is a neutral one: Claude Code tells the model where it runs, and a
    // folder in the person's home shows the account's name. scripts/agent-recipe-test.py runs
    // these lines as they are.
    println!("Connect Claude Code, with no other tools:");
    if cfg!(windows) {
        // PowerShell. Version 5 drops an empty argument and the quotes inside one, so the
        // tools are turned off with `--tools=` and the server is named in a file.
        println!("  $env:{TICKET_ENV} = {}", quoted(&ticket.to_string()));
        println!("  {SERVER} | Set-Content -Encoding ascii $env:TEMP\\footagefix-mcp.json");
        println!("  cd $env:PUBLIC");
        println!(
            "  claude --restricted --tools= --strict-mcp-config --allowedTools mcp__footagefix --mcp-config $env:TEMP\\footagefix-mcp.json"
        );
    } else {
        println!("  export {TICKET_ENV}={}", quoted(&ticket.to_string()));
        println!("  cd \"$(mktemp -d)\"");
        println!(
            "  claude --restricted --tools \"\" --strict-mcp-config --allowedTools \"mcp__footagefix\" --mcp-config \\"
        );
        println!("    {SERVER}");
    }
    println!("  In Claude Code, do not type a command with ! and do not name your files.");
    println!("  Other set-ups: docs/user/agent.md");
    println!();
    println!("For you, in another window:");
    match out.to_str().filter(|s| !s.contains(char::is_control)) {
        Some(s) => println!("  cd {}", quoted(s)),
        None => println!("  cd (the output folder)"),
    }
    println!("  footagefix agent names .    which id is which file");
    println!("  footagefix agent log .      everything the agent was sent");
    let _ = std::io::stdout().flush();
}

/// Text that the shell takes as it is.
fn quoted(s: &str) -> String {
    if cfg!(windows) {
        for_powershell(s)
    } else {
        for_shell(s)
    }
}

/// bash, zsh and other shells of macOS and Linux.
fn for_shell(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// PowerShell also ends a text at a typographic quote. Each is written twice.
fn for_powershell(s: &str) -> String {
    let mut t = String::from("'");
    for c in s.chars() {
        t.push(c);
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            t.push(c);
        }
    }
    t.push('\'');
    t
}

/// One line for each request, on the person's screen.
fn show(e: &audit::Entry) {
    if e.to_agent {
        return;
    }
    let v: serde_json::Value = serde_json::from_str(&e.text).unwrap_or_default();
    if v["method"] == "tools/call" {
        let args = &v["params"]["arguments"];
        let args = if args.is_null() {
            String::new()
        } else {
            args.to_string()
        };
        println!(
            "{}  {} {}",
            e.time,
            clean(&v["params"]["name"].to_string()),
            clean(&args)
        );
    }
}

/// An agent chooses this text: nothing in it may control the terminal or change its order.
fn clean(s: &str) -> String {
    let mut t: String = s
        .chars()
        .filter(|c| c.is_ascii() && !c.is_control())
        .take(300)
        .collect();
    if s.chars().count() > 300 {
        t.push('…');
    }
    t
}

fn connect(ticket: Option<String>) -> Result<(), String> {
    let t = ticket
        .or_else(|| std::env::var(TICKET_ENV).ok())
        .ok_or(format!(
            "set {TICKET_ENV} to the ticket that `footagefix agent start` printed"
        ))?;
    let t = Ticket::parse(&t).ok_or("this is not a ticket from `footagefix agent start`")?;
    footagefix_agent::relay(&t).map_err(|e| {
        match e.kind() {
            std::io::ErrorKind::PermissionDenied => {
                "FootageFix refused the connection: an old ticket, or no separate user"
            }
            std::io::ErrorKind::InvalidInput => {
                "another user listens at the address in this ticket, so it was not used. Start \
                 `footagefix agent start` again and take the new ticket"
            }
            _ => "cannot reach FootageFix. Is `footagefix agent start` running?",
        }
        .into()
    })
}

/// A path for the terminal. A name from somebody else's card can hold control characters.
fn plain(p: &Path) -> String {
    let p = p.display().to_string();
    p.replace(char::is_control, "\u{fffd}")
}

fn load(out: &Path) -> Result<Session, String> {
    Session::load(out).map_err(|e| e.to_string())
}

fn names(out: &Path) -> Result<(), String> {
    let mut s = load(out)?;
    s.look_again();
    let list = names_of(&s);
    let mut o = std::io::stdout().lock();
    let mut gone = false;
    for n in &list {
        if n.gone && !gone {
            gone = true;
            let _ = writeln!(
                o,
                "\nNo longer in the folders of the last start: removed, changed, on another card, or not \
                 readable now (is the drive connected?)"
            );
        }
        let state = match (&n.output, n.rejected, n.clip_only) {
            _ if n.unchecked => match &n.output {
                Some(p) => format!("not checked; its result at the last use: {}", plain(p)),
                None => "not checked".into(),
            },
            (Some(p), _, _) if n.gone => format!("the earlier file was repaired: {}", plain(p)),
            (Some(p), _, _) => format!("repaired: {}", plain(p)),
            (_, true, _) => "closed without a result".into(),
            (_, _, true) => "healthy clip".into(),
            _ if n.gone => "no result".into(),
            _ => "open".into(),
        };
        let id = if n.new {
            "new, no id yet"
        } else {
            n.id.as_str()
        };
        if writeln!(o, "{id}  {}\n              {state}", plain(&n.path)).is_err() {
            break;
        }
    }
    if list.iter().any(|n| n.unchecked) {
        let _ = writeln!(
            o,
            "\nNot checked: this command does not open a network drive or a whole system drive that only \
             the saved session names. `footagefix agent start` with the same folders looks at them."
        );
    }
    if std::io::stdout().is_terminal() {
        println!("Do not paste this list to the agent.");
    }
    Ok(())
}

fn log(out: &Path) -> Result<(), String> {
    let list = audit::Audit::read(&Session::folder_in(out))
        .map_err(|e| format!("cannot read the log: {e}"))?;
    let mut o = std::io::stdout().lock();
    for e in list {
        if e.damaged {
            let _ = writeln!(o, "{}  this line of the log is damaged", e.n);
            continue;
        }
        let way = if e.to_agent {
            "sent to the agent"
        } else {
            "from the agent"
        };
        let text: String = e
            .text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if writeln!(
            o,
            "{}  {}  {way} (connection {})\n  {text}",
            e.n, e.time, e.connection
        )
        .is_err()
        {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_takes_quoted_text_as_it_is() {
        assert_eq!(for_powershell("a'b\u{2019}c"), "'a''b\u{2019}\u{2019}c'");
        #[cfg(unix)]
        for shell in ["bash", "zsh", "sh"] {
            let odd = "a'b; touch X; ' $(x) `x` \\ \"q\" ! \u{2019}";
            let line = format!("printf %s {}", for_shell(odd));
            // zsh is not on every computer.
            if let Ok(o) = std::process::Command::new(shell)
                .args(["-c", &line])
                .output()
            {
                assert_eq!(String::from_utf8_lossy(&o.stdout), odd, "{shell}");
            }
        }
        #[cfg(windows)]
        for shell in ["pwsh", "powershell"] {
            let line = format!(
                "[Text.Encoding]::UTF8.GetBytes({}) -join ','",
                for_powershell("a'b $x")
            );
            let o = std::process::Command::new(shell)
                .args(["-NoProfile", "-Command", &line])
                .output();
            if let Ok(o) = o {
                let t = String::from_utf8_lossy(&o.stdout).trim().to_string();
                assert_eq!(t, "97,39,98,32,36,120", "{shell}");
            }
        }
    }
}
