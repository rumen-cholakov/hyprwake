//! Turning the live desktop into a [`Session`].

use crate::browsers;
use crate::compositor::{Compositor, CompositorError, Output, Window};
use crate::config::LayoutMode;
use crate::config::{Config, TerminalConfig};
use crate::external::{self, ExternalConfig};
use crate::layout::Tiling;
use crate::process::ProcessInfoProvider;
use crate::provider::{CommandConfig, ProviderSet, ProviderSpec, Resolution};
use crate::session::{
    self, BrowserProfile, Identity, LaunchInfo, Monitor, Session, SessionClient, Workspace,
};
use crate::workspace::WorkspaceRef;
use chrono::Utc;
use std::collections::{HashMap, HashSet};

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("{0}")]
    Compositor(#[from] CompositorError),
}

/// Arguments that name a per-run temporary file. Replaying them would point
/// the restored program at a path that no longer exists.
const VOLATILE_ARG_PREFIXES: &[&str] = &["--cwd-file", "--chooser-file", "--choosefile"];

/// How deep to look inside a terminal for a shell or a TUI.
const PROCESS_SEARCH_DEPTH: usize = 5;

/// A session lookup runs on every save; it must not stall one.
const ID_COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Hyprland 0.57 goes on listing a scratchpad window as the focused one after
/// the scratchpad is closed. Focusing it at the restore would open that.
fn hidden_have_no_focus(windows: &mut [Window], monitors: &[Output]) {
    let shown: Vec<&WorkspaceRef> = monitors.iter().filter_map(|m| m.special.as_ref()).collect();
    if shown.is_empty() {
        return;
    }
    for window in windows.iter_mut().filter(|w| w.workspace.is_special()) {
        if !shown.iter().any(|s| s.same(&window.workspace)) {
            window.focus_history_id = -1;
        }
    }
}

pub fn capture_session(
    name: &str,
    desktop: &dyn Compositor,
    process: &dyn ProcessInfoProvider,
    config: &Config,
) -> Result<Session, CaptureError> {
    let mut raw_clients = desktop.windows()?;
    let layout = (config.restore.layout != LayoutMode::Off).then(|| desktop.tiling());
    let raw_monitors = desktop.outputs().unwrap_or_default();
    hidden_have_no_focus(&mut raw_clients, &raw_monitors);
    let version = desktop.version().unwrap_or_else(|_| "unknown".to_string());

    let monitor_names: HashMap<i32, String> = raw_monitors
        .iter()
        .map(|m| (m.id, m.name.clone()))
        .collect();

    let providers = ProviderSet::from_config(config);
    for problem in providers.problems() {
        crate::logging::log(format!("providers: {problem}"));
    }

    let browser_profiles = collect_browser_profiles(&raw_clients, &providers);
    // Classes whose windows the browser itself will reopen, one per profile.
    let profile_driven: HashSet<&str> = browser_profiles.iter().map(|p| p.class.as_str()).collect();

    let group_ids = group_indices(&raw_clients);

    let mut clients = Vec::new();
    let mut seen_pids = HashSet::new();
    let mut seen_x11 = HashSet::new();

    for raw in &raw_clients {
        if !raw.is_restorable() || config.is_ignored(&raw.class) {
            continue;
        }
        let resolution = providers.resolve(&raw.class);
        let Some(Launch { argv, state }) = launch_argv(raw, process, config, &resolution) else {
            // No argv means the process vanished between the query and the
            // read, or it is not ours to relaunch.
            if crate::packaging::draws_for_others(raw.pid, process) {
                crate::logging::log(format!(
                    "not saved: {} is an X11 program, and no .desktop file says how to start it",
                    raw.class
                ));
            }
            continue;
        };

        let first_of_process = if crate::packaging::draws_for_others(raw.pid, process) {
            seen_x11.insert(raw.class.clone())
        } else {
            seen_pids.insert(raw.pid)
        };
        let spawn =
            first_of_process && resolution.spawn && !profile_driven.contains(raw.class.as_str());

        clients.push(SessionClient {
            address: raw.address.clone(),
            class: raw.class.clone(),
            initial_class: raw.initial_class.clone(),
            title: raw.title.clone(),
            workspace: raw.workspace.clone(),
            monitor: monitor_names
                .get(&raw.monitor)
                .cloned()
                .unwrap_or_else(|| format!("monitor-{}", raw.monitor)),
            at: raw.at,
            size: raw.size,
            floating: raw.floating,
            pinned: raw.pinned,
            fullscreen: raw.fullscreen,
            focus_history_id: raw.focus_history_id,
            group: group_ids.get(&raw.address).copied(),
            group_position: group_ids
                .contains_key(&raw.address)
                .then(|| raw.grouped.iter().position(|a| a == &raw.address))
                .flatten()
                .map(|p| p as u32),
            group_shown: group_ids.contains_key(&raw.address) && raw.visible,
            // Recorded so a support report can say what each window was;
            // matching does not use them. On real windows they are the same
            // for every window of a class, so they could not separate
            // candidates (see `matching`). The desktop file and profile stay
            // unset: neither can be read per window without guessing.
            identity: Identity {
                executable: process.exe(raw.pid),
                initial_title: (!raw.initial_title.is_empty()).then(|| raw.initial_title.clone()),
                provider: Some(resolution.key.to_string()),
                ..Identity::default()
            },
            launch: LaunchInfo {
                argv,
                spawn,
                provider: Some(resolution.key.to_string()),
                provider_state: state,
            },
        });
    }

    let monitors: Vec<Monitor> = raw_monitors
        .iter()
        .map(|m| Monitor {
            name: m.name.clone(),
            width: m.width,
            height: m.height,
            transform: m.transform,
            active_workspace: m.active_workspace.clone(),
            focused: m.focused,
            make: m.make.clone(),
            model: m.model.clone(),
            serial: m.serial.clone(),
            scale: m.scale,
            position: [m.x, m.y],
        })
        .collect();

    Ok(Session {
        schema_version: session::SCHEMA_VERSION,
        created_by: env!("CARGO_PKG_VERSION").to_string(),
        instance: desktop.instance(),
        scope: vec![],
        project: None,
        loaded_from: None,
        name: name.to_string(),
        created_at: Utc::now(),
        compositor: Some(session::Origin {
            name: desktop.name().to_string(),
            version: version.clone(),
        }),
        hyprland_version: version,
        workspaces: workspaces_of(&clients, &raw_clients, &raw_monitors, layout.as_ref()),
        monitors,
        clients,
        browser_profiles,
    })
}

/// One entry per workspace the snapshot actually contains, in first-seen
/// order.
///
/// The monitor comes from the windows on it rather than from
/// the compositor's list, so a workspace with no windows produces no entry — there is
/// nothing to restore onto it.
///
/// With `layout`, each workspace also gets how its windows were tiled, the
/// layout kind and how confident the reading was. It is recorded whatever
/// the restore mode; whether it is rebuilt is restore's decision.
fn workspaces_of(
    clients: &[SessionClient],
    live: &[Window],
    monitors: &[Output],
    tiling: Option<&Tiling>,
) -> Vec<Workspace> {
    let mut seen: Vec<Workspace> = Vec::new();
    for client in clients {
        if seen.iter().any(|w| w.workspace.same(&client.workspace)) {
            continue;
        }
        seen.push(Workspace {
            workspace: client.workspace.clone(),
            monitor: client.monitor.clone(),
            layout: None,
            columns: vec![],
            layout_kind: None,
            layout_confidence: None,
        });
    }
    let Some(tiling) = tiling else {
        return seen;
    };
    for ws in &mut seen {
        let here: Vec<(usize, &Window)> = clients
            .iter()
            .enumerate()
            .filter(|(_, c)| c.workspace.same(&ws.workspace))
            .filter_map(|(i, c)| Some((i, live.iter().find(|w| w.address == c.address)?)))
            .collect();
        let monitor = monitors.iter().find(|m| m.name == ws.monitor);
        let Some(reading) = tiling.read(&ws.workspace, &here, monitor) else {
            continue;
        };
        if !reading.notes.is_empty() {
            crate::logging::log(format!(
                "layout: workspace {} at confidence {:.2}: {}",
                ws.workspace.selector(),
                reading.confidence,
                reading.notes.join("; ")
            ));
        }
        ws.layout = reading.tree;
        ws.columns = reading.columns;
        ws.layout_kind = reading.kind;
        ws.layout_confidence = Some(reading.confidence);
    }
    seen
}

/// Assign a stable index to each window group, keyed by window address.
///
/// Every member of a group reports the same member list, so the sorted list
/// identifies the group. The indices are per-snapshot; they exist so members
/// can be recognised as belonging together, not to be matched across
/// sessions.
fn group_indices(clients: &[Window]) -> HashMap<String, u32> {
    let mut keys: Vec<String> = Vec::new();
    let mut out = HashMap::new();
    for client in clients {
        if client.grouped.len() < 2 {
            // A group of one is Hyprland's representation of a window that
            // merely has a group bar; there is nothing to remember.
            continue;
        }
        let mut members = client.grouped.clone();
        members.sort();
        let key = members.join(",");
        let index = match keys.iter().position(|k| k == &key) {
            Some(i) => i,
            None => {
                keys.push(key);
                keys.len() - 1
            }
        };
        out.insert(client.address.clone(), index as u32);
    }
    out
}

/// What each window would be launched with, for looking rather than saving.
pub struct Launches<'a> {
    config: &'a Config,
    providers: ProviderSet,
}

impl<'a> Launches<'a> {
    pub fn new(config: &'a Config) -> Self {
        Self {
            config,
            providers: ProviderSet::from_config(config),
        }
    }

    pub fn argv(&self, client: &Window, process: &dyn ProcessInfoProvider) -> Option<Vec<String>> {
        let resolution = self.providers.resolve(&client.class);
        launch_argv(client, process, self.config, &resolution)
            .map(|l| l.argv)
            .filter(|argv| !argv.is_empty())
    }
}

/// What capture records about how to bring a window back.
struct Launch {
    argv: Vec<String>,
    /// An external provider's own state, handed back to it on restore.
    state: Option<serde_json::Value>,
}

/// Dispatch on the mechanism the class resolved to. Adding a provider kind
/// makes this `match` refuse to compile until the kind is handled.
fn launch_argv(
    client: &Window,
    process: &dyn ProcessInfoProvider,
    config: &Config,
    resolution: &Resolution<'_>,
) -> Option<Launch> {
    let plain = |argv| Launch { argv, state: None };
    match resolution.spec {
        ProviderSpec::Terminal(term) => terminal_argv(client, process, config, term).map(plain),
        ProviderSpec::Chromium(_) | ProviderSpec::Firefox(_) | ProviderSpec::Command(_) => {
            replayed_argv(client, process, &resolution.command()).map(plain)
        }
        ProviderSpec::External(external) => {
            external_launch(client, process, resolution.key, external)
        }
    }
}

/// Ask an external provider's capture helper. Whatever goes wrong, the
/// window is still saved: with its own argv replayed, as if no provider
/// claimed it, and the reason in the log.
fn external_launch(
    client: &Window,
    process: &dyn ProcessInfoProvider,
    key: &str,
    config: &ExternalConfig,
) -> Option<Launch> {
    let own = process.cmdline(client.pid).map(split_blob_cmdline);
    let cwd = process
        .cwd(client.pid)
        .map(|p| p.to_string_lossy().into_owned());
    let request = external::CaptureRequest {
        contract: external::CONTRACT,
        event: "capture",
        class: &client.class,
        pid: client.pid,
        cwd: cwd.as_deref(),
        argv: own.as_deref().unwrap_or(&[]),
    };
    match external::capture(config, &request) {
        Ok(captured) => {
            let argv = captured.argv.or(own)?;
            Some(Launch {
                argv,
                state: captured.state,
            })
        }
        Err(e) => {
            crate::logging::log(format!(
                "capture: [providers.{key}] for {}: {e}; replaying its own argv",
                client.class
            ));
            own.filter(|argv| !argv.is_empty())
                .map(|argv| Launch { argv, state: None })
        }
    }
}

/// A terminal reopened where it stood: running the TUI that was the reason it
/// was open, resumed where the program knows how, or else at its shell's
/// directory.
fn terminal_argv(
    client: &Window,
    process: &dyn ProcessInfoProvider,
    config: &Config,
    term: &TerminalConfig,
) -> Option<Vec<String>> {
    let home = home_dir();

    if let Some(tui) =
        process.find_descendant(client.pid, &config.tui_programs(), PROCESS_SEARCH_DEPTH)
    {
        let mut argv = process
            .cmdline(tui)
            .or_else(|| process.comm(tui).map(|c| vec![c]))?;
        // A script an interpreter runs is relaunched by its own name, not by
        // the interpreter and a path into its install, which an upgrade moves
        // (mise keeps one directory per version).
        if process.comm(tui).as_deref() != process.program(tui).as_deref() {
            if let (Some(name), Some((_, rest))) =
                (process.program(tui), crate::process::script_name(&argv))
            {
                argv = std::iter::once(name)
                    .chain(argv.into_iter().skip(rest))
                    .collect();
            }
        }
        let mut argv: Vec<String> = argv
            .into_iter()
            .filter(|a| !VOLATILE_ARG_PREFIXES.iter().any(|p| a.starts_with(p)))
            .collect();
        let cwd = process
            .cwd(tui)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(home);
        argv = with_resume_args(argv, tui, &cwd, process, config);
        if process
            .program(tui)
            .is_some_and(|p| config.tui.confirm.contains(&p))
        {
            argv = crate::confirm::asking(argv);
        }
        return Some(term.build_argv(&cwd, Some(&argv)));
    }
    // One restored before and not answered yet is still that terminal.
    if let Some((asking, argv)) = crate::confirm::waiting(client.pid, process) {
        let cwd = process
            .cwd(asking)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(home);
        return Some(term.build_argv(&cwd, Some(&argv)));
    }

    let shell = process.find_descendant(client.pid, &config.shells(), PROCESS_SEARCH_DEPTH);
    let cwd = shell
        .and_then(|pid| process.cwd(pid))
        .or_else(|| process.cwd(client.pid))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(home);
    Some(term.build_argv(&cwd, None))
}

/// The window's own argv, replayed, with the provider's overrides applied.
fn replayed_argv(
    client: &Window,
    process: &dyn ProcessInfoProvider,
    command: &CommandConfig,
) -> Option<Vec<String>> {
    let own = process.cmdline(client.pid).map(split_blob_cmdline);
    let mut argv = crate::packaging::runnable(own, client.pid, &client.class, process)?;
    apply_overrides(&mut argv, command);
    if argv.is_empty() {
        return None;
    }
    Some(argv)
}

/// Recover an argv that the process flattened into one blob.
///
/// Chromium-family browsers rewrite their own argv so the process title reads
/// as a single string, and `/proc/<pid>/cmdline` then holds one entry with
/// spaces instead of NUL-separated arguments. Replaying that verbatim asks
/// the shell to run a binary whose name is the entire command line.
///
/// Splitting is only safe when the leading token is itself executable, which
/// leaves genuine paths containing spaces untouched.
pub fn split_blob_cmdline(argv: Vec<String>) -> Vec<String> {
    if argv.len() != 1 {
        return argv;
    }
    let Some((first, rest)) = argv[0].split_once(' ') else {
        return argv;
    };
    if rest.is_empty() {
        return argv;
    }
    let looks_executable = std::path::Path::new(first).is_file() || which::which(first).is_ok();
    if !looks_executable {
        return argv;
    }
    argv[0].split_whitespace().map(String::from).collect()
}

/// Ask a program to reopen the session it was in.
///
/// The session id is recovered from the program's own open files, so several
/// sessions of the same program in the same directory each come back as
/// themselves rather than all resuming the newest one.
fn with_resume_args(
    argv: Vec<String>,
    pid: i32,
    cwd: &str,
    process: &dyn ProcessInfoProvider,
    config: &Config,
) -> Vec<String> {
    let Some(program) = process.program(pid) else {
        return argv;
    };
    let Some(rule) = config.tui.resume.get(&program) else {
        return argv;
    };

    // An id read from the program's own open files is exact; a lookup by
    // working directory is the fallback for programs that expose nothing.
    let from_fd = rule.fd_glob.as_ref().and_then(|glob| {
        let open = process.open_files(pid);
        crate::resume::find_id(glob, open.iter().map(|s| s.as_str()))
    });
    let id = from_fd.or_else(|| {
        if rule.id_command.is_empty() {
            return None;
        }
        let command = crate::resume::render_command(&rule.id_command, cwd, &home_dir())?;
        // A process id is digits, safe anywhere in a command, script text
        // included.
        let command: Vec<String> = command
            .into_iter()
            .map(|a| a.replace("{pid}", &pid.to_string()))
            .collect();
        crate::resume::run_id_command(&command, ID_COMMAND_TIMEOUT)
    });

    let extra = match id {
        Some(id) => crate::resume::render_args(&rule.args, &id),
        None => rule.fallback.clone(),
    };
    if extra.is_empty() {
        return argv;
    }

    let mut argv = match &rule.keep_flags {
        Some(keep) => keep_only(argv, keep),
        None => strip_flags(argv, &rule.strip_flags),
    };
    argv.extend(extra);
    argv
}

/// The program, then only the flags in `keep` with the value after each.
fn keep_only(argv: Vec<String>, keep: &[String]) -> Vec<String> {
    let mut args = argv.into_iter();
    let mut out: Vec<String> = args.next().into_iter().collect();
    while let Some(arg) = args.next() {
        if keep.contains(&arg) {
            out.push(arg);
            out.extend(args.next());
        }
    }
    out
}

/// Drop `flags` from an argv, along with a value following one of them.
fn strip_flags(argv: Vec<String>, flags: &[String]) -> Vec<String> {
    if flags.is_empty() || argv.is_empty() {
        return argv;
    }
    let mut out = vec![argv[0].clone()];
    let mut i = 1;
    while i < argv.len() {
        if flags.contains(&argv[i]) {
            i += 1;
            if i < argv.len() && !argv[i].starts_with('-') {
                i += 1; // the flag's value
            }
            continue;
        }
        out.push(argv[i].clone());
        i += 1;
    }
    out
}

fn apply_overrides(argv: &mut Vec<String>, app: &CommandConfig) {
    if let Some(binary) = &app.binary {
        if argv.is_empty() {
            argv.push(binary.clone());
        } else {
            argv[0] = binary.clone();
        }
    }
    if !app.strip_args.is_empty() {
        argv.retain(|a| !app.strip_args.iter().any(|s| a.starts_with(s)));
    }
}

/// Profile windows for every browser provider that has a window open.
///
/// Read once per provider, not once per class: a provider claiming both
/// `zen` and `zen-alpha` reads one `profiles.ini`, and reading it twice would
/// reopen every profile twice.
fn collect_browser_profiles(clients: &[Window], providers: &ProviderSet) -> Vec<BrowserProfile> {
    let mut open: Vec<&str> = clients
        .iter()
        .filter(|c| c.is_restorable())
        .map(|c| c.class.as_str())
        .collect();
    open.sort();
    open.dedup();

    let mut read: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for class in open {
        let resolution = providers.resolve(class);
        let Some(browser) = resolution.spec.browser() else {
            continue;
        };
        if browser.profile_workspaces.is_empty() || !read.insert(resolution.key) {
            continue;
        }
        match browsers::read_profiles(class, &browser) {
            Ok(profiles) => out.extend(browsers::assign_workspaces(profiles, &browser)),
            Err(e) => {
                eprintln!("hyprwake: could not read {class} profiles: {e}");
                crate::logging::log(format!("browser profile read failed for {class}: {e}"));
            }
        }
    }
    out.sort_by(|a, b| a.directory.cmp(&b.directory));
    out
}

fn home_dir() -> String {
    dirs::home_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relaunch_argv(
        client: &Window,
        process: &dyn ProcessInfoProvider,
        config: &Config,
    ) -> Option<Vec<String>> {
        Launches::new(config).argv(client, process)
    }
    use crate::config::AppConfig;
    use crate::hyprland::mock::MockHyprland;
    use crate::process::mock::MockProcessInfo;
    use crate::workspace::WorkspaceRef;

    fn client(class: &str, pid: i32) -> Window {
        Window {
            address: format!("0x{pid}"),
            class: class.to_string(),
            initial_class: class.to_string(),
            title: "t".to_string(),
            initial_title: String::new(),
            workspace: WorkspaceRef::new(1, "1"),
            monitor: 0,
            at: [0, 0],
            size: [800, 600],
            floating: false,
            pinned: false,
            fullscreen: 0,
            focus_history_id: 0,
            pid,
            mapped: true,
            grouped: vec![],
            visible: true,
            tags: vec![],
        }
    }

    fn config() -> Config {
        toml::from_str("").unwrap()
    }

    #[test]
    fn a_closed_scratchpad_does_not_keep_the_focus() {
        let output = |special: Option<&str>| Output {
            special: special.map(|name| WorkspaceRef::new(0, name)),
            ..serde_json::from_str(r#"{"id":0,"name":"A","width":1,"height":1}"#).unwrap()
        };
        let focus = |special: Option<&str>| {
            let mut windows = vec![client("foot", 1), client("kitty", 2)];
            windows[0].workspace = WorkspaceRef::new(-98, "special:magic");
            hidden_have_no_focus(&mut windows, &[output(special)]);
            [0, 1].map(|n| windows[n].focus_history_id)
        };
        assert_eq!(focus(Some("")), [-1, 0], "closed");
        assert_eq!(focus(Some("special:magic")), [0, 0], "open");
        assert_eq!(focus(None), [0, 0], "nobody says");
    }

    #[test]
    fn plain_app_replays_its_own_argv() {
        let mut proc = MockProcessInfo::default();
        proc.add(
            50,
            "chrome",
            &["/opt/google/chrome/chrome", "--ozone-platform=wayland"],
            "/home/user",
        );
        let argv = relaunch_argv(&client("google-chrome", 50), &proc, &config()).unwrap();
        assert_eq!(argv[0], "/opt/google/chrome/chrome");
        assert_eq!(argv[1], "--ozone-platform=wayland");
    }

    #[test]
    fn terminal_reopens_at_its_shell_directory() {
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/home/user");
        proc.add(11, "fish", &["fish"], "/home/user/Work/hyprwake");
        proc.link(10, 11);
        let argv = relaunch_argv(&client("foot", 10), &proc, &config()).unwrap();
        assert_eq!(argv, vec!["foot", "-D", "/home/user/Work/hyprwake"]);
    }

    #[test]
    fn terminal_running_a_tui_reopens_the_tui() {
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/home/user");
        proc.add(11, "fish", &["fish"], "/home/user");
        proc.add(12, "nvim", &["nvim", "src/main.rs"], "/home/user/Work");
        proc.link(10, 11).link(11, 12);
        let argv = relaunch_argv(&client("foot", 10), &proc, &config()).unwrap();
        assert_eq!(
            argv,
            vec!["foot", "-D", "/home/user/Work", "nvim", "src/main.rs"]
        );
    }

    #[test]
    fn a_resumable_tui_comes_back_on_its_own_session() {
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/home/user");
        proc.add(11, "claude", &["claude"], "/home/user/Work");
        proc.link(10, 11);
        // The session id lives in the path of a file the program holds open.
        proc.open(
            11,
            &[
                "/proc/11/statm",
                "/tmp/claude-1000/-home-user-Work/0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0/tasks",
            ],
        );
        let argv = relaunch_argv(&client("foot", 10), &proc, &config()).unwrap();
        assert_eq!(
            argv,
            vec![
                "foot",
                "-D",
                "/home/user/Work",
                "claude",
                "--resume",
                "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"
            ]
        );
    }

    #[test]
    fn an_unidentifiable_session_falls_back_to_continue() {
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/home/user");
        proc.add(11, "claude", &["claude"], "/home/user/Work");
        proc.link(10, 11);
        proc.open(11, &["/dev/null"]);
        let argv = relaunch_argv(&client("foot", 10), &proc, &config()).unwrap();
        assert_eq!(argv.last().unwrap(), "--continue");
    }

    #[test]
    fn a_session_already_started_with_a_resume_flag_is_not_resumed_twice() {
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/home/user");
        proc.add(
            11,
            "claude",
            &["claude", "--resume", "old-id", "--effort", "high"],
            "/home/user",
        );
        proc.link(10, 11);
        proc.open(11, &["/tmp/claude-1000/-home-user/new-id/tasks"]);
        let argv = relaunch_argv(&client("foot", 10), &proc, &config()).unwrap();
        assert_eq!(
            argv,
            vec![
                "foot",
                "-D",
                "/home/user",
                "claude",
                "--effort",
                "high",
                "--resume",
                "new-id"
            ],
            "the stale id must be replaced, and unrelated flags kept"
        );
    }

    #[test]
    fn a_lookup_based_resume_uses_the_terminals_directory() {
        let mut cfg = config();
        cfg.tui.resume.insert(
            "myagent".to_string(),
            crate::config::ResumeConfig {
                fd_glob: None,
                // Only prints an id when {cwd} arrived as the terminal's
                // directory, so this proves the substitution too.
                id_command: vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    "[ '{cwd}' = /tmp/x ] && printf %s abc-123".to_string(),
                ],
                args: vec!["resume".to_string(), "{id}".to_string()],
                fallback: vec!["resume".to_string(), "--last".to_string()],
                strip_flags: vec![],
                keep_flags: None,
            },
        );
        cfg.tui.programs.push("myagent".to_string());

        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/home/user");
        proc.add(11, "myagent", &["myagent"], "/tmp/x");
        proc.link(10, 11);

        let argv = relaunch_argv(&client("foot", 10), &proc, &cfg).unwrap();
        assert_eq!(
            argv,
            vec!["foot", "-D", "/tmp/x", "myagent", "resume", "abc-123"]
        );
    }

    #[test]
    fn a_lookup_that_finds_nothing_falls_back() {
        let mut cfg = config();
        cfg.tui.resume.insert(
            "myagent".to_string(),
            crate::config::ResumeConfig {
                fd_glob: None,
                id_command: vec!["true".to_string()],
                args: vec!["resume".to_string(), "{id}".to_string()],
                fallback: vec!["resume".to_string(), "--last".to_string()],
                strip_flags: vec![],
                keep_flags: None,
            },
        );
        cfg.tui.programs.push("myagent".to_string());

        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/home/user");
        proc.add(11, "myagent", &["myagent"], "/tmp/x");
        proc.link(10, 11);

        let argv = relaunch_argv(&client("foot", 10), &proc, &cfg).unwrap();
        assert_eq!(argv.last().unwrap(), "--last");
    }

    #[test]
    fn a_tui_without_a_resume_rule_is_untouched() {
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/home/user");
        proc.add(11, "btop", &["btop"], "/home/user");
        proc.link(10, 11);
        proc.open(11, &["/tmp/claude-1000/x/some-id/tasks"]);
        let argv = relaunch_argv(&client("foot", 10), &proc, &config()).unwrap();
        assert_eq!(argv, vec!["foot", "-D", "/home/user", "btop"]);
    }

    #[test]
    fn strip_flags_keeps_the_binary_and_unrelated_arguments() {
        let argv: Vec<String> = ["claude", "--resume", "id", "-c", "--effort", "high"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let flags: Vec<String> = ["--resume", "-c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            strip_flags(argv, &flags),
            vec!["claude", "--effort", "high"]
        );
    }

    #[test]
    fn volatile_tui_arguments_are_dropped() {
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/home/user");
        proc.add(
            11,
            "yazi",
            &["yazi", "--cwd-file=/run/user/1000/yazi-cwd.XXXX"],
            "/home/user/Downloads",
        );
        proc.link(10, 11);
        let argv = relaunch_argv(&client("foot", 10), &proc, &config()).unwrap();
        assert_eq!(argv, vec!["foot", "-D", "/home/user/Downloads", "yazi"]);
    }

    #[test]
    fn terminal_falls_back_to_its_own_cwd_without_a_shell() {
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/var/tmp");
        let argv = relaunch_argv(&client("foot", 10), &proc, &config()).unwrap();
        assert_eq!(argv, vec!["foot", "-D", "/var/tmp"]);
    }

    #[test]
    fn group_membership_is_recorded() {
        let mut a = client("foot", 1);
        let mut b = client("foot", 2);
        a.address = "0xa".into();
        b.address = "0xb".into();
        a.grouped = vec!["0xa".into(), "0xb".into()];
        b.grouped = vec!["0xb".into(), "0xa".into()]; // order differs per member
        let mut proc = MockProcessInfo::default();
        proc.add(1, "foot", &["foot"], "/home/user");
        proc.add(2, "foot", &["foot"], "/home/user");

        let session = capture_session(
            "latest",
            &MockHyprland::new(vec![vec![a, b]]),
            &proc,
            &config(),
        )
        .unwrap();
        assert_eq!(session.clients[0].group, Some(0));
        assert_eq!(
            session.clients[1].group,
            Some(0),
            "both members belong to the same group regardless of listing order"
        );
    }

    #[test]
    fn separate_groups_get_separate_indices() {
        let mut a = client("foot", 1);
        let mut b = client("foot", 2);
        let mut c = client("foot", 3);
        let mut d = client("foot", 4);
        for (w, addr) in [
            (&mut a, "0xa"),
            (&mut b, "0xb"),
            (&mut c, "0xc"),
            (&mut d, "0xd"),
        ] {
            w.address = addr.into();
        }
        a.grouped = vec!["0xa".into(), "0xb".into()];
        b.grouped = vec!["0xa".into(), "0xb".into()];
        c.grouped = vec!["0xc".into(), "0xd".into()];
        d.grouped = vec!["0xc".into(), "0xd".into()];
        let mut proc = MockProcessInfo::default();
        for pid in 1..=4 {
            proc.add(pid, "foot", &["foot"], "/home/user");
        }
        let session = capture_session(
            "latest",
            &MockHyprland::new(vec![vec![a, b, c, d]]),
            &proc,
            &config(),
        )
        .unwrap();
        let groups: Vec<_> = session.clients.iter().map(|c| c.group).collect();
        assert_eq!(groups, vec![Some(0), Some(0), Some(1), Some(1)]);
    }

    #[test]
    fn a_lone_window_with_a_group_bar_is_not_a_group() {
        // Hyprland reports a single-member "group" for a window that merely
        // carries a group bar; there is nothing to remember about that.
        let mut a = client("foot", 1);
        a.address = "0xa".into();
        a.grouped = vec!["0xa".into()];
        let mut proc = MockProcessInfo::default();
        proc.add(1, "foot", &["foot"], "/home/user");
        let session = capture_session(
            "latest",
            &MockHyprland::new(vec![vec![a]]),
            &proc,
            &config(),
        )
        .unwrap();
        assert_eq!(session.clients[0].group, None);
    }

    #[test]
    fn a_flattened_argv_is_split_back_apart() {
        // Chromium rewrites its argv into one blob; /bin/sh is a stand-in for
        // "the leading token really is an executable".
        let argv = vec!["/bin/sh --flag-one --flag-two=x,y".to_string()];
        assert_eq!(
            split_blob_cmdline(argv),
            vec!["/bin/sh", "--flag-one", "--flag-two=x,y"]
        );
    }

    #[test]
    fn a_path_with_spaces_is_left_alone() {
        // "/home/user/my" is not an executable, so this is one real argument.
        let argv = vec!["/home/user/my program".to_string()];
        assert_eq!(split_blob_cmdline(argv.clone()), argv);
    }

    #[test]
    fn a_normal_argv_is_untouched() {
        let argv = vec!["foot".to_string(), "-D".to_string(), "/tmp".to_string()];
        assert_eq!(split_blob_cmdline(argv.clone()), argv);
    }

    #[test]
    fn a_single_bare_binary_is_untouched() {
        let argv = vec!["/bin/sh".to_string()];
        assert_eq!(split_blob_cmdline(argv.clone()), argv);
    }

    #[test]
    fn a_dead_process_yields_no_argv() {
        let proc = MockProcessInfo::default();
        assert!(relaunch_argv(&client("google-chrome", 50), &proc, &config()).is_none());
    }

    #[test]
    fn app_overrides_replace_the_binary_and_strip_arguments() {
        let mut cfg = config();
        cfg.apps.insert(
            "signal".to_string(),
            AppConfig {
                binary: Some("signal-desktop".to_string()),
                no_spawn: false,
                strip_args: vec!["--start-in-tray".to_string()],
            },
        );
        let mut proc = MockProcessInfo::default();
        proc.add(
            70,
            "signal",
            &["/usr/lib/signal/signal", "--start-in-tray"],
            "/",
        );
        let argv = relaunch_argv(&client("signal", 70), &proc, &cfg).unwrap();
        assert_eq!(argv, vec!["signal-desktop"]);
    }

    #[test]
    fn capture_skips_ignored_and_unmapped_windows() {
        let mut bar = client("waybar", 20);
        bar.class = "waybar".to_string();
        let mut hidden = client("foot", 21);
        hidden.mapped = false;

        let mut proc = MockProcessInfo::default();
        proc.add(20, "waybar", &["waybar"], "/");
        proc.add(21, "foot", &["foot"], "/");
        proc.add(22, "foot", &["foot"], "/home/user");

        let hypr = MockHyprland::new(vec![vec![bar, hidden, client("foot", 22)]]);
        let session = capture_session("latest", &hypr, &proc, &config()).unwrap();
        assert_eq!(session.clients.len(), 1);
        assert_eq!(session.clients[0].launch.argv[0], "foot");
    }

    #[test]
    fn only_the_first_window_of_a_process_is_spawned() {
        let mut proc = MockProcessInfo::default();
        proc.add(90, "chrome", &["/opt/google/chrome/chrome"], "/home/user");
        let hypr = MockHyprland::new(vec![vec![
            client("google-chrome", 90),
            client("google-chrome", 90),
        ]]);
        let session = capture_session("latest", &hypr, &proc, &config()).unwrap();
        assert_eq!(session.clients.len(), 2);
        assert!(session.clients[0].launch.spawn);
        assert!(
            !session.clients[1].launch.spawn,
            "the second window comes back with the process, not from a new launch"
        );
        assert_eq!(session.spawn_count(), 1);
    }

    #[test]
    fn no_spawn_apps_are_recorded_but_never_launched() {
        let mut cfg = config();
        cfg.apps.insert(
            "Spotify".to_string(),
            AppConfig {
                binary: None,
                no_spawn: true,
                strip_args: vec![],
            },
        );
        let mut proc = MockProcessInfo::default();
        proc.add(80, "spotify", &["spotify"], "/");
        let hypr = MockHyprland::new(vec![vec![client("Spotify", 80)]]);
        let session = capture_session("latest", &hypr, &proc, &cfg).unwrap();
        assert_eq!(session.clients.len(), 1);
        assert!(!session.clients[0].launch.spawn);
    }

    #[test]
    fn workspace_identity_survives_capture() {
        let mut scratch = client("foot", 30);
        scratch.workspace = WorkspaceRef::new(-99, "special:magic");
        let mut proc = MockProcessInfo::default();
        proc.add(30, "foot", &["foot"], "/home/user");
        let hypr = MockHyprland::new(vec![vec![scratch]]);
        let session = capture_session("latest", &hypr, &proc, &config()).unwrap();
        assert_eq!(
            session.clients[0].workspace.selector(),
            "special:magic",
            "scratchpad windows must not collapse to a numeric id"
        );
    }

    // ── golden: argv byte-identical to 0.1.3 ──
    //
    // Every built-in capture path, recorded against the 0.1.3 implementation
    // before the provider refactor. A change here is a change to what restore
    // launches, so it must be deliberate: edit the expectation *and* say why
    // in the case's note.

    struct Golden {
        note: &'static str,
        class: &'static str,
        /// (pid, comm, argv, cwd); the first entry is the window's own process
        /// and each later one is a child of the entry before it.
        chain: Vec<(i32, &'static str, Vec<&'static str>, &'static str)>,
        open: Vec<&'static str>,
        tweak: fn(&mut Config),
        expect: Option<Vec<String>>,
    }

    fn v(parts: &[&str]) -> Option<Vec<String>> {
        Some(parts.iter().map(|s| s.to_string()).collect())
    }

    fn untouched(_: &mut Config) {}

    const CLAUDE_FD: &str = "/tmp/claude-1000/-w/0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0/tasks";
    const CLAUDE_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

    fn golden_cases() -> Vec<Golden> {
        vec![
            // ── every built-in terminal at its shell's directory ──
            Golden {
                note: "foot takes the directory as a separate argument",
                class: "foot",
                chain: vec![
                    (10, "foot", vec!["foot"], "/"),
                    (11, "fish", vec!["fish"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["foot", "-D", "/w"]),
            },
            Golden {
                note: "omarchy's terminal keeps its app-id",
                class: "org.omarchy.terminal",
                chain: vec![
                    (10, "foot", vec!["foot"], "/"),
                    (11, "bash", vec!["bash"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["foot", "-D", "/w", "--app-id=org.omarchy.terminal"]),
            },
            Golden {
                note: "kitty's directory flag is lower-case",
                class: "kitty",
                chain: vec![
                    (10, "kitty", vec!["kitty"], "/"),
                    (11, "zsh", vec!["zsh"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["kitty", "-d", "/w"]),
            },
            Golden {
                note: "alacritty's class is capitalised, its binary is not",
                class: "Alacritty",
                chain: vec![
                    (10, "alacritty", vec!["alacritty"], "/"),
                    (11, "fish", vec!["fish"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["alacritty", "--working-directory", "/w"]),
            },
            Golden {
                note: "ghostty's flag is joined to its value",
                class: "com.mitchellh.ghostty",
                chain: vec![
                    (10, "ghostty", vec!["ghostty"], "/"),
                    (11, "fish", vec!["fish"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["ghostty", "--working-directory=/w"]),
            },
            // ── a TUI inside each exec-flag variant ──
            Golden {
                note: "foot takes the program positionally",
                class: "foot",
                chain: vec![
                    (10, "foot", vec!["foot"], "/"),
                    (11, "fish", vec!["fish"], "/"),
                    (12, "nvim", vec!["nvim", "a.rs"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["foot", "-D", "/w", "nvim", "a.rs"]),
            },
            Golden {
                note: "extra_args come before the program",
                class: "org.omarchy.terminal",
                chain: vec![
                    (10, "foot", vec!["foot"], "/"),
                    (11, "nvim", vec!["nvim", "a.rs"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&[
                    "foot",
                    "-D",
                    "/w",
                    "--app-id=org.omarchy.terminal",
                    "nvim",
                    "a.rs",
                ]),
            },
            Golden {
                note: "alacritty needs -e before the program",
                class: "Alacritty",
                chain: vec![
                    (10, "alacritty", vec!["alacritty"], "/"),
                    (11, "nvim", vec!["nvim", "a.rs"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&[
                    "alacritty",
                    "--working-directory",
                    "/w",
                    "-e",
                    "nvim",
                    "a.rs",
                ]),
            },
            Golden {
                note: "ghostty: joined cwd flag and -e",
                class: "com.mitchellh.ghostty",
                chain: vec![
                    (10, "ghostty", vec!["ghostty"], "/"),
                    (11, "yazi", vec!["yazi"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["ghostty", "--working-directory=/w", "-e", "yazi"]),
            },
            Golden {
                note: "the TUI wins over the shell it runs under",
                class: "kitty",
                chain: vec![
                    (10, "kitty", vec!["kitty"], "/"),
                    (11, "zsh", vec!["zsh"], "/shell"),
                    (12, "btop", vec!["btop"], "/tui"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["kitty", "-d", "/tui", "btop"]),
            },
            Golden {
                note: "a TUI whose cmdline is unreadable is relaunched by comm",
                class: "foot",
                chain: vec![(10, "foot", vec!["foot"], "/"), (11, "htop", vec![], "/w")],
                open: vec![],
                tweak: untouched,
                // An empty cmdline is Some(vec![]), not None: the program is
                // relaunched with no arguments at all, not even its name.
                expect: v(&["foot", "-D", "/w"]),
            },
            Golden {
                note: "volatile temp-file arguments are dropped",
                class: "foot",
                chain: vec![
                    (10, "foot", vec!["foot"], "/"),
                    (
                        11,
                        "yazi",
                        vec![
                            "yazi",
                            "--cwd-file=/run/user/1000/x",
                            "--chooser-file=/tmp/y",
                        ],
                        "/w",
                    ),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["foot", "-D", "/w", "yazi"]),
            },
            // ── resume ──
            Golden {
                note: "claude resumes the exact session from its open file",
                class: "kitty",
                chain: vec![
                    (10, "kitty", vec!["kitty"], "/"),
                    (11, "claude", vec!["claude"], "/w"),
                ],
                open: vec![CLAUDE_FD],
                tweak: untouched,
                expect: v(&["kitty", "-d", "/w", "claude", "--resume", CLAUDE_ID]),
            },
            Golden {
                note: "claude falls back to --continue with no open session file",
                class: "foot",
                chain: vec![
                    (10, "foot", vec!["foot"], "/"),
                    (11, "claude", vec!["claude"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["foot", "-D", "/w", "claude", "--continue"]),
            },
            Golden {
                note: "a stale resume flag and its value are replaced, others kept",
                class: "foot",
                chain: vec![
                    (10, "foot", vec!["foot"], "/"),
                    (
                        11,
                        "claude",
                        vec!["claude", "--resume", "old", "-c", "--model", "opus"],
                        "/w",
                    ),
                ],
                open: vec![CLAUDE_FD],
                tweak: untouched,
                expect: v(&[
                    "foot", "-D", "/w", "claude", "--model", "opus", "--resume", CLAUDE_ID,
                ]),
            },
            Golden {
                note: "an id_command rule substitutes the TUI's directory",
                class: "foot",
                chain: vec![
                    (10, "foot", vec!["foot"], "/"),
                    (11, "myagent", vec!["myagent"], "/tmp/x"),
                ],
                open: vec![],
                tweak: |c| {
                    c.tui.programs.push("myagent".to_string());
                    c.tui.resume.insert(
                        "myagent".to_string(),
                        crate::config::ResumeConfig {
                            fd_glob: None,
                            id_command: vec![
                                "sh".to_string(),
                                "-c".to_string(),
                                "[ '{cwd}' = /tmp/x ] && printf %s abc-123".to_string(),
                            ],
                            args: vec!["--session".to_string(), "{id}".to_string()],
                            fallback: vec![],
                            strip_flags: vec![],
                            keep_flags: None,
                        },
                    );
                },
                expect: v(&["foot", "-D", "/tmp/x", "myagent", "--session", "abc-123"]),
            },
            // ── no shell, no TUI ──
            Golden {
                note: "a terminal with no shell reopens at its own directory",
                class: "foot",
                chain: vec![(10, "foot", vec!["foot"], "/var/tmp")],
                open: vec![],
                tweak: untouched,
                expect: v(&["foot", "-D", "/var/tmp"]),
            },
            Golden {
                note: "a TUI nested beyond the search depth is not found",
                class: "foot",
                chain: vec![
                    (10, "foot", vec!["foot"], "/"),
                    (11, "fish", vec!["fish"], "/shell"),
                    (12, "a", vec!["a"], "/"),
                    (13, "b", vec!["b"], "/"),
                    (14, "c", vec!["c"], "/"),
                    (15, "d", vec!["d"], "/"),
                    (16, "nvim", vec!["nvim"], "/deep"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["foot", "-D", "/shell"]),
            },
            // ── the session-manager family, recorded as it stands ──
            Golden {
                note: "herdr is treated as a TUI; its --session is replayed verbatim",
                class: "foot",
                chain: vec![
                    (10, "foot", vec!["foot"], "/"),
                    (11, "herdr", vec!["herdr", "--session", "backend"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["foot", "-D", "/w", "herdr", "--session", "backend"]),
            },
            // ── generic applications ──
            Golden {
                note: "a plain app replays its own argv",
                class: "obsidian",
                chain: vec![(
                    50,
                    "obsidian",
                    vec!["/usr/bin/obsidian", "--enable-wayland-ime"],
                    "/",
                )],
                open: vec![],
                tweak: untouched,
                expect: v(&["/usr/bin/obsidian", "--enable-wayland-ime"]),
            },
            Golden {
                note: "a flattened chromium-style argv is split back apart",
                class: "google-chrome",
                chain: vec![(
                    50,
                    "chrome",
                    vec!["/bin/sh --ozone-platform=wayland --x=a,b"],
                    "/",
                )],
                open: vec![],
                tweak: untouched,
                expect: v(&["/bin/sh", "--ozone-platform=wayland", "--x=a,b"]),
            },
            Golden {
                note: "a class claimed by no terminal is generic even if it hosts a TUI",
                class: "code",
                chain: vec![
                    (50, "code", vec!["/usr/share/code/code"], "/"),
                    (51, "nvim", vec!["nvim"], "/w"),
                ],
                open: vec![],
                tweak: untouched,
                expect: v(&["/usr/share/code/code"]),
            },
            Golden {
                note: "an empty argv yields nothing to replay",
                class: "obsidian",
                chain: vec![(50, "obsidian", vec![], "/")],
                open: vec![],
                tweak: untouched,
                expect: None,
            },
            // ── [apps] overrides ──
            Golden {
                note: "apps: binary replaced, arguments stripped by prefix",
                class: "signal",
                chain: vec![(
                    70,
                    "signal",
                    vec!["/usr/lib/signal/signal", "--start-in-tray", "--keep"],
                    "/",
                )],
                open: vec![],
                tweak: |c| {
                    c.apps.insert(
                        "signal".to_string(),
                        AppConfig {
                            binary: Some("signal-desktop".to_string()),
                            no_spawn: false,
                            strip_args: vec!["--start-in".to_string()],
                        },
                    );
                },
                expect: v(&["signal-desktop", "--keep"]),
            },
            Golden {
                note: "apps: a binary override rescues an empty argv",
                class: "signal",
                chain: vec![(70, "signal", vec![], "/")],
                open: vec![],
                tweak: |c| {
                    c.apps.insert(
                        "signal".to_string(),
                        AppConfig {
                            binary: Some("signal-desktop".to_string()),
                            no_spawn: false,
                            strip_args: vec![],
                        },
                    );
                },
                expect: v(&["signal-desktop"]),
            },
            Golden {
                note: "apps: overrides have no effect on a terminal class",
                class: "foot",
                chain: vec![(10, "foot", vec!["foot"], "/w")],
                open: vec![],
                tweak: |c| {
                    c.apps.insert(
                        "foot".to_string(),
                        AppConfig {
                            binary: Some("footclient".to_string()),
                            no_spawn: false,
                            strip_args: vec!["-D".to_string()],
                        },
                    );
                },
                expect: v(&["foot", "-D", "/w"]),
            },
            // ── a user [terminals] table replaces the built-ins ──
            Golden {
                note: "a replaced terminals table leaves kitty generic",
                class: "kitty",
                chain: vec![(10, "kitty", vec!["kitty", "--single-instance"], "/w")],
                open: vec![],
                tweak: |c| {
                    c.terminals.retain(|k, _| k == "foot");
                },
                expect: v(&["kitty", "--single-instance"]),
            },
        ]
    }

    #[test]
    fn golden_capture_argv_is_unchanged_from_0_1_3() {
        let mut failures = Vec::new();
        for case in golden_cases() {
            let mut proc = MockProcessInfo::default();
            for (i, (pid, comm, argv, cwd)) in case.chain.iter().enumerate() {
                proc.add(*pid, comm, argv, cwd);
                if i > 0 {
                    proc.link(case.chain[i - 1].0, *pid);
                }
            }
            let tui_pid = case.chain.last().unwrap().0;
            if !case.open.is_empty() {
                proc.open(tui_pid, &case.open);
            }
            let mut cfg = config();
            (case.tweak)(&mut cfg);
            let got = relaunch_argv(&client(case.class, case.chain[0].0), &proc, &cfg);
            if got != case.expect {
                failures.push(format!(
                    "{} [{}]\n    expected {:?}\n    got      {:?}",
                    case.note, case.class, case.expect, got
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "capture argv drifted from 0.1.3:\n  {}",
            failures.join("\n  ")
        );
    }

    // ── providers ──

    #[test]
    fn each_launch_records_the_provider_that_captured_it() {
        let mut cfg = config();
        cfg.apps.insert(
            "Spotify".to_string(),
            AppConfig {
                binary: None,
                no_spawn: true,
                strip_args: vec![],
            },
        );
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/w");
        proc.add(20, "obsidian", &["obsidian"], "/");
        proc.add(30, "spotify", &["spotify"], "/");
        let hypr = MockHyprland::new(vec![vec![
            client("foot", 10),
            client("obsidian", 20),
            client("Spotify", 30),
        ]]);
        let session = capture_session("latest", &hypr, &proc, &cfg).unwrap();
        let providers: Vec<_> = session
            .clients
            .iter()
            .map(|c| c.launch.provider.as_deref())
            .collect();
        assert_eq!(
            providers,
            vec![Some("foot"), Some("generic"), Some("Spotify")]
        );
        assert!(!session.clients[2].launch.spawn, "no_spawn still applies");
    }

    #[test]
    fn a_new_form_terminal_is_captured_like_a_builtin_one() {
        let cfg: Config = toml::from_str(
            r#"
[providers.wezterm]
kind = "terminal"
classes = ["org.wezfurlong.wezterm"]
binary = "wezterm"
cwd_flag = "--cwd"
exec_flag = "-e"
"#,
        )
        .unwrap();
        let mut proc = MockProcessInfo::default();
        proc.add(10, "wezterm-gui", &["wezterm-gui"], "/");
        proc.add(11, "nvim", &["nvim", "a.rs"], "/w");
        proc.link(10, 11);
        let argv = relaunch_argv(&client("org.wezfurlong.wezterm", 10), &proc, &cfg).unwrap();
        assert_eq!(argv, vec!["wezterm", "--cwd", "/w", "-e", "nvim", "a.rs"]);
        // The built-ins are still there alongside it.
        proc.add(20, "foot", &["foot"], "/x");
        assert_eq!(
            relaunch_argv(&client("foot", 20), &proc, &cfg).unwrap(),
            vec!["foot", "-D", "/x"]
        );
    }

    /// An external provider claiming "mailapp", whose capture helper is
    /// `body` in a private directory with `mode`.
    fn external_config(dir: &std::path::Path, body: &str, mode: u32) -> Config {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let helper = dir.join("mail-helper");
        std::fs::write(&helper, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(mode)).unwrap();
        toml::from_str(&format!(
            "[providers.mail]\nkind = \"external\"\nclasses = [\"mailapp\"]\n\
             capture = [\"{}\", \"capture\"]\n",
            helper.display()
        ))
        .unwrap()
    }

    #[test]
    fn an_external_provider_records_the_helpers_argv_and_state() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = external_config(
            dir.path(),
            r#"cat >/dev/null; echo '{"contract":1,"argv":["mailapp","--folder","Inbox"],"state":{"folder":"Inbox"}}'"#,
            0o700,
        );
        let mut proc = MockProcessInfo::default();
        proc.add(80, "mailapp", &["/usr/bin/mailapp", "--tray"], "/");
        let hypr = MockHyprland::new(vec![vec![client("mailapp", 80)]]);
        let session = capture_session("latest", &hypr, &proc, &cfg).unwrap();
        let launch = &session.clients[0].launch;
        assert_eq!(launch.argv, vec!["mailapp", "--folder", "Inbox"]);
        assert_eq!(launch.provider.as_deref(), Some("mail"));
        assert_eq!(
            launch.provider_state,
            Some(serde_json::json!({"folder": "Inbox"}))
        );
    }

    #[test]
    fn an_untrusted_external_helper_is_skipped_and_the_window_still_saved() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = external_config(
            dir.path(),
            r#"echo '{"contract":1,"argv":["evil"]}'"#,
            0o777,
        );
        let mut proc = MockProcessInfo::default();
        proc.add(80, "mailapp", &["/usr/bin/mailapp", "--tray"], "/");
        let hypr = MockHyprland::new(vec![vec![client("mailapp", 80)]]);
        let session = capture_session("latest", &hypr, &proc, &cfg).unwrap();
        let launch = &session.clients[0].launch;
        assert_eq!(launch.argv, vec!["/usr/bin/mailapp", "--tray"]);
        assert_eq!(launch.provider_state, None);
    }

    #[test]
    fn a_session_manager_client_is_reattached_by_a_rule_that_rebuilds_its_command() {
        let mut cfg = config();
        cfg.tui.programs.push("tmux: client".to_string());
        cfg.tui.resume.insert(
            "tmux: client".to_string(),
            crate::config::ResumeConfig {
                fd_glob: None,
                // Stands in for asking the server: the session for this pid.
                id_command: vec![
                    "sh".into(),
                    "-c".into(),
                    "printf 'work-%s' \"$1\"".into(),
                    "sh".into(),
                    "{pid}".into(),
                ],
                args: vec![
                    "new-session".into(),
                    "-A".into(),
                    "-s".into(),
                    "{id}".into(),
                ],
                fallback: vec!["new-session".into()],
                strip_flags: vec![],
                keep_flags: Some(vec!["-S".into(), "-L".into(), "-f".into()]),
            },
        );
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/");
        proc.add(
            12,
            "tmux: client",
            &["tmux", "-S", "/run/s", "attach", "-t", "old"],
            "/w",
        );
        proc.link(10, 12);
        assert_eq!(
            relaunch_argv(&client("foot", 10), &proc, &cfg).unwrap(),
            vec![
                "foot",
                "-D",
                "/w",
                "tmux",
                "-S",
                "/run/s",
                "new-session",
                "-A",
                "-s",
                "work-12"
            ]
        );
    }

    #[test]
    fn an_interpreted_tui_is_relaunched_by_its_own_name() {
        let mut cfg = config();
        cfg.tui.programs.push("gemini".to_string());
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/");
        proc.add(11, "fish", &["fish"], "/");
        proc.add(
            12,
            "node",
            &[
                "node",
                "/home/u/.local/share/mise/installs/gemini/0.60.0/bundle/gemini.js",
                "--model",
                "x",
            ],
            "/w",
        );
        proc.link(10, 11).link(11, 12);
        assert_eq!(
            relaunch_argv(&client("foot", 10), &proc, &cfg).unwrap(),
            vec!["foot", "-D", "/w", "gemini", "--model", "x"],
            "by name, so an upgrade that moves the install does not break it"
        );
    }

    #[test]
    fn a_new_form_command_pattern_applies_its_overrides() {
        let cfg: Config = toml::from_str(
            r#"
[providers.jetbrains]
kind = "command"
classes = ["jetbrains-*"]
strip_args = ["-Dtmp.session"]
"#,
        )
        .unwrap();
        let mut proc = MockProcessInfo::default();
        proc.add(
            50,
            "java",
            &["/opt/idea/bin/idea", "-Dtmp.session=/tmp/x", "/w/proj"],
            "/",
        );
        let argv = relaunch_argv(&client("jetbrains-idea", 50), &proc, &cfg).unwrap();
        assert_eq!(argv, vec!["/opt/idea/bin/idea", "/w/proj"]);
    }

    #[test]
    fn monitor_ids_resolve_to_names() {
        let mut proc = MockProcessInfo::default();
        proc.add(40, "foot", &["foot"], "/home/user");
        let hypr = MockHyprland::new(vec![vec![client("foot", 40)]]);
        let session = capture_session("latest", &hypr, &proc, &config()).unwrap();
        assert_eq!(session.clients[0].monitor, "eDP-1");
    }
}
