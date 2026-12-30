//! `list`, `diff`, `delete`, `history`, `edit`, `pick`: stored sessions.

use super::{fail, print_json, session_name};
use hyprwake::config::Config;
use hyprwake::hyprctl::{HyprctlClient, RealHyprctl};
use hyprwake::session::{
    check_name, delete_session, is_kept_automatically, list_sessions, load_session, parse_session,
    session_path, Session,
};
use hyprwake::text::{ago, count, local};
use hyprwake::{diff, history};
use std::io::Write;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

pub fn list(dir: &Path, json: bool, verbose: bool) -> ExitCode {
    let sessions = match list_sessions(dir) {
        Ok(sessions) => sessions,
        Err(e) => return fail(e),
    };
    if json {
        let rows: Vec<serde_json::Value> = sessions
            .iter()
            .map(|s| {
                serde_json::json!({
                    "name": s.name,
                    "windows": s.client_count,
                    "saved_at": s.created_at,
                    "automatic": is_kept_automatically(&s.name),
                })
            })
            .collect();
        return print_json(&rows, true);
    }
    if sessions.is_empty() {
        println!("No saved sessions. Run `hyprwake save`.");
        return ExitCode::SUCCESS;
    }
    let widest = |w: usize, s: &str| w.max(s.chars().count());
    let width = sessions.iter().fold(0, |w, s| widest(w, &s.name));
    for s in &sessions {
        println!(
            "{:<width$}  {:>10}  {}  {}",
            s.name,
            count(s.client_count, "window"),
            local(s.created_at),
            ago(s.created_at)
        );
        if verbose {
            if let Ok(full) = load_session(&s.name, dir) {
                for c in &full.clients {
                    println!("    {:<18} ws {}", c.class, c.workspace.selector());
                }
            }
        }
    }
    ExitCode::SUCCESS
}

pub fn delete(name: &str, dir: &Path, config: &Config) -> ExitCode {
    // Kept in history first, so a slip of the hand is not the end of it.
    let recoverable = config.history.days > 0
        && load_session(name, dir).is_ok_and(|s| {
            history::record(&s, &history::dir_for(dir), config.history.days).is_ok()
        });
    match delete_session(name, dir) {
        Ok(()) => {
            println!("Deleted '{name}'.");
            if recoverable {
                println!(
                    "For {} it can still be reopened: hyprwake restore '{name}' --at now",
                    count(config.history.days as usize, "day")
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

/// What a session is compared with, or looked up as: the stored one, or the
/// one history has for a time.
pub fn load(name: &str, at: Option<&str>, dir: &Path) -> Result<Session, String> {
    let Some(at) = at else {
        return load_session(name, dir).map_err(|e| e.to_string());
    };
    check_name(name).map_err(|e| e.to_string())?;
    let when = history::parse_when(at, chrono::Local::now())?;
    history::at(&history::dir_for(dir), name, when)
        .ok_or_else(|| format!("nothing was recorded for '{name}' by {}", local(when)))
}

pub fn diff(
    name: Option<String>,
    at: Option<String>,
    with: Option<String>,
    config: &Config,
    dir: &Path,
) -> ExitCode {
    let name = session_name(name, config);
    let saved = match load(&name, at.as_deref(), dir) {
        Ok(session) => session,
        Err(e) => return fail(e),
    };
    let (live, other) = match &with {
        // Between two points in time, the later one plays the desktop.
        Some(with) => match load(&name, Some(with), dir) {
            Ok(later) => (
                diff::as_desktop(&later),
                format!("'{name}' as of {}", local(later.created_at)),
            ),
            Err(e) => return fail(e),
        },
        None => match RealHyprctl.get_clients() {
            Ok(clients) => (clients, "the current desktop".to_string()),
            Err(e) => return fail(format!("could not read the current desktop: {e}")),
        },
    };
    let layout = (with.is_none() && config.restore.layout != hyprwake::config::LayoutMode::Off)
        .then(|| hyprwake::layout::LayoutOptions::read(&RealHyprctl));
    let result = diff::compare(&saved, &live, config, layout.as_ref());
    if at.is_some() || with.is_some() {
        println!(
            "'{name}' as of {}, against {other}:",
            local(saved.created_at)
        );
    }
    if result.is_empty() {
        println!("'{}' matches {other}.", saved.name);
        return ExitCode::SUCCESS;
    }
    for item in &result.missing {
        println!(
            "Missing:    {} × {} on workspace {}",
            item.count, item.class, item.workspace
        );
    }
    for item in &result.unexpected {
        println!(
            "Unexpected: {} × {} on workspace {}",
            item.count, item.class, item.workspace
        );
    }
    for item in &result.moved {
        println!(
            "Moved:      {} × {} from workspace {} to {}",
            item.count, item.class, item.from, item.to
        );
    }
    for item in &result.layout {
        println!("Layout:     workspace {}: {}", item.workspace, item.what);
    }
    ExitCode::SUCCESS
}

pub fn history(
    name: Option<String>,
    limit: usize,
    json: bool,
    config: &Config,
    dir: &Path,
) -> ExitCode {
    let name = session_name(name, config);
    let entries = history::entries(&history::dir_for(dir), &name);
    if json {
        return print_json(&entries, true);
    }
    if entries.is_empty() {
        println!("Nothing recorded for '{name}' yet.");
        if config.history.days == 0 {
            println!("[history] days is 0, so nothing is recorded.");
        }
        return ExitCode::SUCCESS;
    }
    let mut login = None;
    for e in entries.iter().take(limit) {
        // A line between one login and the one before it.
        if login.as_ref().is_some_and(|l| *l != e.instance) {
            println!("  ── earlier login ──");
        }
        login = Some(e.instance.clone());
        println!(
            "{}  {:>10}  {}",
            e.at.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S"),
            count(e.windows, "window"),
            ago(e.at)
        );
    }
    if entries.len() > limit {
        println!("  … and {} more; --limit shows them", entries.len() - limit);
    }
    println!("\nGo back with: hyprwake restore --at \"<time>\"");
    ExitCode::SUCCESS
}

pub fn verify(name: Option<String>, json: bool, config: &Config, dir: &Path) -> ExitCode {
    let name = session_name(name, config);
    let session = match load_session(&name, dir) {
        Ok(session) => session,
        Err(e) => return fail(e),
    };
    let (live, monitors) = match (RealHyprctl.get_clients(), RealHyprctl.get_monitors()) {
        (Ok(live), Ok(monitors)) => (live, monitors),
        (Err(e), _) | (_, Err(e)) => return fail(e),
    };
    let f = hyprwake::verify::compare(&session, &live, &monitors);
    if json {
        return print_json(&f, true);
    }
    println!(
        "{}% of '{name}': of {}, {} open, {} on their workspace, {} on their monitor, \
         {} in their state, {} in their place.",
        f.score,
        count(f.windows, "window"),
        f.open,
        f.on_workspace,
        f.on_monitor,
        f.in_state,
        f.in_place
    );
    for line in &f.differences {
        println!("  {line}");
    }
    ExitCode::SUCCESS
}

/// Open a session in an editor, and store it only if it still is one.
pub fn edit(name: Option<String>, config: &Config, dir: &Path) -> ExitCode {
    let name = session_name(name, config);
    let session = match load_session(&name, dir) {
        Ok(session) => session,
        Err(e) => return fail(e),
    };
    let editor = ["VISUAL", "EDITOR"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|e| !e.trim().is_empty()))
        .unwrap_or_else(|| "vi".to_string());
    let draft = dir.join(format!("{name}.edit-{}", std::process::id()));
    let before = match serde_json::to_string_pretty(&session) {
        Ok(text) => text,
        Err(e) => return fail(e),
    };
    if let Err(e) = hyprwake::storage::replace(&draft, before.as_bytes()) {
        return fail(e);
    }
    let kept = |why: String| {
        eprintln!("hyprwake: {why}; '{name}' is unchanged.");
        eprintln!("Your edit is in {}", draft.display());
        ExitCode::FAILURE
    };
    // Through a shell because EDITOR may carry arguments.
    let ran = Command::new("sh")
        .args(["-c", &format!("{editor} \"$1\""), "sh"])
        .arg(&draft)
        .status();
    match ran {
        Ok(status) if status.success() => {}
        Ok(_) => return kept(format!("{editor} did not exit cleanly")),
        Err(e) => return kept(format!("could not start {editor}: {e}")),
    }
    let after = match std::fs::read_to_string(&draft) {
        Ok(text) => text,
        Err(e) => return kept(e.to_string()),
    };
    if after == before {
        let _ = std::fs::remove_file(&draft);
        println!("No changes.");
        return ExitCode::SUCCESS;
    }
    match parse_session(&after) {
        Err(e) => kept(format!("that is not a session any more: {e}")),
        Ok(edited) if edited.name != name => {
            kept("a session is renamed by saving, not here".into())
        }
        Ok(edited) => {
            if let Err(e) = hyprwake::storage::replace(&session_path(&name, dir), after.as_bytes())
            {
                return kept(e.to_string());
            }
            let _ = std::fs::remove_file(&draft);
            println!(
                "Stored '{name}': {}.",
                count(edited.clients.len(), "window")
            );
            ExitCode::SUCCESS
        }
    }
}

/// Menus that read choices on stdin and print the one picked.
const MENUS: &[&[&str]] = &[
    &["walker", "--dmenu"],
    &["fuzzel", "--dmenu"],
    &["rofi", "-dmenu", "-p", "session"],
    &["wofi", "--dmenu"],
];

/// Let a menu pick a session. `Ok(None)` when it was dismissed.
pub fn pick(menu: Option<String>, dir: &Path) -> Result<Option<String>, String> {
    let sessions = list_sessions(dir).map_err(|e| e.to_string())?;
    if sessions.is_empty() {
        return Err("no saved sessions to pick from".into());
    }
    let mut command = match &menu {
        Some(menu) => {
            let mut c = Command::new("sh");
            c.args(["-c", menu]);
            c
        }
        None => {
            let found = MENUS
                .iter()
                .find(|m| which::which(m[0]).is_ok())
                .ok_or("no menu found (walker, fuzzel, rofi, wofi); name one with --menu")?;
            let mut c = Command::new(found[0]);
            c.args(&found[1..]);
            c
        }
    };
    let lines: Vec<String> = sessions
        .iter()
        .map(|s| {
            format!(
                "{}  ·  {}, {}",
                s.name,
                count(s.client_count, "window"),
                ago(s.created_at)
            )
        })
        .collect();
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start the menu: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A menu dismissed at once closes this; that is not an error.
        let _ = stdin.write_all((lines.join("\n") + "\n").as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let picked = String::from_utf8_lossy(&out.stdout);
    let at = lines
        .iter()
        .position(|l| l == picked.trim_end_matches('\n'));
    Ok(at.map(|i| sessions[i].name.clone()))
}
