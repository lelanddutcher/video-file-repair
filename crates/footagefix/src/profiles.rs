//! `footagefix profiles export`, `check` and `add`: camera profiles that people post in an issue
//! (`footagefix_core::share`).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use footagefix_core::bank::{self, GeneralBank};
use footagefix_core::share::{self, CameraProfile, UNKNOWN};

use crate::emit_json;

/// Why a command did nothing, in a sentence. (`footagefix_core::Error` words its messages for a
/// recording to repair.)
type Result<T> = std::result::Result<T, String>;

#[derive(clap::Args)]
pub struct ExportArgs {
    /// A healthy MP4 or MOV, straight from the camera. It is only read, never changed.
    clip: PathBuf,
    /// The maker, when the clip does not say it or says it wrong ("Fujifilm").
    #[arg(long)]
    make: Option<String>,
    /// The camera's model ("X-T5").
    #[arg(long)]
    model: Option<String>,
    /// Write the profile to this new file instead of the screen.
    #[arg(short, long)]
    output: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct CheckArgs {
    /// The posted profile: a file with the JSON, or with the text of the whole issue.
    profile: PathBuf,
}

#[derive(clap::Args)]
pub struct AddArgs {
    /// The posted profile: a file with the JSON, or with the text of the whole issue.
    profile: PathBuf,
    /// The maker, when the profile says "unknown" or another name than the bank uses.
    #[arg(long)]
    make: Option<String>,
    /// The camera's model, as the camera writes it.
    #[arg(long)]
    model: Option<String>,
    /// The bank to add it to.
    #[arg(long, default_value = "crates/footagefix-core/profiles/general.json")]
    bank: PathBuf,
    /// Add it although the bank has a profile with the same settings.
    #[arg(long)]
    anyway: bool,
}

/// Prints a refusal; true when all went well.
pub fn report(r: Result<()>, json: bool) -> bool {
    if let Err(e) = &r {
        if json {
            emit_json(&serde_json::json!({ "event": "error", "message": e }));
        } else {
            // A reason can repeat words of a posted text; a terminal must not obey them.
            eprintln!("error: {}", e.replace(|c: char| c.is_control(), "?"));
        }
    }
    r.is_ok()
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

/// A posted text. No more of a file is read than a profile can have.
fn posted(path: &Path) -> Result<String> {
    let mut text = String::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(share::MAX_TEXT as u64 + 1).read_to_string(&mut text))
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(text)
}

fn name(given: &Option<String>, own: &mut String) -> Result<()> {
    if let Some(g) = given {
        *own = share::product_name(g)
            .ok_or_else(|| format!("\"{g}\" does not look like the name of a product"))?
            .to_string();
    }
    Ok(())
}

pub fn export(args: &ExportArgs, json: bool) -> Result<()> {
    let mut p = share::export(&args.clip).map_err(|e| e.message().to_string())?;
    name(&args.make, &mut p.make)?;
    name(&args.model, &mut p.model)?;
    let made = share::to_bank(&p)?;
    let known = share::same_settings(&made, bank::bank());
    let text = p.to_text();
    if let Some(out) = &args.output {
        // Never over a file that is there: it could be the clip.
        std::fs::File::create_new(out)
            .and_then(|mut f| writeln!(f, "{text}"))
            .map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    }
    if json {
        emit_json(&serde_json::json!({
            "event": "result", "profile": p, "known_as": known.map(|k| &k.id),
        }));
        return Ok(());
    }
    if args.output.is_none() {
        println!("{text}");
    }
    eprintln!();
    eprintln!("{}", about(&p));
    if let Some(app) = &p.exported_with {
        eprintln!(
            "note: {app} seems to have written this file. A profile helps only when it comes from a \
             clip straight from the camera."
        );
    }
    if p.make == UNKNOWN || p.model == UNKNOWN {
        eprintln!("note: the clip does not name its camera. Add --make and --model.");
    }
    eprintln!(
        "note: check the lines \"make\" and \"model\". They come from the file: if they say more than the \
         camera's name, change them."
    );
    match known {
        Some(k) => eprintln!(
            "FootageFix already has these settings ({}). There is no need to send them.",
            k.plain()
        ),
        None => eprintln!(
            "Read the profile, then paste it here:\n  {}/issues/new?template=camera-profile.yml",
            env!("CARGO_PKG_REPOSITORY")
        ),
    }
    Ok(())
}

fn about(p: &CameraProfile) -> String {
    let codecs: Vec<&str> = p.tracks.iter().map(|t| t.codec.as_str()).collect();
    format!(
        "{} {}: {} (tracks: {})",
        p.make,
        p.model,
        p.summary,
        codecs.join(", ")
    )
}

pub fn check(args: &CheckArgs, json: bool) -> Result<()> {
    let (p, made) = share::parse(&posted(&args.profile)?)?;
    let known = share::same_settings(&made, bank::bank());
    if json {
        emit_json(&serde_json::json!({
            "event": "result", "make": p.make, "model": p.model, "summary": p.summary,
            "exported_with": p.exported_with, "known_as": known.map(|k| &k.id),
        }));
        return Ok(());
    }
    println!("{}", about(&p));
    println!(
        "  The form is right, and it holds only listed settings. This does not prove who made it."
    );
    if let Some(app) = &p.exported_with {
        println!("  {app} seems to have written the clip: ask for one straight from the camera.");
    }
    match known {
        Some(k) => println!("  The built-in bank has the same settings: {}", k.id),
        None => println!("  These settings are new to the built-in bank."),
    }
    Ok(())
}

pub fn add(args: &AddArgs, json: bool) -> Result<()> {
    let (mut p, _) = share::parse(&posted(&args.profile)?)?;
    name(&args.make, &mut p.make)?;
    name(&args.model, &mut p.model)?;
    if p.make == UNKNOWN || p.model == UNKNOWN {
        return Err("the profile does not name its camera; give --make and --model".into());
    }
    let made = share::to_bank(&p)?;
    let mut all: GeneralBank = serde_json::from_str(&read(&args.bank)?)
        .map_err(|e| format!("{} is not a bank: {e}", args.bank.display()))?;
    if let Some(k) = share::same_settings(&made, &all.profiles).filter(|_| !args.anyway) {
        return Err(format!(
            "the bank has the same settings as {}; use --anyway to add them again",
            k.id
        ));
    }
    let id = bank::merge(&mut all.profiles, made);
    let text = serde_json::to_string_pretty(&all).expect("bank serializes");
    std::fs::write(&args.bank, text + "\n")
        .map_err(|e| format!("cannot write {}: {e}", args.bank.display()))?;
    if json {
        emit_json(&serde_json::json!({
            "event": "result", "added": id, "profiles": all.profiles.len(),
        }));
    } else {
        println!("added {id}; the bank has {} profiles", all.profiles.len());
    }
    Ok(())
}
