//! `footagefix agent`: the person's side (`start`, `names`, `log`, `forget`) and the agent's side
//! (`connect`) of agent mode.
//!
//! Two programs run this code: the command-line tool, and the app's own program, which starts
//! itself again as the server ([`crate::host`]) and is the program that an agent connects with. So
//! there is one server and one way to connect.
//!
//! Standard error can end up in the agent's own log when an MCP client starts the program, so
//! nothing printed there in `connect` or with `--stdio` holds a path.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use serde::{Deserialize, Serialize};

use crate::session::Session;
use crate::{
    Broker, Config, Contact, Level, MAX_ATTEMPTS, Rules, Ticket, audit, host, names_of, protect,
};

/// The ticket, for `connect`.
pub const TICKET_ENV: &str = "FOOTAGEFIX_AGENT_TICKET";
/// The person's command, for the program that replaces it ([`hide_arguments`]).
const START_ENV: &str = "FOOTAGEFIX_AGENT_START";

/// The command line of a program that is something else without `agent`: the app.
#[derive(Parser)]
#[command(name = "footagefix")]
struct Program {
    #[command(subcommand)]
    command: Only,
}

#[derive(Subcommand)]
enum Only {
    /// Let an AI agent repair a folder of videos without seeing names, paths or contents.
    #[command(subcommand)]
    Agent(AgentCommand),
}

/// Runs this program as `<program> agent …` when it was started so. `None`: it was not.
pub fn run_if_asked() -> Option<ExitCode> {
    if std::env::args_os().nth(1)? != "agent" {
        return None;
    }
    let Only::Agent(c) = Program::parse().command;
    Some(run(c))
}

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

#[derive(Args, Default, Serialize, Deserialize)]
pub struct StartArgs {
    /// The folder of broken videos, with its subfolders, or one file. It is only read. Only what
    /// you give at this start takes part.
    #[arg(required = true)]
    pub(crate) input: Vec<PathBuf>,
    /// Where the repaired files go. It must not be inside the input folder.
    #[arg(short, long)]
    pub(crate) out: PathBuf,
    /// A folder of healthy videos from the same cameras. They only lend their settings.
    #[arg(long)]
    pub(crate) healthy: Vec<PathBuf>,
    /// Coarser numbers, fewer attempts, and no camera maker.
    #[arg(long)]
    pub(crate) strict: bool,
    /// Repair attempts allowed for each file. Default: 24, or 8 with --strict.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=MAX_ATTEMPTS as i64))]
    pub(crate) attempts: Option<u32>,
    /// Refuse every connection unless the agent runs as another user who cannot open your
    /// folders (macOS, Linux).
    #[arg(long, conflicts_with_all = ["tcp", "stdio"])]
    pub(crate) require_separate_user: bool,
    /// Listen on 127.0.0.1 and this port, for a container or an SSH tunnel. Without a number:
    /// any free port, the same one each time. Always used on Windows.
    #[arg(long, value_name = "PORT", num_args = 0..=1, default_missing_value = "0")]
    pub(crate) tcp: Option<u16>,
    /// Serve one client on standard input and output instead. The client that starts the
    /// program then knows this command line, and with it your folder.
    #[arg(long, conflicts_with = "tcp")]
    pub(crate) stdio: bool,
    /// Started by the app: see [`host`]. There is no option for it.
    #[arg(skip)]
    pub(crate) app: bool,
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
            Private::Start(a) if a.app => {
                host::serve(&a);
                Ok(())
            }
            Private::Start(a) => start(&a),
            Private::Names(out) => names(&full(out)),
            Private::Log(out) => log(&full(out)),
            Private::Forget(out) => crate::forget(&full(out))
                .map(|left| {
                    println!("The session is deleted. Accepted files are still there.");
                    for p in left {
                        println!("Another program still uses a temporary folder of it: {}", p.display());
                        println!("When that program has ended, run this command again to delete the folder.");
                    }
                })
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
    let mut c = hidden(&exe, &p)?;
    Err(format!("cannot start: {}", c.exec()))
}

/// The command that runs `p` in `exe`, with no folder in its arguments.
fn hidden(exe: &Path, p: &Private) -> Result<std::process::Command, String> {
    let text = serde_json::to_string(p)
        .map_err(|_| "a folder's name is not valid Unicode text. Rename the folder first")?;
    let mut c = std::process::Command::new(exe);
    c.args(["agent", "hidden"]).env(START_ENV, text);
    #[cfg(unix)]
    if matches!(p, Private::Start(_)) {
        let temp = crate::private_temp()
            .map_err(|e| format!("cannot make a private temporary folder: {e}"))?;
        c.env("TMPDIR", temp);
    }
    Ok(c)
}

/// The command with which the app starts the server.
pub(crate) fn start_command(exe: &Path, a: StartArgs) -> Result<std::process::Command, String> {
    hidden(exe, &Private::Start(a))
}

/// Windows does not show arguments to other users, and its temporary folder is the user's own.
#[cfg(not(unix))]
fn hide_arguments(p: Private) -> Result<(), String> {
    p.run()
}

/// Stops the two ways in which a name can get to standard error: a debug listing of the engine,
/// and the text of a crash.
pub fn no_names_on_stderr() -> Result<(), String> {
    if std::env::var_os("FOOTAGEFIX_SETTINGS_DEBUG").is_some() {
        return Err("unset FOOTAGEFIX_SETTINGS_DEBUG first: it prints file names".into());
    }
    std::panic::set_hook(Box::new(|_| {
        eprintln!("FootageFix: one step failed inside the program.");
    }));
    Ok(())
}

/// Opens the session that the person asked for.
pub(crate) fn open(a: &StartArgs) -> Result<Broker, crate::session::OpenError> {
    Broker::open(Config {
        inputs: a.input.clone(),
        healthy: a.healthy.clone(),
        out: a.out.clone(),
        level: if a.strict {
            Level::Strict
        } else {
            Level::Standard
        },
        attempts: a.attempts,
        same_inputs: a.app,
    })
    .inspect_err(|_| {
        // The folder that `hidden` made for this run, when nothing used it. (This never deletes a
        // folder that holds something.)
        #[cfg(unix)]
        let _ = std::fs::remove_dir(std::env::temp_dir());
    })
}

fn start(a: &StartArgs) -> Result<(), String> {
    if a.require_separate_user && cfg!(windows) {
        return Err("--require-separate-user works only on macOS and Linux".into());
    }
    no_names_on_stderr()?;
    let broker = open(a).map_err(|e| {
        if a.stdio {
            "agent mode cannot start on these folders. Run it without --stdio to see why".into()
        } else {
            e.to_string()
        }
    })?;
    #[cfg(unix)]
    {
        let (b, say) = (broker.clone(), !a.stdio);
        let end = move || {
            if say {
                // The terminal can be gone.
                let _ = writeln!(
                    std::io::stdout(),
                    "Stopping. Press Ctrl-C again to stop at once."
                );
            }
            b.finish(host::STOP);
            // A result that is being saved is saved first; nothing starts after it.
            std::mem::forget(b.state());
        };
        crate::signals::before_the_end(end).map_err(|e| format!("cannot start: {e}"))?;
    }
    if a.stdio {
        eprintln!("FootageFix agent mode: {}", protect::sentence("none"));
        let r = broker.serve_stdio();
        broker.finish(host::STOP);
        return r.map_err(|_| "the connection or the log failed".into());
    }
    let rules = Rules {
        require_separate_user: a.require_separate_user,
    };
    let news: crate::News = Arc::new(|c| {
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
    let ticket = listen(&broker, a, rules, news).map_err(|e| {
        broker.finish(host::STOP);
        format!("cannot listen for the agent: {e}")
    })?;
    print_start(&broker, a, &ticket);
    broker.on_audit(Box::new(show));
    loop {
        std::thread::park();
    }
}

#[cfg(unix)]
pub(crate) fn listen(
    b: &Broker,
    a: &StartArgs,
    rules: Rules,
    news: crate::News,
) -> std::io::Result<Ticket> {
    match a.tcp {
        Some(port) => b.listen_tcp(port, rules, news),
        None => b.listen(rules, news),
    }
}

#[cfg(not(unix))]
pub(crate) fn listen(
    b: &Broker,
    a: &StartArgs,
    rules: Rules,
    news: crate::News,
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
    println!("Connect Claude Code, with no other tools:");
    for l in claude_code(ticket, &this_program()) {
        println!("  {l}");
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

/// What an MCP client starts to reach this server. The command-line tool is on the `PATH` under
/// its name; the app's program is not, so it is named in full.
pub fn this_program() -> String {
    match std::env::current_exe() {
        Ok(p) if p.file_stem().is_none_or(|n| n != "footagefix") => p.display().to_string(),
        _ => "footagefix".into(),
    }
}

/// `s` in JSON, in ASCII: Windows PowerShell 5 writes the file in ASCII, and a program's folder
/// can have any name.
fn ascii_json(s: &str) -> String {
    let mut out = String::new();
    for c in serde_json::Value::from(s).to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            for u in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

/// The lines that connect Claude Code with no other tools. `program` is what it starts: this tool,
/// or the app's own program with its full path.
///
/// `--restricted` leaves out the person's own instructions, hooks and settings, which can name
/// folders. The folder is a neutral one: Claude Code tells the model where it runs, and a
/// folder in the person's home shows the account's name. scripts/agent-recipe-test.py runs
/// these lines as they are.
pub fn claude_code(ticket: &Ticket, program: &str) -> Vec<String> {
    let program = ascii_json(program);
    let server = format!(
        r#"{{"mcpServers":{{"footagefix":{{"command":{program},"args":["agent","connect"]}}}}}}"#
    );
    if cfg!(windows) {
        // PowerShell. Version 5 drops an empty argument and the quotes inside one, so the
        // tools are turned off with `--tools=` and the server is named in a file.
        vec![
            format!("$env:{TICKET_ENV} = {}", quoted(&ticket.to_string())),
            format!("{} | Set-Content -Encoding ascii $env:TEMP\\footagefix-mcp.json", quoted(&server)),
            "cd $env:PUBLIC".into(),
            "claude --restricted --tools= --strict-mcp-config --allowedTools mcp__footagefix --mcp-config $env:TEMP\\footagefix-mcp.json".into(),
        ]
    } else {
        vec![
            format!("export {TICKET_ENV}={}", quoted(&ticket.to_string())),
            "cd \"$(mktemp -d)\"".into(),
            "claude --restricted --tools \"\" --strict-mcp-config --allowedTools \"mcp__footagefix\" --mcp-config \\".into(),
            format!("  {}", quoted(&server)),
        ]
    }
}

/// The settings of any other MCP client.
pub fn other_client(ticket: &Ticket, program: &str) -> String {
    let v = serde_json::json!({ "mcpServers": { "footagefix": {
        "command": program, "args": ["agent", "connect"],
        "env": { TICKET_ENV: ticket.to_string() }
    }}});
    serde_json::to_string_pretty(&v).unwrap_or_default()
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
            "set {TICKET_ENV} to the ticket that FootageFix gave you"
        ))?;
    let t = Ticket::parse(&t).ok_or("this is not a ticket from FootageFix")?;
    crate::relay(&t).map_err(|e| {
        match e.kind() {
            std::io::ErrorKind::PermissionDenied => {
                "FootageFix refused the connection: an old ticket, or no separate user"
            }
            std::io::ErrorKind::InvalidInput => {
                "another user listens at the address in this ticket, so it was not used. Start \
                 agent mode again and take the new ticket"
            }
            _ => "cannot reach FootageFix. Is agent mode on?",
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
    let watched = Session::is_watched(out);
    let mut s = load(out)?;
    s.look_again(watched);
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

    /// A program in a folder with a quote and a letter outside ASCII is still the same program.
    #[test]
    fn the_commands_name_any_program() {
        let t = Ticket::parse(&format!("ffa1-{}-501@/tmp/x/s", "0".repeat(64))).unwrap();
        let p = "/Users/zoë o'hara/Foot\"age 😀/app";
        let all = claude_code(&t, p).join("\n");
        assert!(all.is_ascii(), "{all}");
        let quote = if cfg!(windows) { "''" } else { "'\\''" };
        let from = all.find("'{\"mcp").unwrap() + 1;
        let json = &all[from..from + all[from..].find("}}}").unwrap() + 3];
        let v: serde_json::Value = serde_json::from_str(&json.replace(quote, "'")).unwrap();
        assert_eq!(v["mcpServers"]["footagefix"]["command"], p);
        let v: serde_json::Value = serde_json::from_str(&other_client(&t, p)).unwrap();
        assert_eq!(v["mcpServers"]["footagefix"]["command"], p);
        assert_eq!(
            v["mcpServers"]["footagefix"]["env"][TICKET_ENV],
            t.to_string()
        );
    }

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
