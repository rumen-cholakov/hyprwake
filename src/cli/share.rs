//! `export`, `import`, `send`, `key`: sessions that go to another machine.

use super::{fail, home, session_name};
use hyprwake::config::Config;
use hyprwake::logging::log;
use hyprwake::session::{check_name, load_session, save_session, session_exists, SessionError};
use hyprwake::share::{self, Export, Moves, ShareError};
use hyprwake::text::{ago, count};
use hyprwake::{history, storage};
use std::fs::File;
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

#[derive(clap::Args)]
pub struct ExportArgs {
    /// The session to export
    name: String,
    /// Where to write it: a file, `-` for standard output (the default), or a
    /// synced folder, in which this machine has a file of its own
    #[arg(short, long, value_name = "FILE|DIR|-")]
    output: Option<PathBuf>,
    /// The public key of who may open it, as `hyprwake key` prints it there;
    /// repeat for more. Without it, only your own key opens it
    #[arg(long, value_name = "PUBLIC KEY")]
    to: Vec<String>,
    /// Do not encrypt it: write JSON that anyone can read
    #[arg(long, conflicts_with = "to")]
    plain: bool,
}

#[derive(clap::Args)]
pub struct ImportArgs {
    /// A file, `-` for standard input, or a synced folder, from which the
    /// newest session of another machine is taken
    #[arg(value_name = "FILE|DIR|-")]
    from: PathBuf,
    /// Store it under this name
    #[arg(long = "as", value_name = "NAME")]
    name: Option<String>,
    /// Store it without showing its commands and asking
    #[arg(short, long)]
    yes: bool,
    /// Replace a session of the same name
    #[arg(short, long)]
    force: bool,
}

#[derive(clap::Args)]
pub struct SendArgs {
    /// The machine, as ssh knows it
    host: String,
    /// The session (default: the configured default session)
    name: Option<String>,
}

pub fn key() -> ExitCode {
    let path = share::key_path();
    match share::own_key(&path) {
        Ok((public, new)) => {
            if new {
                eprintln!("Made a key: {}. Keep it to yourself.", path.display());
            }
            println!("{public}");
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

/// A stored session with what the other machine has to know about this one.
fn exported(name: &str, config: &Config, dir: &Path) -> Result<Export, ShareError> {
    Ok(Export {
        session: load_session(name, dir)?,
        host: Some(share::host(&config.share)?),
        home: Some(home().display().to_string()),
        exported_at: chrono::Utc::now(),
    })
}

pub fn export(args: ExportArgs, config: &Config, dir: &Path) -> ExitCode {
    match write_export(&args, config, dir) {
        Ok(Some(done)) => {
            println!("{done}");
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(e) => fail(e),
    }
}

/// What to say about it, unless the export itself is on standard output.
fn write_export(
    args: &ExportArgs,
    config: &Config,
    dir: &Path,
) -> Result<Option<String>, ShareError> {
    let export = exported(&args.name, config, dir)?;
    let output = match &args.output {
        Some(folder) if folder.is_dir() => {
            let host = export.host.as_deref().unwrap_or_default();
            Some(share::file_in(folder, host, &args.name))
        }
        Some(file) if file.as_os_str() != "-" => Some(file.clone()),
        _ => None,
    };
    let json = export.to_json().map_err(std::io::Error::from)?;
    let (bytes, opened_by) = if args.plain {
        ((json + "\n").into_bytes(), "anyone".to_string())
    } else {
        let mut opened_by = "whoever has the key it was encrypted to".to_string();
        let mut to = args
            .to
            .iter()
            .map(|key| share::recipient(key))
            .collect::<Result<Vec<_>, _>>()?;
        if to.is_empty() {
            let path = share::key_path();
            let (own, new) = share::own_key(&path)?;
            if new {
                eprintln!("Made a key: {}. Keep it to yourself.", path.display());
            }
            opened_by = format!("your own key, {}", path.display());
            to.push(own);
        }
        let armored = output.is_none() && std::io::stdout().is_terminal();
        (share::seal(json.as_bytes(), &to, armored)?, opened_by)
    };
    let Some(path) = output else {
        let mut out = std::io::stdout().lock();
        out.write_all(&bytes)?;
        out.flush()?;
        return Ok(None);
    };
    let failed = |e| ShareError::Other(format!("{}: {e}", path.display()));
    if path.exists() && !path.is_file() {
        // A pipe or a device is written to, not replaced, and may be standard
        // output by another name.
        std::fs::write(&path, &bytes).map_err(failed)?;
        return Ok(None);
    }
    storage::replace(&path, &bytes).map_err(failed)?;
    Ok(Some(format!(
        "Wrote {}. It can be opened by {opened_by}.",
        path.display()
    )))
}

pub fn import(args: ImportArgs, config: &Config, dir: &Path) -> ExitCode {
    let export = match read_export(&args.from, config) {
        Ok(export) => export,
        Err(e) if args.from.as_os_str() == "-" => return fail(e),
        Err(e) => return fail(format!("{}: {e}", args.from.display())),
    };
    match store(export, &args, config, dir) {
        Ok(code) => code,
        Err(e) => fail(e),
    }
}

fn read_export(from: &Path, config: &Config) -> Result<Export, ShareError> {
    let key = share::key_path();
    if from.as_os_str() == "-" {
        share::read(&share::read_all(std::io::stdin().lock())?, &key)
    } else if from.is_dir() {
        newest_in(from, config, &key)
    } else {
        share::read(&share::read_all(File::open(from)?)?, &key)
    }
}

/// Show what a synced folder has, and take the newest from another machine.
fn newest_in(folder: &Path, config: &Config, key: &Path) -> Result<Export, ShareError> {
    let here = share::host(&config.share)?;
    let found = share::folder(folder, key)?;
    let mut newest = None;
    for file in found {
        let name = file.path.file_name().unwrap_or_default().to_string_lossy();
        let name = share::printable(&name);
        match file.export {
            Err(e) => println!("  {name}: {e}"),
            Ok(export) => {
                let own = export.host.as_deref() == Some(&here);
                let taken = !own && newest.is_none();
                println!(
                    "  {name}: {}, exported {}{}",
                    count(export.session.clients.len(), "window"),
                    ago(export.exported_at),
                    match (own, taken) {
                        (true, _) => ", by this machine",
                        (_, true) => ", the newest from another machine",
                        _ => "",
                    }
                );
                if taken {
                    newest = Some(export);
                }
            }
        }
    }
    newest.ok_or_else(|| {
        ShareError::Other(format!(
            "nothing in it is from another machine than this one ('{here}') and can be read"
        ))
    })
}

fn store(
    export: Export,
    args: &ImportArgs,
    config: &Config,
    dir: &Path,
) -> Result<ExitCode, ShareError> {
    let name = match &args.name {
        Some(name) => name.clone(),
        None => export.name_here(&config.general.default_session),
    };
    check_name(&name).map_err(|_| SessionError::BadName(share::printable(&name)))?;
    let exists = session_exists(&name, dir);
    if exists && !args.force {
        return Ok(fail(format!(
            "session '{name}' already exists. Use --as NAME for another name, or --force to \
             replace it."
        )));
    }
    let home = home();
    let mut session = export.session;
    session.name = name.clone();
    Moves::new(export.home.as_deref(), &home, &config.paths)?.apply(&mut session, &config.shells());

    let from = match &export.host {
        Some(host) => format!(" from {}", share::printable(host)),
        None => String::new(),
    };
    if !args.yes {
        let mut review = format!("'{name}'{from} would run, when it is restored:\n\n");
        let commands = share::commands(&session, config, &home);
        for command in &commands {
            review += &format!("  {command}\n");
        }
        review += if commands.is_empty() {
            "  nothing\n\n"
        } else {
            "\n"
        };
        match ask(&review) {
            Some(true) => {}
            Some(false) => return Ok(fail("not stored")),
            None => {
                eprint!("{review}");
                return Ok(fail(
                    "not stored: there is no terminal to ask in. Pass --yes to store it unasked.",
                ));
            }
        }
    }

    let mut kept = "";
    if exists && config.history.days > 0 {
        let old = load_session(&name, dir);
        let history = history::dir_for(dir);
        if old.is_ok_and(|old| history::record(&old, &history, config.history.days).is_ok()) {
            kept = " The one it replaces is in its history.";
        }
    }
    save_session(&session, dir)?;
    log(format!("imported '{name}'{from}"));
    println!(
        "Stored '{name}'{from}: {}.{kept}",
        count(session.clients.len(), "window")
    );
    let absent = share::absent(&session);
    if !absent.is_empty() {
        println!("Not on this machine, so what needs it will not come back as it was:");
        for path in absent.iter().take(10) {
            println!("  {}", share::printable(path));
        }
        if absent.len() > 10 {
            println!("  … and {} more", absent.len() - 10);
        }
    }
    let verb = if session.scope.is_empty() {
        "restore"
    } else {
        "open"
    };
    println!("Reopen it with: hyprwake {verb} '{name}'");
    Ok(ExitCode::SUCCESS)
}

/// Show and ask in the terminal itself: standard input may be the session.
/// `None` without a terminal.
fn ask(review: &str) -> Option<bool> {
    if !std::io::stderr().is_terminal() {
        return None;
    }
    let mut terminal = File::options()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    write!(terminal, "{review}Store it? [y/N] ").ok()?;
    let mut answer = String::new();
    BufReader::new(terminal).read_line(&mut answer).ok()?;
    Some(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

pub fn send(args: SendArgs, config: &Config, dir: &Path) -> ExitCode {
    let name = session_name(args.name, config);
    let argv = match share::send_command(&config.share, &args.host) {
        Ok(argv) => argv,
        Err(e) => return fail(e),
    };
    let json = match exported(&name, config, dir) {
        Ok(export) => match export.to_json() {
            Ok(json) => json,
            Err(e) => return fail(e),
        },
        Err(e) => return fail(e),
    };
    let mut child = match Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return fail(format!("could not start {}: {e}", argv[0])),
    };
    if let Some(mut stdin) = child.stdin.take() {
        // One that stops reading says why itself, and exits with a failure.
        let _ = stdin.write_all(json.as_bytes());
    }
    match child.wait() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => fail(format!("'{name}' was not sent: {} {status}", argv[0])),
        Err(e) => fail(e),
    }
}
