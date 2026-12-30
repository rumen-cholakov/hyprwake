//! `status`, `doctor`, `support-bundle`: how things stand.

use hyprwake::config::Config;
use hyprwake::hyprctl::{HyprctlClient, RealHyprctl};
use hyprwake::process::RealProcessInfo;
use hyprwake::session::{load_session, SessionError, PREVIOUS, SCHEMA_VERSION};
use hyprwake::text::{ago, count, local};
use hyprwake::{autosave, doctor, logging, omarchy, runlock, service, skip, support};
use serde::Serialize;
use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

/// What `status` reports, in every form it reports it.
#[derive(Serialize)]
struct Status {
    session: String,
    windows: Option<usize>,
    saved_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Why there is no usable session, when there is none.
    problem: Option<String>,
    /// Whether it holds this login's desktop rather than an earlier one's.
    current: bool,
    schema: Option<u32>,
    watcher: Unit,
    autosave_timer: Unit,
    omarchy_hooks: Option<bool>,
    restoring: bool,
    skip_next_restore: bool,
}

#[derive(Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Unit {
    Running,
    Stopped,
    NotInstalled,
}

impl Unit {
    fn of(installed: bool, active: impl FnOnce() -> bool) -> Self {
        match (installed, installed && active()) {
            (_, true) => Unit::Running,
            (true, _) => Unit::Stopped,
            _ => Unit::NotInstalled,
        }
    }

    fn words(self) -> &'static str {
        match self {
            Unit::Running => "running",
            Unit::Stopped => "installed, not running",
            Unit::NotInstalled => "not installed",
        }
    }
}

fn gather(config: &Config, dir: &Path) -> Status {
    let name = config.general.default_session.clone();
    let units = hyprwake::systemd::user_dir();
    let state = logging::state_dir();
    let (session, problem) = match load_session(&name, dir) {
        Ok(session) => (Some(session), None),
        Err(SessionError::NotFound(_)) => (None, Some("none yet; run `hyprwake save`".into())),
        Err(e) => (None, Some(e.to_string())),
    };
    // Both ask systemd, one process each: at once, not in turn.
    let (watcher, autosave_timer) = std::thread::scope(|s| {
        let watcher = s.spawn(|| Unit::of(service::is_installed(&units), service::is_active));
        let timer = Unit::of(autosave::is_installed(&units), autosave::is_active);
        (watcher.join().unwrap_or(Unit::Stopped), timer)
    });
    Status {
        windows: session.as_ref().map(|s| s.clients.len()),
        saved_at: session.as_ref().map(|s| s.created_at),
        current: session
            .as_ref()
            .is_some_and(|s| s.instance.is_some() && s.instance == RealHyprctl.instance()),
        schema: session
            .as_ref()
            .map(|s| s.loaded_from.unwrap_or(s.schema_version)),
        session: name,
        problem,
        watcher,
        autosave_timer,
        omarchy_hooks: omarchy::is_omarchy().then(|| {
            omarchy::hooks_dir()
                .as_deref()
                .is_some_and(omarchy::is_installed)
        }),
        restoring: runlock::in_progress(&state),
        skip_next_restore: skip::is_set(&state),
    }
}

/// A deliberately small health summary for everyday use. `doctor` remains
/// the detailed diagnostic command, including checks that need a running
/// compositor; status must still be useful from a terminal after login.
pub fn status(config: &Config, dir: &Path, json: bool, waybar: bool) -> ExitCode {
    let s = gather(config, dir);
    if waybar {
        return super::print_json(&waybar_module(&s), false);
    }
    if json {
        return super::print_json(&s, true);
    }
    match (&s.problem, s.windows, s.saved_at) {
        (Some(problem), ..) => println!("Session: {problem}"),
        (_, Some(windows), Some(at)) => {
            println!(
                "Session: {} — {}, saved {} ({})",
                s.session,
                count(windows, "window"),
                ago(at),
                local(at)
            );
            if !s.current && RealHyprctl.instance().is_some() {
                println!("  From an earlier login: nothing has been saved in this one yet");
            }
        }
        _ => {}
    }
    // Only worth a line when it is not the current one: an older snapshot
    // still restores, but it explains anything missing.
    if let Some(schema) = s.schema.filter(|v| *v < SCHEMA_VERSION) {
        println!("  Schema: v{schema}, migrated to v{SCHEMA_VERSION} on load");
    }
    if let Ok(previous) = load_session(PREVIOUS, dir) {
        println!(
            "  Last login's: '{PREVIOUS}' — {}, saved {}",
            count(previous.clients.len(), "window"),
            ago(previous.created_at)
        );
    }
    println!("Watcher: {}", s.watcher.words());
    if s.watcher != Unit::Running {
        println!("  Nothing is saving as you work; `hyprwake install` sets it up");
    }
    if let Some(installed) = s.omarchy_hooks {
        println!(
            "Omarchy hooks: {}",
            if installed {
                "installed"
            } else {
                "not installed"
            }
        );
    }
    println!("Autosave timer: {}", s.autosave_timer.words());
    if s.restoring {
        println!("A restore is running now.");
    }
    if s.skip_next_restore {
        println!("The next restore at login will be skipped; `hyprwake restore --skip-next off` undoes that.");
    }
    ExitCode::SUCCESS
}

/// One line of JSON for a Waybar `custom` module.
fn waybar_module(s: &Status) -> serde_json::Value {
    let (class, text) = if s.restoring {
        ("restoring", "↻".to_string())
    } else if s.problem.is_some() || s.watcher != Unit::Running {
        ("warning", "!".to_string())
    } else {
        ("ok", s.windows.unwrap_or(0).to_string())
    };
    let saved = match (&s.problem, s.windows, s.saved_at) {
        (Some(problem), ..) => problem.clone(),
        (_, Some(n), Some(at)) => format!("{}, saved {}", count(n, "window"), ago(at)),
        _ => String::new(),
    };
    serde_json::json!({
        "text": text,
        "class": class,
        "tooltip": format!("hyprwake\n{saved}\nwatcher {}", s.watcher.words()),
    })
}

pub fn bundle(output: Option<std::path::PathBuf>, config: &Config, dir: &Path) -> ExitCode {
    let path = output.unwrap_or_else(support::default_path);
    let checks = doctor::run(&RealHyprctl, &RealProcessInfo, config, dir);
    match support::write_bundle(&path, &checks) {
        Ok(()) => {
            println!("Wrote sanitized support bundle to {}", path.display());
            ExitCode::SUCCESS
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            eprintln!(
                "hyprwake: {} already exists; choose a new --output path",
                path.display()
            );
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("hyprwake: could not write support bundle: {e}");
            ExitCode::FAILURE
        }
    }
}

pub fn doctor(config: &Config, dir: &Path, json: bool) -> ExitCode {
    let checks = doctor::run(&RealHyprctl, &RealProcessInfo, config, dir);
    let of = |status| checks.iter().filter(|c| c.status == status).count();
    let (failed, warned) = (of(doctor::Status::Fail), of(doctor::Status::Warn));
    if json {
        if super::print_json(&checks, true) != ExitCode::SUCCESS {
            return ExitCode::FAILURE;
        }
    } else {
        let colour = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        for check in &checks {
            let marker = check.status.marker();
            let marker = match (colour, check.status) {
                (true, doctor::Status::Ok) => format!("\x1b[32m{marker}\x1b[0m"),
                (true, doctor::Status::Warn) => format!("\x1b[33m{marker}\x1b[0m"),
                (true, doctor::Status::Fail) => format!("\x1b[31m{marker}\x1b[0m"),
                (false, _) => marker.to_string(),
            };
            println!("[{marker}] {:<15} {}", check.name, check.detail);
        }
        println!();
        println!(
            "{}",
            match (failed, warned) {
                (0, 0) => "Everything checks out.".to_string(),
                (0, w) => format!("Works, with {}.", count(w, "warning")),
                (f, 0) => format!("{}.", count(f, "failure")),
                (f, w) => format!("{}, {}.", count(f, "failure"), count(w, "warning")),
            }
        );
    }
    if failed > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
