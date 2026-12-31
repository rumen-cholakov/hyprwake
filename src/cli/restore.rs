//! `restore`, `undo`, and the contexts: `open`, `close`, `switch`.

use super::{fail, print_json, session_name, sessions, PARTLY};
use hyprwake::choose::{self, Choice, Reason};
use hyprwake::compositor::{current, Window};
use hyprwake::config::Config;
use hyprwake::hooks::{self, Event};
use hyprwake::logging::{log, state_dir};
use hyprwake::process::RealProcessInfo;
use hyprwake::restore::{prepare, RestoreOptions, RestoreReport};
use hyprwake::save::{perform_save, SaveOptions};
use hyprwake::session::{load_session, parse_max_age, save_session, Session, PRERESTORE, PREVIOUS};
use hyprwake::text::{ago, count};
use hyprwake::{awaited, context, crashloop, history, notify, runlock, skip, undo, worktree};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Topology {
    /// Fit the session to whatever monitors are attached ([monitors] config)
    Adapt,
    /// Only onto the monitors it was saved on
    Saved,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ReasonArg {
    Boot,
    Crash,
    Manual,
    Update,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

#[derive(clap::Args)]
pub struct RestoreArgs {
    /// Session name (default: the configured default session)
    name: Option<String>,
    /// Print what would happen, dispatch nothing; -v shows each dispatch
    #[arg(short, long)]
    dry_run: bool,
    /// Report as JSON what became of each window; with --dry-run, the plan
    #[arg(long)]
    json: bool,
    /// Go back to how it was at a time: 17:00, "yesterday 17:00", 2h
    #[arg(long, value_name = "TIME")]
    at: Option<String>,
    /// Skip the restore when the session is older than this (30m, 24h, 7d)
    #[arg(long)]
    max_age: Option<String>,
    /// Restore even though windows are already open
    #[arg(short, long)]
    force: bool,
    /// Open only what is missing, leaving open windows alone
    #[arg(long)]
    missing_only: bool,
    /// Reopen just this, if it is not open: a window class or a workspace.
    /// Can be given several times
    #[arg(long, value_name = "WHAT")]
    only: Vec<String>,
    /// Launch nothing: put the windows already open back where they were
    #[arg(long, conflicts_with_all = ["missing_only", "force"])]
    layout_only: bool,
    /// `saved`: refuse unless the monitors it was saved on are attached,
    /// and rebuild that layout exactly
    #[arg(long, value_enum, default_value_t = Topology::Adapt)]
    topology: Topology,
    /// Why it runs, for hooks. Anything but `manual` is unattended: it can be
    /// skipped or vetoed, and reports by notification. Default: `boot` with
    /// --max-age, `manual` without
    #[arg(long, value_enum)]
    reason: Option<ReasonArg>,
    /// Restore nothing now; skip the next unattended restore, once
    #[arg(
        long,
        value_enum,
        value_name = "on|off",
        num_args = 0..=1,
        default_missing_value = "on",
        exclusive = true
    )]
    skip_next: Option<OnOff>,
}

pub fn restore(args: RestoreArgs, config: &Config, dir: &Path, verbose: bool) -> ExitCode {
    let state = state_dir();
    if let Some(on) = args.skip_next {
        return match skip::set(&state, on == OnOff::On) {
            Ok(()) if on == OnOff::On => {
                println!("The next restore at login will be skipped, once.");
                ExitCode::SUCCESS
            }
            Ok(()) => {
                println!("The next restore at login will run.");
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        };
    }
    let reason = match args.reason {
        Some(ReasonArg::Boot) => Reason::Boot,
        Some(ReasonArg::Crash) => Reason::Crash,
        Some(ReasonArg::Update) => Reason::Update,
        Some(ReasonArg::Manual) => Reason::Manual,
        None if args.max_age.is_some() => Reason::Boot,
        None => Reason::Manual,
    };
    let run = Run {
        config,
        dir,
        reason,
        keep_copy: !args.layout_only,
        json: args.json,
    };
    if reason.unattended() && !args.dry_run && skip::take(&state) {
        return run.declined("Not restored, as you asked with --skip-next.");
    }

    let is_default = args.name.is_none();
    let name = session_name(args.name, config);
    let choice = match &args.at {
        Some(at) => sessions::load(&name, Some(at), dir).map(|session| Choice {
            note: Some(format!("'{name}' as it was {}:", ago(session.created_at))),
            session,
        }),
        None => choose::session(
            &name,
            reason,
            is_default,
            current().instance().as_deref(),
            dir,
        )
        .map_err(|e| match e {
            hyprwake::session::SessionError::NotFound(_) if is_default => {
                format!("no session '{name}' and no autosaves to fall back on.")
            }
            hyprwake::session::SessionError::NotFound(_) => {
                format!("no session '{name}'; `hyprwake list` shows what there is.")
            }
            e => e.to_string(),
        }),
    };
    let session = match choice {
        Ok(Choice { session, note }) => {
            // JSON is the whole of the output.
            if let Some(note) = note.filter(|_| !args.json) {
                println!("{note}");
            }
            session
        }
        Err(e) => return fail(e),
    };
    if let Some(limit) = &args.max_age {
        match parse_max_age(limit) {
            Ok(limit) => {
                if let Some(why) = choose::too_old(&session, limit) {
                    // By the time you read this, the watcher will have saved
                    // over the default. Set aside now, so that the name given
                    // is good whenever it is used.
                    let mut kept = session;
                    if kept.name == config.general.default_session && !args.dry_run {
                        kept.name = PREVIOUS.to_string();
                        if let Err(e) = save_session(&kept, dir) {
                            return run.failed(format!("{why}, and it could not be kept: {e}"));
                        }
                    }
                    return run.declined(&format!(
                        "Not restored: {why}. `hyprwake restore {}` opens it anyway.",
                        kept.name
                    ));
                }
            }
            Err(e) => return fail(e),
        }
    }
    let opts = RestoreOptions {
        dry_run: args.dry_run,
        verbose,
        force: args.force,
        // A few windows of a session are wanted beside what is open.
        missing_only: args.missing_only || (!args.only.is_empty() && !args.force),
        only: args.only,
        layout_only: args.layout_only,
        saved_topology: args.topology == Topology::Saved,
    };
    if !session.clients.iter().any(|c| opts.wants(c))
        && !session
            .browser_profiles
            .iter()
            .any(|p| opts.wants_profile(p))
        && !opts.only.is_empty()
    {
        return fail(format!(
            "'{}' has no window and no workspace called {}.",
            session.name,
            opts.only.join(" or ")
        ));
    }
    run.go(&session, &opts)
}

/// Everything around a restore that is not the restore.
struct Run<'a> {
    config: &'a Config,
    dir: &'a Path,
    reason: Reason,
    /// Whether to keep what is restored as [`PRERESTORE`].
    keep_copy: bool,
    json: bool,
}

impl Run<'_> {
    /// An unattended restore that does not happen, said where it is seen.
    fn declined(&self, why: &str) -> ExitCode {
        if self.json {
            let _ = print_json(&serde_json::json!({ "declined": why }), true);
        } else {
            println!("{why}");
        }
        log(format!("restore ({}): {why}", self.reason.label()));
        if self.reason.unattended() && self.config.restore.notify {
            notify::send("Session not restored", why);
        }
        ExitCode::SUCCESS
    }

    fn failed(&self, why: impl std::fmt::Display) -> ExitCode {
        if self.reason.unattended() && self.config.restore.notify {
            notify::send("Session not restored", &why.to_string());
        }
        fail(why)
    }

    fn go(&self, session: &Session, opts: &RestoreOptions) -> ExitCode {
        if opts.dry_run {
            return match prepare(session, current(), self.config, opts) {
                Ok(prepared) if self.json => print_json(&prepared.plan, true),
                Ok(prepared) => {
                    print_dry_run(&prepared.render(opts), opts);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            };
        }
        // Held until this returns.
        let _lock = match runlock::acquire(&state_dir()) {
            Ok(Some(lock)) => lock,
            Ok(None) => return fail("another restore is still running."),
            Err(e) => return fail(format!("could not lock out other restores: {e}")),
        };
        if self.reason.unattended() {
            if let Err(why) = crashloop::check(&state_dir(), chrono::Utc::now()) {
                return self.declined(&why);
            }
        }
        let vars = [
            ("SESSION", session.name.as_str()),
            ("REASON", self.reason.label()),
        ];
        if let Err(why) = hooks::run(&self.config.hooks, Event::PreRestore, &vars) {
            if self.reason.unattended() {
                return self.declined(&format!("Not restored: the pre_restore hook {why}."));
            }
            eprintln!("hyprwake: pre_restore hook {why}; restoring anyway, as you asked");
        }
        let prepared = match prepare(session, current(), self.config, opts) {
            Ok(prepared) => prepared,
            Err(e) => return self.failed(e),
        };
        // Keep what is about to be restored. `hyprwake watch` saves over
        // `latest` seconds after the restored desktop settles, so without
        // this a restore that came back wrong also destroys the only record
        // of what was right. Only now that it is certain to go ahead: a
        // refused one must not replace that record either.
        if self.keep_copy && session.name != PRERESTORE {
            let mut kept = session.clone();
            kept.name = PRERESTORE.to_string();
            if let Err(e) = save_session(&kept, self.dir) {
                eprintln!("hyprwake: could not keep a copy as '{PRERESTORE}': {e}");
            }
        }
        let mut report = prepared.run(current(), self.config, opts);
        let awaited = std::mem::take(&mut report.awaited);
        let late = if opts.layout_only { vec![] } else { awaited };
        awaited::leave(&state_dir(), current().instance(), late, chrono::Utc::now());
        let (headline, notes) = summary(&report, opts);
        if self.json {
            let outcome = serde_json::json!({
                "session": session.name,
                "complete": report.complete(),
                "summary": headline,
                "notes": notes,
                "windows": report.windows,
                "layouts": report.layouts,
            });
            let _ = print_json(&outcome, true);
        } else {
            for line in &report.details {
                println!("{line}");
            }
            println!("Restored '{}': {headline}", session.name);
            for note in &notes {
                println!("  {note}");
            }
        }
        if self.reason.unattended() && self.config.restore.notify {
            let mut body = vec![headline];
            body.extend(notes);
            notify::send("Session restored", &body.join("\n"));
        }
        let _ = hooks::run(&self.config.hooks, Event::PostRestore, &vars);
        if report.complete() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(PARTLY)
        }
    }
}

/// How a restore went: a headline of what happened, and a note for each
/// thing that did not simply work.
fn summary(r: &RestoreReport, opts: &RestoreOptions) -> (String, Vec<String>) {
    let mut parts = Vec::new();
    if !opts.layout_only {
        parts.push(format!("{} launched", count(r.spawned, "window")));
    }
    if r.placed > 0 || opts.layout_only {
        parts.push(format!("{} moved into place", r.placed));
    }
    if r.already_open > 0 {
        parts.push(if opts.layout_only {
            format!("{} already there", r.already_open)
        } else {
            format!("{} already open", r.already_open)
        });
    }
    for (n, what) in [
        (r.failed, "failed"),
        (r.unmatched, "never appeared"),
        (r.not_open, "not open"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {what}"));
        }
    }
    let mut notes = Vec::new();
    if r.layouts_rebuilt > 0 {
        notes.push(format!(
            "{} put back",
            count(r.layouts_rebuilt, "workspace layout")
        ));
    }
    if r.layouts_abandoned > 0 {
        notes.push(format!(
            "{} not put back",
            count(r.layouts_abandoned, "workspace layout")
        ));
    }
    if r.groups_regrouped > 0 {
        notes.push(format!(
            "{} rebuilt as groups",
            count(r.groups_regrouped, "window group")
        ));
    }
    if r.groups_unrestored > 0 {
        notes.push(format!(
            "{} left as separate windows",
            count(r.groups_unrestored, "window group")
        ));
    }
    if r.guessed > 0 {
        notes.push(format!(
            "{} matched by saved order alone, among windows nothing else told apart; \
             `--verbose` names them",
            count(r.guessed, "window")
        ));
    }
    (parts.join(", "), notes)
}

fn print_dry_run(report: &RestoreReport, opts: &RestoreOptions) {
    for line in &report.details {
        println!("{line}");
    }
    println!();
    if opts.layout_only {
        println!(
            "Nothing would be launched; {} already in place, {} not open.",
            count(report.already_open, "window"),
            report.not_open
        );
    } else {
        println!("{} would be launched.", count(report.spawned, "window"));
    }
    if !opts.verbose {
        println!("`--verbose` shows the dispatches behind this.");
    }
}

#[derive(clap::Args)]
pub struct UndoArgs {
    /// How far back to look
    #[arg(long, value_name = "AGE", default_value = "10m")]
    within: String,
    /// Print what would be reopened
    #[arg(short, long)]
    dry_run: bool,
}

pub fn undo(args: UndoArgs, config: &Config, dir: &Path, verbose: bool) -> ExitCode {
    let within = match parse_max_age(&args.within) {
        Ok(within) => within,
        Err(e) => return fail(e),
    };
    let live = match current().windows() {
        Ok(live) => live,
        Err(e) => return fail(e),
    };
    let closed = current().instance().and_then(|instance| {
        undo::closed_since(
            &history::dir_for(dir),
            &config.general.default_session,
            &instance,
            &live,
            chrono::Utc::now() - within,
        )
    });
    let Some(session) = closed else {
        println!(
            "Nothing the watcher saw was closed in the last {}.",
            args.within
        );
        return ExitCode::SUCCESS;
    };
    let run = Run {
        config,
        dir,
        reason: Reason::Manual,
        keep_copy: false,
        json: false,
    };
    run.go(
        &session,
        &RestoreOptions {
            force: true,
            dry_run: args.dry_run,
            verbose,
            ..Default::default()
        },
    )
}

#[derive(clap::Args)]
pub struct OpenArgs {
    /// A session saved with `hyprwake save NAME --workspace …`; for `switch`,
    /// `-` is the one that was open before
    name: String,
    /// The directory `{project}` stands for in a template
    #[arg(long, value_name = "DIR")]
    project: Option<PathBuf>,
    /// Open a template for a git branch: in the worktree that has it, which is
    /// made beside the project if there is none
    #[arg(long, value_name = "NAME")]
    branch: Option<String>,
    /// Print what would happen, dispatch nothing
    #[arg(short, long)]
    dry_run: bool,
    /// Report as JSON what became of each window; with --dry-run, the plan
    #[arg(long)]
    json: bool,
}

pub fn open(args: OpenArgs, config: &Config, dir: &Path, verbose: bool) -> ExitCode {
    let session = match load_session(&args.name, dir) {
        Ok(session) => session,
        Err(e) => return fail(e),
    };
    let project = match args.project.map(|p| p.canonicalize()).transpose() {
        Ok(project) => project,
        Err(e) => return fail(format!("--project: {e}")),
    };
    let project = match (
        &args.branch,
        project.or_else(|| context::project(&session, &super::home())),
    ) {
        (None, project) => project,
        (Some(_), None) => {
            return fail(format!(
                "'{}' is no template; save one with `hyprwake save NAME --project DIR`.",
                args.name
            ))
        }
        (Some(branch), Some(project)) => match worktree::for_branch(&project, branch, args.dry_run)
        {
            Ok((path, new)) => {
                if new && !args.json {
                    let did = if args.dry_run { "would be" } else { "is" };
                    println!("{branch} {did} checked out in {}", path.display());
                }
                Some(path)
            }
            Err(e) => return fail(format!("--branch {branch}: {e}")),
        },
    };
    let session = context::expand(session, project.as_deref(), &super::home());
    let run = Run {
        config,
        dir,
        reason: Reason::Manual,
        keep_copy: false,
        json: args.json,
    };
    let opts = RestoreOptions {
        missing_only: true,
        dry_run: args.dry_run,
        verbose,
        ..Default::default()
    };
    let is_context = !session.scope.is_empty();
    let code = run.go(&session, &opts);
    // Some of it is enough for it to be the one that is open.
    if is_context && !args.dry_run && code != ExitCode::FAILURE {
        context::set_current(&state_dir(), Some(&args.name));
    }
    code
}

#[derive(clap::Args)]
pub struct CloseArgs {
    /// The context to close (default: the one last opened)
    #[arg(conflicts_with = "all")]
    name: Option<String>,
    /// Close every window, before a shutdown: programs that keep their state
    /// on a clean exit get one. The session is saved first
    #[arg(long)]
    all: bool,
    /// Leave the stored context as it is, rather than saving it as it is now
    #[arg(long, conflicts_with = "all")]
    discard: bool,
    /// Even if something is still running in one of its terminals
    #[arg(short, long)]
    force: bool,
    /// How long to wait for the windows to go
    #[arg(long, value_name = "SECONDS", default_value_t = 10)]
    timeout: u64,
}

pub fn close(args: CloseArgs, config: &Config, dir: &Path) -> ExitCode {
    let live = match current().windows() {
        Ok(live) => live,
        Err(e) => return fail(e),
    };
    let patience = Duration::from_secs(args.timeout);
    if args.all {
        return close_all(&live, patience, config, dir);
    }
    let state = state_dir();
    let Some(name) = args.name.or_else(|| context::current(&state)) else {
        return fail("no context is open; name one, or use --all.");
    };
    let how = How {
        patience,
        discard: args.discard,
        force: args.force,
    };
    close_context(&name, &live, &how, config, dir)
}

fn close_all(live: &[Window], patience: Duration, config: &Config, dir: &Path) -> ExitCode {
    let windows: Vec<&Window> = live
        .iter()
        .filter(|w| w.is_restorable() && !config.is_ignored(&w.class))
        .collect();
    if windows.is_empty() {
        println!("Nothing is open.");
        return ExitCode::SUCCESS;
    }
    let name = &config.general.default_session;
    // What is open now is the session, however much more the stored one has.
    // Unless this was run a moment ago and some windows stayed to ask about
    // unsaved work: then these are only what is left of it.
    let again = runlock::saves_held(&state_dir());
    let opts = SaveOptions {
        force: !again,
        ending: again,
        ..Default::default()
    };
    if let Err(e) = perform_save(name, dir, config, current(), &RealProcessInfo, &opts) {
        return fail(format!("nothing closed, because saving failed: {e}"));
    }
    // Long enough for a shutdown to follow, short enough that a desktop
    // carried on with is saved again soon.
    if let Err(e) = runlock::hold_saves(&state_dir(), patience.as_secs() + 60) {
        return fail(format!(
            "nothing closed, because the watcher could not be told: {e}"
        ));
    }
    let others = context::end_browsers(&windows, config);
    finish_close(&others, &windows, patience)
}

/// How to close a context.
struct How {
    patience: Duration,
    discard: bool,
    force: bool,
}

fn close_context(name: &str, live: &[Window], how: &How, config: &Config, dir: &Path) -> ExitCode {
    let stored = match load_session(name, dir) {
        Ok(stored) => stored,
        Err(e) => return fail(e),
    };
    if stored.scope.is_empty() {
        return fail(format!(
            "'{name}' is a whole desktop, not a context; save one with \
             `hyprwake save NAME --workspace N`."
        ));
    }
    let mut windows = context::within_scope(&stored, live);
    windows.retain(|w| !config.contexts.keep.contains(&w.class));
    if windows.is_empty() {
        println!("Nothing of '{name}' is open.");
        context::set_current(&state_dir(), None);
        return ExitCode::SUCCESS;
    }
    let busy = context::busy(&windows, &RealProcessInfo, config);
    if !busy.is_empty() && !how.force {
        return fail(format!(
            "nothing closed, because something is still running; --force closes it anyway:\n  {}",
            busy.join("\n  ")
        ));
    }
    // A template describes any project, not the one it was opened for.
    if !how.discard && stored.project.is_none() {
        let captured =
            hyprwake::capture::capture_session(name, current(), &RealProcessInfo, config);
        let kept = captured
            .map_err(|e| e.to_string())
            .map(|now| context::scoped(now, &stored.scope))
            .and_then(|now| save_session(&now, dir).map_err(|e| e.to_string()));
        if let Err(e) = kept {
            return fail(format!("nothing closed, because saving failed: {e}"));
        }
    }
    let code = finish_close(&windows, &windows, how.patience);
    if code == ExitCode::SUCCESS {
        context::set_current(&state_dir(), None);
    }
    code
}

fn finish_close(asked: &[&Window], windows: &[&Window], patience: Duration) -> ExitCode {
    let left = context::ask_and_wait(current(), asked, windows, patience);
    println!("Closed {}.", count(windows.len() - left.len(), "window"));
    if left.is_empty() {
        return ExitCode::SUCCESS;
    }
    fail(format!(
        "still open, perhaps asking about something unsaved: {}",
        left.join(", ")
    ))
}

#[derive(clap::Args)]
pub struct SwitchArgs {
    #[command(flatten)]
    open: OpenArgs,
    /// Even if something is still running in a terminal of the open one
    #[arg(short, long)]
    force: bool,
}

pub fn switch(args: SwitchArgs, config: &Config, dir: &Path, verbose: bool) -> ExitCode {
    let SwitchArgs {
        open: mut args,
        force,
    } = args;
    if args.name == "-" {
        match context::last(&state_dir()) {
            Some(last) => args.name = last,
            None => return fail("no context was open before this one."),
        }
    }
    if !args.dry_run {
        if let Some(open) = context::current(&state_dir()).filter(|c| *c != args.name) {
            // Looked up first: closing one context to find the other does not
            // exist would leave neither.
            if let Err(e) = load_session(&args.name, dir) {
                return fail(e);
            }
            let live = match current().windows() {
                Ok(live) => live,
                Err(e) => return fail(e),
            };
            let code = {
                let how = How {
                    patience: Duration::from_secs(10),
                    discard: false,
                    force,
                };
                close_context(&open, &live, &how, config, dir)
            };
            if code != ExitCode::SUCCESS {
                return code;
            }
        }
    }
    open(args, config, dir, verbose)
}

pub fn pick(
    menu: Option<String>,
    history: bool,
    config: &Config,
    dir: &Path,
    verbose: bool,
) -> ExitCode {
    if history {
        let name = &config.general.default_session;
        let session = match sessions::pick_moment(menu, name, dir) {
            Ok(Some(session)) => session,
            Ok(None) => return ExitCode::SUCCESS,
            Err(e) => return fail(e),
        };
        let run = Run {
            config,
            dir,
            reason: Reason::Manual,
            keep_copy: false,
            json: false,
        };
        let opts = RestoreOptions {
            missing_only: true,
            verbose,
            ..Default::default()
        };
        return run.go(&session, &opts);
    }
    let name = match sessions::pick(menu, dir) {
        Ok(Some(name)) => name,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => return fail(e),
    };
    open(
        OpenArgs {
            name,
            project: None,
            branch: None,
            dry_run: false,
            json: false,
        },
        config,
        dir,
        verbose,
    )
}
