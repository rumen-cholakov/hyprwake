//! `save`, `watch`, `daemon`.

use super::{fail, session_name};
use hyprwake::capture::capture_session;
use hyprwake::compositor::current;
use hyprwake::config::Config;
use hyprwake::hooks::{self, Event};
use hyprwake::logging::log;
use hyprwake::process::RealProcessInfo;
use hyprwake::save::{write_guarded, SaveOptions, SaveOutcome};
use hyprwake::session::{check_name, load_session, session_exists};
use hyprwake::text::count;
use hyprwake::{autosave, context};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(clap::Args)]
pub struct SaveArgs {
    /// Session name (default: the configured default session)
    name: Option<String>,
    /// Overwrite a named session without complaint
    #[arg(short, long)]
    force: bool,
    /// Save only what is on this workspace, as a context that `open` and
    /// `close` treat as one; repeat for more workspaces
    #[arg(short, long = "workspace", value_name = "WORKSPACE", requires = "name")]
    workspaces: Vec<String>,
    /// Make it a template: paths under this directory follow whichever
    /// directory it is later opened for
    #[arg(long, value_name = "DIR", requires = "workspaces")]
    project: Option<PathBuf>,
    /// The session is ending: record it unless windows are already gone
    #[arg(long, conflicts_with_all = ["force", "workspaces"])]
    r#final: bool,
}

pub fn save(args: SaveArgs, config: &Config, dir: &Path, verbose: bool) -> ExitCode {
    let name = session_name(args.name, config);
    if let Err(e) = check_name(&name) {
        return fail(e);
    }
    let is_default = name == config.general.default_session;
    if !args.force && !is_default && session_exists(&name, dir) {
        return fail(format!(
            "session '{name}' already exists. Use --force to overwrite."
        ));
    }
    if let Err(why) = hooks::run(&config.hooks, Event::PreSave, &[("SESSION", &name)]) {
        eprintln!("hyprwake: pre_save hook {why}; saving anyway, as you asked");
    }

    let mut session = match capture_session(&name, current(), &RealProcessInfo, config) {
        Ok(session) => session,
        // The compositor may be gone before the unit that saves last is
        // stopped. What the watcher saved stands.
        Err(e) if args.r#final => {
            log(format!("final save: {e}"));
            return ExitCode::SUCCESS;
        }
        Err(e) => return fail(format!("save failed: {e}")),
    };
    if !args.workspaces.is_empty() {
        let meant: Vec<String> = args
            .workspaces
            .iter()
            .map(|w| current().workspace(w))
            .collect();
        session = context::scoped(session, &meant);
        if session.clients.is_empty() {
            return fail(format!(
                "nothing is open on workspace {}",
                args.workspaces.join(", ")
            ));
        }
    }
    if let Some(project) = &args.project {
        let project = match project.canonicalize() {
            Ok(p) => p,
            Err(e) => return fail(format!("{}: {e}", project.display())),
        };
        session = context::into_template(session, &project, &super::home());
    }

    let opts = SaveOptions {
        force: args.force,
        ending: args.r#final,
        ..Default::default()
    };
    let previous = load_session(&name, dir).ok();
    match write_guarded(session, previous, dir, config, &opts) {
        Ok(SaveOutcome::Saved(n) | SaveOutcome::Unchanged(n)) => {
            println!("Saved '{name}': {}", count(n, "window"));
            if verbose {
                print_windows(&name, dir);
            }
            let _ = hooks::run(&config.hooks, Event::PostSave, &[("SESSION", &name)]);
            ExitCode::SUCCESS
        }
        Ok(SaveOutcome::RefusedEmpty { kept }) => {
            println!(
                "Nothing is open; kept the previous '{name}' ({}).",
                count(kept, "window")
            );
            ExitCode::SUCCESS
        }
        Ok(SaveOutcome::RefusedDrop { kept, captured }) => {
            println!(
                "Only {captured} of {kept} windows are left, moments after the last save; \
                 kept the previous '{name}'. Use --force to record it anyway."
            );
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("save failed: {e}")),
    }
}

fn print_windows(name: &str, dir: &Path) {
    let Ok(session) = load_session(name, dir) else {
        return;
    };
    for c in &session.clients {
        println!(
            "  {:<18} ws {:<14} {}{}",
            c.class,
            c.workspace.selector(),
            hyprwake::lua::shell_join(&c.launch.argv),
            if c.launch.spawn {
                ""
            } else {
                "   (placed by sweep)"
            }
        );
    }
}

pub fn watch(name: Option<String>, replace: bool, config: &Config, dir: &Path) -> ExitCode {
    let name = session_name(name, config);
    match autosave::watch(&name, dir, config, replace) {
        Ok(()) => ExitCode::SUCCESS,
        // Already running is the desired state, not an error: this is what
        // "make sure the watcher is up" looks like when it already is.
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            println!("hyprwake: {e}; nothing to do. Use --replace to take over.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("hyprwake: watch failed: {e}");
            eprintln!("hyprwake: `hyprwake daemon` polls instead and needs no event socket.");
            ExitCode::FAILURE
        }
    }
}

pub fn daemon(name: Option<String>, config: &Config, dir: &Path) -> ExitCode {
    let name = session_name(name, config);
    println!(
        "Saving '{name}' every {}s.",
        config.general.save_interval_secs
    );
    autosave::poll_daemon(&name, dir, config)
}
