//! Bringing a saved session back.
//!
//! Windows are not launched and then chased. Each program is started through
//! the compositor's own `exec_cmd` dispatcher carrying window rules, so
//! Hyprland places the window the moment it maps — on the right workspace,
//! silently, without stealing focus.
//!
//! Among the rules is a mark that names the saved window, so a window that
//! arrives with one is known for certain. Rules only reach windows the
//! compositor can attribute to the process it spawned, though.
//! Single-instance programs (Electron apps, browsers, Obsidian) hand the
//! request to an existing process and the new window arrives unattributed, so
//! the sweep pairs stray windows with their saved entry by class and places
//! them explicitly.
//!
//! The order in which windows open does not matter: once all of a
//! workspace's are there, it is tiled as it was in one step.

use crate::awaited::Late;
use crate::compositor::{alike, Action, Arrangement, Float, Geometry, Output};
use crate::compositor::{Compositor, CompositorError, Window};
use crate::config::Config;
use crate::layout;
use crate::logging::log;
use crate::lua::shell_join;
use crate::matching::TitleMatch;
use crate::outcome::{Became, LayoutOutcome, WindowOutcome};
pub use crate::plan::RestorePlan;
use crate::plan::Step;
use crate::session::{Session, SessionClient};
use crate::workspace::WorkspaceRef;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::thread::sleep;
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error("{0}")]
    Compositor(#[from] CompositorError),
    #[error(
        "the desktop already has {0} windows open, and restoring would double them. \
         `--missing-only` opens what is not there yet, `--layout-only` puts what is there \
         back in place, `--force` restores anyway"
    )]
    DesktopPopulated(usize),
    #[error(
        "--topology saved restores only onto the monitors it was saved on, and {0} \
         not attached"
    )]
    TopologyAbsent(String),
    #[error("--topology saved needs to see the attached monitors, and they could not be read")]
    TopologyUnknown,
}

#[derive(Debug, Default, Clone)]
pub struct RestoreOptions {
    pub dry_run: bool,
    pub verbose: bool,
    /// Restore even though windows are already open.
    pub force: bool,
    /// Launch only what is not already open, and leave existing windows
    /// where they are.
    pub missing_only: bool,
    /// Launch nothing: put the windows already open back where they were.
    pub layout_only: bool,
    /// `--only`: window classes and workspaces to restore, if not all.
    pub only: Vec<String>,
    /// `--topology saved`: refuse unless every saved monitor is attached,
    /// and match them by identity rather than by connector.
    pub saved_topology: bool,
}

impl RestoreOptions {
    pub fn wants(&self, client: &SessionClient) -> bool {
        self.wants_any(&client.class, &client.workspace)
    }

    pub fn wants_profile(&self, profile: &crate::session::BrowserProfile) -> bool {
        self.wants_any(&profile.class, &WorkspaceRef::new(0, &profile.workspace))
    }

    fn wants_any(&self, class: &str, workspace: &WorkspaceRef) -> bool {
        let is = |o: &String| o == class || crate::context::names(workspace, o);
        self.only.is_empty() || self.only.iter().any(is)
    }
}

#[derive(Debug, Default)]
pub struct RestoreReport {
    pub spawned: usize,
    pub placed: usize,
    pub failed: usize,
    pub unmatched: usize,
    pub monitors_placed: usize,
    /// Groups whose members were restored but not regrouped.
    pub groups_unrestored: usize,
    /// Those among them that were to be regrouped, and could not be.
    pub groups_failed: usize,
    /// Groups rebuilt as groups, every member in.
    pub groups_regrouped: usize,
    /// Whether the view and focus were put back.
    pub focus_restored: bool,
    /// Windows the session wanted that were already open.
    pub already_open: usize,
    /// `--layout-only`: saved windows that are not open, so not placed.
    pub not_open: usize,
    /// Workspaces whose saved layout was rebuilt, and those where it did not
    /// work out (the details say why).
    pub layouts_rebuilt: usize,
    pub layouts_abandoned: usize,
    /// Pairings that nothing but saved order decided: several saved windows
    /// were equally good candidates. Each is named in the log.
    pub guessed: usize,
    pub details: Vec<String>,
    /// What became of each saved window, and of each workspace's layout.
    /// Empty for a dry run.
    pub windows: Vec<WindowOutcome>,
    pub layouts: Vec<LayoutOutcome>,
    /// Those that did not come in time, for the watcher to look out for.
    pub awaited: Vec<Late>,
}

impl RestoreReport {
    /// Whether everything that was attempted worked.
    pub fn complete(&self) -> bool {
        self.failed + self.groups_failed + self.layouts_abandoned == 0
            && self.windows.iter().all(|w| w.became.good())
    }
}

/// A restore that has been decided and passed every check, but not begun.
///
/// Split from carrying it out so a caller can act in between: what is about
/// to be restored is worth keeping a copy of, but only once it is certain
/// that it will be. A refused restore used to overwrite that copy.
pub struct Prepared {
    pub plan: RestorePlan,
    session: Session,
    initial: Vec<Window>,
    use_uwsm: bool,
}

/// Decide a restore against the desktop as it is. Changes nothing.
pub fn prepare(
    session: &Session,
    desktop: &dyn Compositor,
    config: &Config,
    opts: &RestoreOptions,
) -> Result<Prepared, RestoreError> {
    let initial = live_windows(desktop, config)?;
    // Merging with a populated desktop is the point of these two, so they
    // do not trip the guard that exists to stop one being duplicated.
    let merges = opts.missing_only || opts.layout_only;
    if !opts.force && !merges && !opts.dry_run && initial.len() > config.general.abort_restore_above
    {
        log(format!(
            "restore aborted: desktop already has {} windows",
            initial.len()
        ));
        return Err(RestoreError::DesktopPopulated(initial.len()));
    }
    let launches = !opts.dry_run && !opts.layout_only;
    let use_uwsm = config.use_uwsm() && (!launches || crate::uwsm::ready());
    let (plan, session) = plan_against(session, &initial, desktop, config, opts, use_uwsm)?;
    Ok(Prepared {
        plan,
        session,
        initial,
        use_uwsm,
    })
}

impl Prepared {
    /// What [`run`](Self::run) would do, as text.
    pub fn render(&self, opts: &RestoreOptions) -> RestoreReport {
        crate::plan::render(&self.plan, opts)
    }

    pub fn run(
        self,
        desktop: &dyn Compositor,
        config: &Config,
        opts: &RestoreOptions,
    ) -> RestoreReport {
        log(format!(
            "restore: {} saved windows, launching {}{}",
            self.session.clients.len(),
            self.plan.launches,
            if self.use_uwsm { " via uwsm-app" } else { "" }
        ));
        let report = Executor::new(
            &self.plan,
            &self.session,
            desktop,
            config,
            opts,
            self.initial,
        )
        .run();
        log(format!(
            "restore done: spawned={} placed={} failed={} unmatched={}",
            report.spawned, report.placed, report.failed, report.unmatched
        ));
        report
    }
}

pub fn restore_session(
    session: &Session,
    desktop: &dyn Compositor,
    config: &Config,
    opts: &RestoreOptions,
) -> Result<RestoreReport, RestoreError> {
    let prepared = prepare(session, desktop, config, opts)?;
    Ok(if opts.dry_run {
        prepared.render(opts)
    } else {
        prepared.run(desktop, config, opts)
    })
}

fn plan_against(
    session: &Session,
    initial: &[Window],
    desktop: &dyn Compositor,
    config: &Config,
    opts: &RestoreOptions,
    use_uwsm: bool,
) -> Result<(RestorePlan, Session), RestoreError> {
    let monitors = match desktop.outputs() {
        Ok(monitors) => Some(monitors),
        Err(e) => {
            log(format!("monitors: query failed: {e}"));
            None
        }
    };
    if opts.saved_topology {
        let Some(live) = &monitors else {
            return Err(RestoreError::TopologyUnknown);
        };
        let absent = crate::topology::absent(&session.monitors, live);
        if !absent.is_empty() {
            let verb = if absent.len() == 1 { "is" } else { "are" };
            return Err(RestoreError::TopologyAbsent(format!(
                "{} {verb}",
                absent.join(", ")
            )));
        }
    }
    // External relaunch helpers run before planning, so the plan itself
    // stays pure; their answers lead the plan, so a dry run shows them
    // before anything it would launch. With nothing to launch, none is asked.
    let (session, asked) = if opts.layout_only {
        (session.clone(), Vec::new())
    } else {
        relaunch_external(session, config)
    };
    let mut session = session;
    let process = crate::process::RealProcessInfo;
    let runs = |program: &str| !crate::background::running(program, &process).is_empty();
    session.background.retain(|b| !runs(&b.program));
    // An address from another run of the compositor may by now be some other
    // window's.
    if session.instance.is_none() || session.instance != desktop.instance() {
        for client in &mut session.clients {
            client.address.clear();
        }
    }
    let mut plan = crate::plan::plan(
        &session,
        initial,
        monitors.as_deref(),
        config,
        opts,
        use_uwsm,
    );
    plan.steps.splice(0..0, asked);
    Ok((plan, session))
}

/// Ask each external provider that owns a saved window what to start for it.
///
/// The provider is the one recorded at capture, since the state it handed
/// over is its own. A helper that fails, times out or answers with something
/// that cannot be launched leaves the saved argv in place.
fn relaunch_external(session: &Session, config: &Config) -> (Session, Vec<Step>) {
    let providers = crate::provider::ProviderSet::from_config(config);
    let mut session = session.clone();
    let mut asked = Vec::new();
    for (index, client) in session.clients.iter_mut().enumerate() {
        if !client.launch.spawn {
            continue;
        }
        let Some(key) = client.launch.provider.clone() else {
            continue;
        };
        let Some(command) = providers.get(&key).and_then(|p| match &p.entry.spec {
            crate::provider::ProviderSpec::External(e) => e.relaunch.clone(),
            _ => None,
        }) else {
            continue;
        };
        let request = crate::external::RelaunchRequest {
            contract: crate::external::CONTRACT,
            event: "relaunch",
            class: &client.class,
            workspace: client.workspace.selector(),
            argv: &client.launch.argv,
            state: client.launch.provider_state.as_ref(),
        };
        let (result, reply) = crate::external::relaunch(&command, &request);
        let rejected = match result {
            Ok(relaunch) => {
                client.launch.argv = relaunch.argv;
                if let Some(workspace) = relaunch.workspace {
                    client.workspace = workspace;
                }
                None
            }
            Err(e) => Some(e.to_string()),
        };
        asked.push(Step::ExternalRelaunch {
            client: index,
            class: client.class.clone(),
            provider: key,
            reply,
            rejected,
        });
    }
    (session, asked)
}

// ── Carrying a plan out ────────────────────────────────────────────────────

/// Carries a plan out. Every dispatch, sleep and poll of a restore is here.
struct Executor<'a> {
    plan: &'a RestorePlan,
    session: &'a Session,
    desktop: &'a dyn Compositor,
    config: &'a Config,
    opts: &'a RestoreOptions,
    report: RestoreReport,

    /// Windows open before the restore, until the sweep takes them as known.
    initial: Vec<Window>,
    /// Why a saved window could not be launched.
    failures: HashMap<usize, String>,
    /// The window each saved client turned into, as far as is known.
    paired: HashMap<usize, String>,
    /// Steps carried out before their turn, as soon as their windows had all
    /// arrived, by their place in the plan.
    done: HashSet<usize>,
    /// Windows to make fullscreen once their workspace is arranged: before
    /// that it would hide where they are tiled.
    fullscreen: Vec<(String, Action)>,

    /// Windows already on each workspace plus those this restore has
    /// launched there, and the workspace of the last tiled launch that
    /// succeeded: the tiled-order wait is judged on what happened, not on
    /// what was planned, so a failed launch never becomes a wait for a
    /// window that will not come.
    on_workspace: HashMap<String, usize>,
    last_tiled: Option<String>,

    explained: bool,
    began: Instant,
    /// Set once it is known whether someone is already using the desktop,
    /// in which case where they are looking is left alone.
    in_use: Option<bool>,
    outputs: Vec<Output>,
}

impl<'a> Executor<'a> {
    fn new(
        plan: &'a RestorePlan,
        session: &'a Session,
        desktop: &'a dyn Compositor,
        config: &'a Config,
        opts: &'a RestoreOptions,
        initial: Vec<Window>,
    ) -> Self {
        let mut on_workspace: HashMap<String, usize> = HashMap::new();
        for window in &initial {
            *on_workspace.entry(window.workspace.selector()).or_default() += 1;
        }
        Executor {
            plan,
            session,
            desktop,
            config,
            opts,
            report: RestoreReport {
                already_open: plan.already_open,
                groups_unrestored: plan.groups_unrestored,
                not_open: plan.not_open,
                ..Default::default()
            },
            initial,
            failures: HashMap::new(),
            paired: HashMap::new(),
            done: HashSet::new(),
            fullscreen: Vec::new(),
            on_workspace,
            last_tiled: None,
            explained: false,
            began: Instant::now(),
            in_use: None,
            outputs: Vec::new(),
        }
    }

    fn run(mut self) -> RestoreReport {
        self.desktop.expect(&self.homes());
        self.outputs = self.desktop.outputs().unwrap_or_default();
        let moves = |s: &Step| matches!(s, Step::Sweep { .. } | Step::MoveWorkspace { .. });
        let moved = self.plan.steps.iter().rposition(moves);
        for (n, step) in self.plan.steps.iter().enumerate() {
            if !self.done.contains(&n) {
                self.step(step);
            }
            if Some(n) == moved {
                self.straighten();
            }
        }
        self.fill_again();
        self.conclude();
        self.report
    }

    /// Look at every window once more, and say what became of each.
    fn conclude(&mut self) {
        let live = self.windows();
        let homes = self.homes();
        for (index, saved) in self.session.clients.iter().enumerate() {
            if !self.opts.wants(saved) {
                continue;
            }
            let window = self
                .paired
                .get(&index)
                .and_then(|address| live.iter().find(|w| w.address == *address));
            let target = self.target(index);
            let became = match (window, self.failures.get(&index)) {
                (Some(w), _) if !w.workspace.same(&target.workspace) => Became::Elsewhere {
                    workspace: w.workspace.selector(),
                },
                (Some(w), _) if self.plan.open_before.contains(&w.address) => Became::AlreadyOpen,
                (Some(_), _) => Became::Restored,
                (None, Some(why)) => Became::Failed { why: why.clone() },
                (None, None) if self.opts.layout_only => Became::NotOpen,
                (None, None) if saved.launch.spawn => Became::NeverAppeared,
                (None, None) => Became::NotReopened,
            };
            if matches!(became, Became::NeverAppeared | Became::NotReopened)
                && !self.paired.contains_key(&index)
            {
                let workspace = target.workspace.selector();
                let home = homes.iter().find(|(w, _)| *w == workspace);
                self.report.awaited.push(Late {
                    client: target.clone(),
                    mark: format!("{MARK}{index}"),
                    monitor: home.and_then(|(_, monitor)| monitor.clone()),
                });
            }
            self.report.windows.push(WindowOutcome {
                client: index,
                class: saved.class.clone(),
                workspace: target.workspace.selector(),
                address: window.map(|w| w.address.clone()),
                became,
            });
        }
    }

    fn layout_done(&mut self, workspace: &str, why: Option<String>) {
        self.report.layouts.push(LayoutOutcome {
            workspace: workspace.to_string(),
            rebuilt: why.is_none(),
            why,
        });
    }

    /// The saved workspaces in their order, each with the monitor it is to be
    /// on.
    fn homes(&self) -> Vec<(String, Option<String>)> {
        let home = |workspace: &str| {
            self.plan.steps.iter().find_map(|step| match step {
                Step::MoveWorkspace {
                    workspace: w,
                    monitor,
                    ..
                } if w == workspace => Some(monitor.clone()),
                _ => None,
            })
        };
        let mut homes: Vec<(String, Option<String>)> = Vec::new();
        let recorded = self.session.workspaces.iter().map(|w| &w.workspace);
        // An 0.1.x snapshot has no list of them.
        for workspace in recorded.chain(self.session.clients.iter().map(|c| &c.workspace)) {
            let selector = workspace.selector();
            if !homes.iter().any(|(w, _)| *w == selector) {
                let monitor = home(&selector);
                homes.push((selector, monitor));
            }
        }
        homes
    }

    fn step(&mut self, step: &Step) {
        match step {
            Step::ExternalRelaunch {
                class,
                provider,
                rejected,
                ..
            } => self.external(class, provider, rejected.as_deref()),
            Step::AlreadyOpen {
                client,
                class,
                address,
            } => {
                // Known now, so focus can still find it at the end.
                self.paired.insert(*client, address.clone());
                self.detail(|| format!("already open: {class}"));
            }
            Step::Place {
                client,
                class,
                address,
                calls,
            } => {
                self.paired.insert(*client, address.clone());
                let workspace = &self.session.clients[*client].workspace;
                self.place(class, &workspace.selector(), calls.clone());
            }
            Step::Spawn {
                client,
                class,
                workspace,
                tiled,
                wait_for_previous,
                call,
                ..
            } => {
                let call = marked(call, *client);
                self.spawn(*client, class, workspace, *tiled, *wait_for_previous, &call)
            }
            Step::SpawnProfile { name, call, .. } => self.spawn_profile(name, call),
            Step::Background { program, call, .. } => {
                self.stagger();
                match self.desktop.perform(call) {
                    Ok(()) => self.note(format!("started {program}, which had no window")),
                    Err(e) => {
                        self.report.failed += 1;
                        self.report.details.push(format!("FAIL {program}: {e}"));
                    }
                }
            }
            Step::LayoutSkipped { workspace, reason } => {
                self.layout_done(workspace, Some(reason.to_string()));
                self.note(format!(
                    "layout: workspace {workspace} not rebuilt: {reason}"
                ))
            }
            Step::Arrange { workspace, .. } => {
                self.arrange(workspace, false);
                self.fill_screens(workspace);
            }
            Step::Regroup {
                group,
                clients,
                classes,
                shown,
                ..
            } => self.regroup(*group, clients, classes, *shown),
            Step::GroupUnrestored {
                group,
                classes,
                reason,
            } => self.note(Step::group_note(*group, classes, reason)),
            Step::Sweep { expect } => self.sweep(expect),
            Step::MoveWorkspace {
                workspace,
                monitor,
                call,
                reason,
            } => self.move_workspace(workspace, monitor, call, reason.as_deref()),
            Step::MonitorMissing { workspace, monitor } => {
                self.note(Step::monitor_missing_note(workspace, monitor))
            }
            Step::Focus { call } => self.focus(call),
            Step::FocusWindow { client } => {
                if let Some(address) = self.paired.get(client).cloned() {
                    self.focus(&Action::FocusWindow(address));
                }
            }
        }
    }

    // ── reporting ──

    /// Said with `--verbose` only.
    fn detail(&mut self, line: impl FnOnce() -> String) {
        if self.opts.verbose {
            self.report.details.push(line());
        }
    }

    /// Logged always, said with `--verbose`.
    fn note(&mut self, line: String) {
        log(&line);
        self.detail(|| line);
    }

    /// Logged and said.
    fn announce(&mut self, line: String) {
        log(&line);
        self.report.details.push(line);
    }

    // ── what the desktop looks like ──

    fn windows(&self) -> Vec<Window> {
        live_windows(self.desktop, self.config).unwrap_or_default()
    }

    /// Where the plan puts a saved window: where it was saved, unless its
    /// monitor changed.
    fn target(&self, client: usize) -> SessionClient {
        crate::plan::with_geometry(
            &self.session.clients[client],
            self.plan.geometry.get(&client),
        )
    }

    /// The same on the monitor its window is on now. Its workspace may still
    /// have to go to its own, and takes the window along as it is.
    fn target_there(&self, client: usize, window: &Window) -> SessionClient {
        let mut target = self.target(client);
        let output = self.outputs.iter().find(|o| o.id == window.monitor);
        if let (Some(output), Some(corner)) = (output, self.plan.corners.get(&client)) {
            let [x, y] = from_corner(target.at, *corner);
            target.at = [output.x + x, output.y + y];
        }
        target
    }

    /// Floating windows can have moved with their workspace, and programs
    /// like to choose a size of their own once they are up.
    fn straighten(&mut self) {
        let floating: Vec<(usize, String)> = self
            .paired
            .iter()
            .filter(|(c, _)| self.session.clients[**c].floating)
            .map(|(c, address)| (*c, address.clone()))
            .collect();
        if floating.is_empty() {
            return;
        }
        let windows = self.windows();
        for (client, address) in floating {
            let Some(window) = windows.iter().find(|w| w.address == address) else {
                continue;
            };
            let target = self.target_there(client, window);
            let off = |a: [i32; 2], b: [i32; 2]| (a[0] - b[0]).abs().max((a[1] - b[1]).abs()) > 2;
            let (moved, resized) = (off(window.at, target.at), off(window.size, target.size));
            let middle = [0, 1].map(|i| target.at[i] + target.size[i] / 2);
            let in_view = self.outputs.iter().any(|o| o.contains(middle));
            if !(moved || resized) || !window.floating || window.fullscreen > 0 || !in_view {
                continue;
            }
            let mut calls = Vec::new();
            if resized {
                calls.push(Action::Resize {
                    window: address.clone(),
                    size: target.size,
                });
            }
            calls.push(Action::MoveTo {
                window: address,
                at: target.at,
            });
            for call in calls {
                if let Err(e) = self.desktop.perform(&call) {
                    self.note(format!("FAIL place {}: {e}", target.class));
                }
            }
            self.note(format!(
                "{} was at {:?}, {:?} and is back at {:?}, {:?}",
                target.class, window.at, window.size, target.at, target.size
            ));
        }
    }

    // ── launching ──

    fn external(&mut self, class: &str, provider: &str, rejected: Option<&str>) {
        match rejected {
            Some(why) => self.announce(format!(
                "external {provider} for {class}: {why}; launched the saved argv"
            )),
            None => self.note(format!("external {provider} relaunched {class}")),
        }
    }

    fn launched(&mut self, class: &str, workspace: &str) {
        self.report.spawned += 1;
        self.detail(|| format!("spawn {class} → {workspace}"));
    }

    fn launch_failed(&mut self, class: &str, e: &CompositorError) {
        self.report.failed += 1;
        self.report.details.push(format!("FAIL spawn {class}: {e}"));
        log(format!("spawn failed for {class}: {e}"));
        // A failure per window hides that there is one cause.
        if let Some(why) = self.desktop.explain(e).filter(|_| !self.explained) {
            self.explained = true;
            self.announce(format!("{why} Nothing launched is at fault."));
        }
    }

    /// Before a launch that waits for nothing else: some room after the one
    /// before it.
    fn stagger(&mut self) {
        if self.report.spawned + self.report.failed > 0 {
            sleep(Duration::from_millis(self.config.general.spawn_stagger_ms));
        }
    }

    fn spawn(
        &mut self,
        client: usize,
        class: &str,
        workspace: &str,
        tiled: bool,
        wait_for_previous: bool,
        call: &Action,
    ) {
        let timeout = self.config.general.tiled_map_timeout_ms;
        if tiled
            && wait_for_previous
            && timeout > 0
            && self.last_tiled.as_deref() == Some(workspace)
        {
            let want = self.on_workspace.get(workspace).copied().unwrap_or(0);
            if !self.wait_for_map(workspace, want) {
                log(format!(
                    "tiled order: a window on {workspace} did not map within {timeout}ms; \
                     launching the next anyway, so this pair may come back swapped"
                ));
                self.report.details.push(format!(
                    "order not guaranteed on workspace {workspace}: previous window did not map \
                     in time"
                ));
            }
        } else {
            self.stagger();
        }
        match self.desktop.perform(call) {
            Ok(()) => {
                if tiled {
                    *self.on_workspace.entry(workspace.to_string()).or_default() += 1;
                    self.last_tiled = Some(workspace.to_string());
                }
                self.launched(class, workspace);
            }
            Err(e) => {
                self.failures.insert(client, e.to_string());
                self.launch_failed(class, &e)
            }
        }
    }

    fn spawn_profile(&mut self, name: &str, call: &Action) {
        self.stagger();
        match self.desktop.perform(call) {
            Ok(()) => self.report.spawned += 1,
            Err(e) => {
                self.report.failed += 1;
                self.report
                    .details
                    .push(format!("FAIL profile {name}: {e}"));
            }
        }
    }

    // ── layouts ──

    /// Carry out what was waiting only for windows that have all come.
    fn settle(&mut self) {
        for (n, step) in self.plan.steps.iter().enumerate() {
            let (Step::Regroup { clients, .. } | Step::Arrange { clients, .. }) = step else {
                continue;
            };
            if self.done.contains(&n) || !clients.iter().all(|c| self.paired.contains_key(c)) {
                continue;
            }
            match step {
                // Hyprland would put a window that opens beside a group into it.
                Step::Regroup { clients, .. } if self.others_expected(clients) => continue,
                Step::Arrange { workspace, .. } => {
                    if self.passing_through(workspace) || !self.arrange(workspace, true) {
                        continue;
                    }
                    self.fill_screens(workspace);
                }
                _ => self.step(step),
            }
            self.done.insert(n);
        }
    }

    /// Whether other windows of the workspace `clients` are on have not come.
    fn others_expected(&self, clients: &[usize]) -> bool {
        let workspace = |c: usize| self.target(c).workspace.selector();
        let here = clients.first().map(|c| workspace(*c));
        (0..self.session.clients.len())
            .any(|c| !self.paired.contains_key(&c) && Some(workspace(c)) == here)
    }

    /// Whether a window that just came is tiled on `workspace`, and may be on
    /// its way to another: not every compositor opens one where it is to be.
    fn passing_through(&self, workspace: &str) -> bool {
        self.windows().iter().any(|w| {
            !w.floating
                && w.workspace.selector() == workspace
                && !self.plan.open_before.contains(&w.address)
                && !self.paired.values().any(|a| *a == w.address)
        })
    }

    /// Tile a workspace the way it was saved, with the windows that came.
    /// `false` when it is too `early` for that: a window that came up there is
    /// still to be sent elsewhere.
    fn arrange(&mut self, workspace: &str, early: bool) -> bool {
        let Some(saved) = self
            .session
            .workspaces
            .iter()
            .find(|w| w.workspace.selector() == workspace)
        else {
            return true;
        };
        let Some(wanted) = layout::saved(saved) else {
            return true;
        };
        let mut absent: Vec<&str> = Vec::new();
        let there = wanted.keep(|tile| match self.stand_in(*tile) {
            None => {
                absent.push(&self.session.clients[*tile].class);
                None
            }
            some => some,
        });
        let alone =
            |t: &Arrangement<String>| t.tiles().len() == 1 && !matches!(t, Arrangement::Columns(_));
        let Some(there) = there.filter(|t| !alone(t)) else {
            self.layout_done(workspace, Some("its windows are not open".into()));
            self.note(format!(
                "layout: workspace {workspace} not rebuilt: its windows are not open"
            ));
            return true;
        };
        let without = if absent.is_empty() {
            String::new()
        } else {
            format!(" without {}, which did not open", absent.join(", "))
        };

        let kind = saved.layout_kind.as_deref().unwrap_or_default();
        let result = match self.standing(&there, saved) {
            Err(why) => Err(why),
            Ok(Some(now)) if alike(&there, &now, 0.01) => {
                self.layout_done(workspace, None);
                self.detail(|| format!("layout on workspace {workspace} already as saved"));
                return true;
            }
            Ok(_) => {
                log(format!(
                    "layout: tiling workspace {workspace} as {kind} with {} tiles",
                    there.tiles().len()
                ));
                self.tile(workspace, &there, saved)
            }
        };
        match result {
            Ok(()) => {
                self.report.layouts_rebuilt += 1;
                self.layout_done(workspace, None);
                self.note(format!("layout on workspace {workspace} rebuilt{without}"));
            }
            Err(_) if early && self.passing_through(workspace) => return false,
            Err(why) => {
                self.report.layouts_abandoned += 1;
                self.layout_done(workspace, Some(why.clone()));
                self.announce(format!(
                    "layout on workspace {workspace} not rebuilt: {why}; its windows are there, \
                     tiled as they came"
                ));
            }
        }
        true
    }

    /// Ask for an arrangement and look whether that is what came of it: once
    /// the way nobody notices, and if need be once more the careful way.
    fn tile(
        &self,
        workspace: &str,
        wanted: &Arrangement<String>,
        saved: &crate::session::Workspace,
    ) -> Result<(), String> {
        let mut problem = String::new();
        for carefully in [false, true] {
            let asked = self.desktop.perform(&Action::Arrange {
                workspace: workspace.to_string(),
                windows: wanted.clone(),
                carefully,
            });
            if let Err(e) = asked {
                problem = format!("the compositor refused: {e}");
            } else {
                match self.standing(wanted, saved)? {
                    Some(now) if alike(wanted, &now, 0.03) => return Ok(()),
                    // What was asked for is done; the rest is a matter of
                    // sizes some window insists on.
                    Some(now) if carefully && alike(wanted, &now, 1.0) => return Ok(()),
                    _ => problem = "its windows did not end up where they were".to_string(),
                }
            }
            log(format!(
                "layout: workspace {workspace}, {} try: {problem}",
                if carefully { "second" } else { "first" }
            ));
        }
        Err(problem)
    }

    /// The window that stands for a saved tile now: its own, or the first
    /// tab there is of its group.
    fn stand_in(&self, tile: usize) -> Option<String> {
        let clients = &self.session.clients;
        if let Some(group) = clients[tile].group {
            let mut tabs: Vec<usize> = (0..clients.len())
                .filter(|&i| clients[i].group == Some(group))
                .collect();
            tabs.sort_by_key(|&i| (clients[i].group_position.unwrap_or(u32::MAX), i));
            return tabs.iter().find_map(|i| self.paired.get(i).cloned());
        }
        self.paired.get(&tile).cloned()
    }

    /// How a workspace is tiled at the moment, in the terms it was saved in;
    /// `None` when that cannot be told. `Err` when it is not one to arrange.
    fn standing(
        &self,
        wanted: &Arrangement<String>,
        saved: &crate::session::Workspace,
    ) -> Result<Option<Arrangement<String>>, String> {
        let kind = saved.layout_kind.as_deref().unwrap_or_default();
        // Asked anew every time: some compositors answer with how things are
        // rather than with how to read them.
        let tiling = self.desktop.tiling();
        tiling.suits(&saved.workspace, kind)?;
        let live = self
            .desktop
            .windows()
            .map_err(|e| format!("its windows could not be read: {e}"))?;
        let tiled: Vec<(usize, &Window)> = live
            .iter()
            .filter(|w| w.workspace.same(&saved.workspace) && !w.floating && w.mapped)
            .enumerate()
            .collect();
        if tiled.iter().any(|(_, w)| w.fullscreen > 0) {
            return Err("one of its windows is fullscreen".into());
        }
        // One window of each tile that is wanted.
        let tile_of = |w: &Window| {
            let names = |t: &&&String| **t == &w.address || w.grouped.contains(t);
            wanted.tiles().iter().find(names).map(|t| t.to_string())
        };
        if let Some((_, stranger)) = tiled.iter().find(|(_, w)| tile_of(w).is_none()) {
            return Err(format!(
                "a {} window is tiled on it as well",
                stranger.class
            ));
        }
        let monitor = tiled.first().map(|(_, w)| w.monitor);
        let monitors = self.desktop.outputs().unwrap_or_default();
        let monitor = monitors.iter().find(|m| Some(m.id) == monitor);
        let now = tiling.read(&saved.workspace, &tiled, monitor);
        Ok(now
            .and_then(|r| r.arrangement())
            .and_then(|a| a.keep(|i| tile_of(tiled[*i].1))))
    }

    /// Make fullscreen what was, now that everything is in place.
    fn fill_screens(&mut self, workspace: &str) {
        let (now, later) = std::mem::take(&mut self.fullscreen)
            .into_iter()
            .partition(|(w, _)| w == workspace);
        self.fullscreen = later;
        for (_, call) in now {
            if let Err(e) = self.desktop.perform(&call) {
                self.note(format!("FAIL fullscreen on workspace {workspace}: {e}"));
            }
        }
    }

    /// Focusing a monitor focuses the window last used on it, and from
    /// Hyprland 0.57 on that ends the fullscreen of one above it.
    fn fill_again(&mut self) {
        if !self.report.focus_restored {
            return;
        }
        let live = self.windows();
        let shrunk: Vec<Action> = self
            .paired
            .iter()
            .filter(|(client, address)| {
                self.session.clients[**client].fullscreen > 0
                    && live
                        .iter()
                        .any(|w| w.address == **address && w.fullscreen == 0)
            })
            .flat_map(|(client, address)| placement(&self.target(*client), address))
            .filter(|call| matches!(call, Action::Fullscreen { .. }))
            .collect();
        if shrunk.is_empty() {
            return;
        }
        for call in &shrunk {
            if let Err(e) = self.desktop.perform(call) {
                self.note(format!("FAIL fullscreen: {e}"));
            }
        }
        if let Some(Step::FocusWindow { client }) = self.plan.steps.last() {
            if let Some(address) = self.paired.get(client).cloned() {
                self.focus(&Action::FocusWindow(address));
            }
        }
    }

    // ── groups ──

    /// Put the windows of a group that came into one, tabs in saved order.
    fn regroup(&mut self, group: u32, clients: &[usize], classes: &[String], shown: usize) {
        let there: Vec<(usize, String)> = clients
            .iter()
            .enumerate()
            .filter_map(|(tab, c)| Some((tab, self.paired.get(c)?.clone())))
            .collect();
        let absent: Vec<&str> = (0..clients.len())
            .filter(|tab| !there.iter().any(|(t, _)| t == tab))
            .map(|tab| classes[tab].as_str())
            .collect();
        let result = if there.len() < 2 {
            Err(format!("{} did not open", absent.join(", ")))
        } else {
            self.desktop
                .perform(&Action::Group {
                    shown: there.iter().position(|(t, _)| *t == shown).unwrap_or(0),
                    tabs: there.into_iter().map(|(_, address)| address).collect(),
                })
                .map_err(|e| e.to_string())
        };
        match result {
            Ok(()) => {
                self.report.groups_regrouped += 1;
                let without = if absent.is_empty() {
                    String::new()
                } else {
                    format!(" without {}, which did not open", absent.join(", "))
                };
                self.note(format!(
                    "group {group} rebuilt{without}: {}",
                    classes.join(", ")
                ));
            }
            Err(why) => {
                self.report.groups_unrestored += 1;
                self.report.groups_failed += 1;
                self.announce(Step::group_note(group, classes, &why));
            }
        }
    }

    // ── placing ──

    /// Send what puts one window where it was, and count how it went.
    fn place(&mut self, class: &str, workspace: &str, mut calls: Vec<Action>) {
        let to_arrange =
            |step: &Step| matches!(step, Step::Arrange { workspace: w, .. } if w == workspace);
        if self.plan.steps.iter().any(to_arrange) {
            let (later, now) = calls
                .into_iter()
                .partition(|c| matches!(c, Action::Fullscreen { .. }));
            calls = now;
            let later: Vec<Action> = later;
            self.fullscreen
                .extend(later.into_iter().map(|c| (workspace.to_string(), c)));
        }
        let mut ok = true;
        for call in &calls {
            if let Err(e) = self.desktop.perform(call) {
                ok = false;
                self.note(format!("FAIL place {class}: {e}"));
            }
        }
        if ok {
            self.report.placed += 1;
            self.detail(|| format!("place {class} → {workspace}"));
        } else {
            self.report.failed += 1;
        }
    }

    /// Pair windows that appeared after the launches with their saved
    /// entries, place the ones the launch rules could not reach, and arrange
    /// each workspace as soon as it is complete.
    ///
    /// A browser's windows appear as "Mozilla Firefox" and are "News" a
    /// moment later. One of several is held back until its title is one that
    /// was saved, or has had its time to be.
    fn sweep(&mut self, expect: &[usize]) {
        let mut seen: HashSet<String> = std::mem::take(&mut self.initial)
            .into_iter()
            .map(|c| c.address)
            .collect();
        let mut pending: Vec<(usize, SessionClient)> =
            expect.iter().map(|&i| (i, self.target(i))).collect();
        // What was open already may be all that a workspace needs.
        self.settle();
        let deadline = Instant::now() + Duration::from_secs(self.config.general.sweep_timeout_secs);
        let poll = Duration::from_millis(self.config.general.sweep_poll_ms);
        let mut untitled: HashMap<String, Instant> = HashMap::new();
        let title_patience = TITLE_PATIENCE.min((deadline - Instant::now()) / 2);

        while !pending.is_empty() && Instant::now() < deadline {
            sleep(poll);
            let now = match live_windows(self.desktop, self.config) {
                Ok(w) => w,
                Err(e) => {
                    log(format!("sweep: query failed: {e}"));
                    continue;
                }
            };
            let mut any = false;
            for window in now {
                if seen.contains(&window.address) {
                    continue;
                }
                let candidates: Vec<&SessionClient> = pending.iter().map(|(_, c)| c).collect();
                let (at, how, tied) = match self.marked_as(&window, &pending) {
                    Some(at) => (at, "its mark".to_string(), 0),
                    None if self.reopens(&window.class) => {
                        let Some((at, basis)) =
                            crate::matching::best_reopened(&candidates, &window)
                        else {
                            continue;
                        };
                        let of_class = candidates.iter().filter(|c| c.class == window.class);
                        if basis.title != TitleMatch::Exact && of_class.count() > 1 {
                            let first = untitled.entry(window.address.clone());
                            if first.or_insert_with(Instant::now).elapsed() < title_patience {
                                continue;
                            }
                        }
                        (at, basis.to_string(), basis.tied)
                    }
                    None => match crate::matching::best(&candidates, &window) {
                        Some((at, basis)) => (at, basis.to_string(), basis.tied),
                        None => continue,
                    },
                };
                let (index, saved) = pending.remove(at);
                seen.insert(window.address.clone());
                self.pair(index, &saved, &window, &how);
                any = true;
                if tied > 0 {
                    self.report.guessed += 1;
                }
            }
            if any {
                self.settle();
            }
        }
        // A window that carries a mark is that saved window, even if the
        // program calls itself something else today.
        if !pending.is_empty() {
            for window in self.windows() {
                let named = pending
                    .iter()
                    .position(|(i, _)| window.tags.iter().any(|t| is_mark(t, *i)));
                if let Some(at) = named.filter(|_| !seen.contains(&window.address)) {
                    let (index, saved) = pending.remove(at);
                    seen.insert(window.address.clone());
                    self.pair(index, &saved, &window, "its mark, not its class");
                }
            }
        }
        self.report.unmatched = pending.len();
        for (_, saved) in &pending {
            log(format!(
                "never appeared: {} for workspace {}",
                saved.class,
                saved.workspace.selector()
            ));
        }
    }

    fn pair(&mut self, index: usize, saved: &SessionClient, window: &Window, how: &str) {
        self.paired.insert(index, window.address.clone());
        self.note(format!(
            "paired {} → {} ({how})",
            saved.class, window.address
        ));
        unmark(self.desktop, window);
        let saved = &self.target_there(index, window);
        if needs_placement(saved, window) {
            let calls = placement(saved, &window.address);
            self.place(&saved.class, &saved.workspace.selector(), calls);
        }
    }

    /// The pending entry a window was launched as, going by its mark.
    ///
    /// Not for a program that reopens windows of its own: those all carry
    /// the mark of the one launch, and their titles say more.
    fn marked_as(&self, window: &Window, pending: &[(usize, SessionClient)]) -> Option<usize> {
        let at = pending
            .iter()
            .position(|(i, _)| window.tags.iter().any(|t| is_mark(t, *i)))?;
        let saved = &pending[at].1;
        crate::matching::best(&[saved], window)?;
        (!self.reopens(&saved.class)).then_some(at)
    }

    /// Whether the program with windows of this class opens some by itself.
    fn reopens(&self, class: &str) -> bool {
        let mut clients = self.session.clients.iter();
        clients.any(|c| !c.launch.spawn && c.class == class)
    }

    fn move_workspace(
        &mut self,
        workspace: &str,
        monitor: &str,
        call: &Action,
        reason: Option<&str>,
    ) {
        let why = reason.map(|r| format!(": {r}")).unwrap_or_default();
        if reason.is_some() {
            log(format!("workspace {workspace} → {monitor}{why}"));
        }
        match self.desktop.perform(call) {
            Ok(()) => {
                self.report.monitors_placed += 1;
                self.detail(|| format!("workspace {workspace} → {monitor}{why}"));
            }
            Err(e) => log(format!("workspace {workspace} → {monitor} failed: {e}")),
        }
    }

    // ── focus ──

    fn focus(&mut self, call: &Action) {
        if self.in_use() {
            return;
        }
        match self.desktop.perform(call) {
            Ok(()) => self.report.focus_restored = true,
            Err(e) => log(format!("focus: {e}")),
        }
    }

    /// Whether someone started working while the restore ran.
    ///
    /// The sweep waits up to `sweep_timeout_secs` for a window that may never
    /// come, and focus is put back after it. By then a window this restore
    /// knows nothing about may have the focus: one you opened and are typing
    /// in. Taking the focus from it is the one thing never to do.
    fn in_use(&mut self) -> bool {
        if let Some(known) = self.in_use {
            return known;
        }
        let ours: HashSet<&String> = self.paired.values().collect();
        let stranger = self
            .windows()
            .into_iter()
            .find(|w| w.focus_history_id == 0 && !ours.contains(&w.address));
        // Only a window that came during a long restore says so. One focused
        // before it began is what a merge is meant to come back from, and in
        // the first seconds of a login it is an autostarted program.
        let in_use = self.report.spawned > 0
            && self.began.elapsed() >= SETTLED_IN
            && stranger
                .as_ref()
                .is_some_and(|w| !self.plan.open_before.contains(&w.address));
        if let (true, Some(w)) = (in_use, &stranger) {
            self.note(format!(
                "focus left where it is: a {} window opened during the restore has it",
                w.class
            ));
        }
        *self.in_use.insert(in_use)
    }

    // ── waiting ──

    /// Wait until `workspace` holds at least `want` restorable windows.
    ///
    /// Returns false on timeout, which the caller reports rather than treats
    /// as failure: a program that never maps must not hold up everything
    /// after it.
    fn wait_for_map(&self, workspace: &str, want: usize) -> bool {
        self.poll_windows(self.config.general.tiled_map_timeout_ms, |windows| {
            let here = windows
                .iter()
                .filter(|w| w.workspace.selector() == workspace)
                .count();
            (here >= want).then_some(())
        })
        .is_some()
    }

    fn poll_windows<T>(&self, budget_ms: u64, look: impl Fn(&[Window]) -> Option<T>) -> Option<T> {
        let deadline = Instant::now() + Duration::from_millis(budget_ms);
        loop {
            if let Some(found) = look(&self.windows()) {
                return Some(found);
            }
            if Instant::now() >= deadline {
                return None;
            }
            sleep(Duration::from_millis(MAP_POLL_MS));
        }
    }
}

/// How far into a restore a window with the focus means that someone is
/// working in it.
const SETTLED_IN: Duration = Duration::from_secs(10);

/// How often to look while waiting for a window. Short, because the thing
/// being waited on is usually a terminal that maps in a few milliseconds.
const MAP_POLL_MS: u64 = 10;

/// How long a window among several of a program may take to get its title.
const TITLE_PATIENCE: Duration = Duration::from_secs(2);

/// What a mark given at launch starts with; the saved window's index follows.
const MARK: &str = "hyprwake-";

/// `call` with the mark that says which saved window it launches.
fn marked(call: &Action, client: usize) -> Action {
    let mut call = call.clone();
    if let Action::Launch { mark, .. } = &mut call {
        *mark = Some(format!("{MARK}{client}"));
    }
    call
}

/// Take our marks off a window that is known now.
pub fn unmark(desktop: &dyn Compositor, window: &Window) {
    for tag in &window.tags {
        // Hyprland adds the `*`.
        if let Some(mark) = Some(tag.trim_end_matches('*')).filter(|t| t.starts_with(MARK)) {
            let _ = desktop.perform(&Action::Unmark {
                window: window.address.clone(),
                mark: mark.to_string(),
            });
        }
    }
}

fn is_mark(tag: &str, client: usize) -> bool {
    tag.trim_end_matches('*')
        .strip_prefix(MARK)
        .is_some_and(|n| n == client.to_string())
}

/// Whether a window still needs correcting to be as it was saved.
pub fn needs_placement(saved: &SessionClient, window: &Window) -> bool {
    let misplaced = !saved.workspace.same(&window.workspace);
    let geometry_off =
        saved.floating && (!window.floating || window.at != saved.at || window.size != saved.size);
    misplaced
        || geometry_off
        || saved.fullscreen != window.fullscreen && saved.fullscreen > 0
        || saved.pinned && !window.pinned
}

/// The window groups recorded in a session, as sets of client indices.
pub fn grouped_sets(session: &Session) -> BTreeMap<u32, Vec<usize>> {
    let mut sets: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (index, client) in session.clients.iter().enumerate() {
        if let Some(group) = client.group {
            sets.entry(group).or_default().push(index);
        }
    }
    sets.retain(|_, members| members.len() > 1);
    sets
}

/// Which monitor each workspace belonged to, decided by majority of the
/// windows saved on it.
///
/// A workspace lives on one monitor, but a session can disagree with itself
/// if a window moved while the snapshot was being taken, so the common answer
/// wins. Special workspaces are excluded: they are overlays on whichever
/// monitor summons them, not residents of one.
pub fn workspace_monitors(session: &Session) -> BTreeMap<String, String> {
    let mut votes: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for client in &session.clients {
        if client.workspace.is_special() || client.monitor.is_empty() {
            continue;
        }
        *votes
            .entry(client.workspace.selector())
            .or_default()
            .entry(client.monitor.clone())
            .or_default() += 1;
    }
    votes
        .into_iter()
        .filter_map(|(workspace, counts)| {
            counts
                .into_iter()
                // Ties break on the monitor name so the result is stable.
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
                .map(|(monitor, _)| (workspace, monitor))
        })
        .collect()
}

// ── Action builders (pure, unit-tested) ────────────────────────────────────

/// The shell command that starts this window's program.
pub fn launch_command(argv: &[String], use_uwsm: bool) -> String {
    let joined = shell_join(argv);
    if use_uwsm {
        // uwsm-app puts the program in its own systemd scope, matching how a
        // uwsm-managed session starts applications in the first place.
        format!("uwsm-app -- {joined}")
    } else {
        joined
    }
}

/// Launch a saved window's program with the rules that place it as it maps.
///
/// `corner` is that of the monitor its position is on.
pub fn launch(
    command: &str,
    workspace: &WorkspaceRef,
    client: &SessionClient,
    corner: [i32; 2],
) -> Action {
    Action::Launch {
        command: command.to_string(),
        workspace: workspace.selector(),
        float: client.floating.then_some(Float {
            geometry: Geometry {
                at: client.at,
                size: client.size,
            },
            on_monitor: from_corner(client.at, corner),
        }),
        pinned: client.pinned,
        mark: None,
    }
}

fn from_corner(at: [i32; 2], corner: [i32; 2]) -> [i32; 2] {
    [at[0] - corner[0], at[1] - corner[1]]
}

/// What moves an existing window to its saved state.
pub fn placement(client: &SessionClient, address: &str) -> Vec<Action> {
    let window = || address.to_string();
    let mut actions = vec![Action::SendToWorkspace {
        window: window(),
        workspace: client.workspace.selector(),
    }];
    if client.floating {
        actions.push(Action::Float { window: window() });
        // Size before position, and position last. A window that has just
        // been floated is still settling, and Hyprland re-centres it as the
        // resize completes; moving afterwards is what makes the placement
        // stick.
        actions.push(Action::Resize {
            window: window(),
            size: client.size,
        });
        actions.push(Action::MoveTo {
            window: window(),
            at: client.at,
        });
    }
    if client.pinned {
        actions.push(Action::Pin { window: window() });
    }
    if client.fullscreen > 0 {
        actions.push(Action::Fullscreen {
            window: window(),
            // Bit 1 is real fullscreen; bit 0 alone is the maximized state.
            maximized: client.fullscreen & 2 == 0,
        });
    }
    actions
}

/// The windows that count: on screen, and not ones the config ignores.
fn live_windows(desktop: &dyn Compositor, config: &Config) -> Result<Vec<Window>, RestoreError> {
    Ok(desktop
        .windows()?
        .into_iter()
        .filter(|c| c.is_restorable() && !config.is_ignored(&c.class))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::Window;
    use crate::hyprland::mock::MockHyprland;
    use crate::session::{BrowserProfile, LaunchInfo};
    use chrono::Utc;

    // What Hyprland is sent, as text: these tests pin the calls themselves.
    fn exec_call(command: &str, ws: &WorkspaceRef, client: &SessionClient) -> String {
        launch(command, ws, client, [0, 0]).to_string()
    }

    fn fix_calls(client: &SessionClient, address: &str) -> Vec<String> {
        placement(client, address)
            .iter()
            .map(Action::to_string)
            .collect()
    }

    fn saved(class: &str, ws: (i32, &str)) -> SessionClient {
        SessionClient {
            address: String::new(),
            class: class.to_string(),
            initial_class: class.to_string(),
            title: String::new(),
            workspace: WorkspaceRef::new(ws.0, ws.1),
            monitor: "eDP-1".to_string(),
            at: [10, 20],
            size: [800, 600],
            floating: false,
            pinned: false,
            fullscreen: 0,
            focus_history_id: 0,
            group: None,
            group_position: None,
            group_shown: false,
            identity: Default::default(),
            launch: LaunchInfo {
                argv: vec![class.to_string()],
                spawn: true,
                provider: None,
                provider_state: None,
            },
        }
    }

    fn live_renamed(class: &str, initial: &str, ws: (i32, &str), addr: &str) -> Window {
        let mut c = live(class, ws, addr);
        c.initial_class = initial.to_string();
        c
    }

    fn live(class: &str, ws: (i32, &str), addr: &str) -> Window {
        Window {
            address: addr.to_string(),
            class: class.to_string(),
            initial_class: class.to_string(),
            title: String::new(),
            initial_title: String::new(),
            workspace: WorkspaceRef::new(ws.0, ws.1),
            monitor: 0,
            at: [10, 20],
            size: [800, 600],
            floating: false,
            pinned: false,
            fullscreen: 0,
            focus_history_id: 0,
            pid: 1,
            mapped: true,
            grouped: vec![],
            visible: true,
            tags: vec![],
        }
    }

    fn session_of(clients: Vec<SessionClient>) -> Session {
        Session {
            name: "latest".to_string(),
            schema_version: crate::session::SCHEMA_VERSION,
            created_by: env!("CARGO_PKG_VERSION").to_string(),
            instance: None,
            scope: vec![],
            project: None,
            loaded_from: None,
            workspaces: vec![],
            created_at: Utc::now(),
            hyprland_version: "0.56.2".to_string(),
            compositor: None,
            monitors: vec![],
            clients,
            browser_profiles: vec![],
            background: vec![],
        }
    }

    fn fast_config() -> Config {
        let mut c: Config = toml::from_str("").unwrap();
        c.general.spawn_stagger_ms = 0;
        c.general.sweep_poll_ms = 0;
        c.general.sweep_timeout_secs = 0;
        c.general.tiled_map_timeout_ms = 0;
        c.launch.use_uwsm = Some(false);
        c
    }

    // ── tiled order ──
    //
    // Dwindle tiles in map order. These drive a compositor where each program
    // takes a given number of polls to map, and record the interleaving of
    // launches and polls so the order can be asserted, not inferred.

    use std::cell::RefCell;

    /// A compositor where each program maps `delay` polls after it launches.
    struct SlowMaps {
        delays: HashMap<String, usize>,
        launched: RefCell<Vec<(String, WorkspaceRef, usize)>>,
        polls: RefCell<usize>,
        log: RefCell<Vec<String>>,
    }

    impl SlowMaps {
        fn new(delays: &[(&str, usize)]) -> Self {
            Self {
                delays: delays.iter().map(|(c, d)| (c.to_string(), *d)).collect(),
                launched: RefCell::new(vec![]),
                polls: RefCell::new(0),
                log: RefCell::new(vec![]),
            }
        }
        fn launches(&self) -> Vec<String> {
            self.log
                .borrow()
                .iter()
                .filter(|l| l.starts_with("launch"))
                .cloned()
                .collect()
        }
    }

    impl Compositor for SlowMaps {
        fn windows(&self) -> Result<Vec<Window>, crate::compositor::CompositorError> {
            *self.polls.borrow_mut() += 1;
            let now = *self.polls.borrow();
            let mapped: Vec<Window> = self
                .launched
                .borrow()
                .iter()
                .enumerate()
                .filter(|(_, (_, _, at))| now >= *at)
                .map(|(i, (class, ws, _))| live(class, (ws.id, &ws.name), &format!("0x{i}")))
                .collect();
            self.log
                .borrow_mut()
                .push(format!("poll sees {}", mapped.len()));
            Ok(mapped)
        }
        fn outputs(
            &self,
        ) -> Result<Vec<crate::compositor::Output>, crate::compositor::CompositorError> {
            Ok(vec![])
        }
        fn name(&self) -> &'static str {
            "a slow one"
        }
        fn command(&self) -> &'static str {
            ""
        }
        fn spell(&self, action: &Action) -> String {
            crate::hyprland::call(action)
        }
        fn perform(&self, action: &Action) -> Result<(), crate::compositor::CompositorError> {
            let call = &self.spell(action);
            let Some(class) = self
                .delays
                .keys()
                .find(|c| call.contains(&format!("[[{c}]]")))
            else {
                return Ok(());
            };
            let ws = if call.contains("'5 silent'") {
                WorkspaceRef::new(5, "5")
            } else {
                WorkspaceRef::new(6, "6")
            };
            let at = *self.polls.borrow() + self.delays[class];
            self.launched.borrow_mut().push((class.clone(), ws, at));
            self.log.borrow_mut().push(format!("launch {class}"));
            Ok(())
        }
        fn version(&self) -> Result<String, crate::compositor::CompositorError> {
            Ok("0.56.2".into())
        }
    }

    fn at(mut c: SessionClient, x: i32) -> SessionClient {
        c.at = [x, 30];
        c
    }

    fn ordered_config() -> Config {
        let mut c = fast_config();
        c.general.tiled_map_timeout_ms = 2_000;
        c
    }

    #[test]
    fn a_slow_window_launched_first_maps_before_the_next_one_launches() {
        // The bug: VS Code left, terminal right; after reboot, swapped. The
        // terminal was launched second but mapped first.
        let hypr = SlowMaps::new(&[("code", 5), ("foot", 0)]);
        let session = session_of(vec![
            at(saved("foot", (5, "5")), 771),
            at(saved("code", (5, "5")), 4),
        ]);
        restore_session(
            &session,
            &hypr,
            &ordered_config(),
            &RestoreOptions::default(),
        )
        .unwrap();

        let log = hypr.log.borrow().clone();
        let code = log
            .iter()
            .position(|l| l == "launch code")
            .expect("code launched");
        let foot = log
            .iter()
            .position(|l| l == "launch foot")
            .expect("foot launched");
        assert!(code < foot, "left window must launch first: {log:?}");
        assert!(
            log[code..foot].iter().any(|l| l == "poll sees 1"),
            "foot launched before code had mapped: {log:?}"
        );
    }

    #[test]
    fn without_waiting_the_race_is_real() {
        // The control. With no wait the fast window is launched while the slow
        // one is still unmapped — which is exactly the swap. If this ever
        // fails, the test above is not testing anything.
        let hypr = SlowMaps::new(&[("code", 5), ("foot", 0)]);
        let session = session_of(vec![
            at(saved("foot", (5, "5")), 771),
            at(saved("code", (5, "5")), 4),
        ]);
        restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();

        let log = hypr.log.borrow().clone();
        let code = log.iter().position(|l| l == "launch code").unwrap();
        let foot = log.iter().position(|l| l == "launch foot").unwrap();
        assert!(
            !log[code..foot].iter().any(|l| l == "poll sees 1"),
            "expected foot to launch before code mapped: {log:?}"
        );
    }

    #[test]
    fn different_workspaces_do_not_wait_on_each_other() {
        // Waiting is per workspace. A slow browser on 6 must not delay a
        // terminal on 5 — a restore should still take seconds, not minutes.
        let hypr = SlowMaps::new(&[("google-chrome", 1_000_000), ("foot", 0)]);
        let session = session_of(vec![
            at(saved("google-chrome", (6, "6")), 4),
            at(saved("foot", (5, "5")), 4),
        ]);
        let started = Instant::now();
        restore_session(
            &session,
            &hypr,
            &ordered_config(),
            &RestoreOptions::default(),
        )
        .unwrap();
        assert_eq!(hypr.launches().len(), 2);
        assert!(
            started.elapsed() < Duration::from_millis(1_500),
            "waited across workspaces"
        );
    }

    #[test]
    fn a_window_that_never_maps_does_not_block_the_restore() {
        // A program that crashes before mapping must cost one timeout, not the
        // rest of the session — and the report says the order is not assured.
        let hypr = SlowMaps::new(&[("code", 1_000_000), ("foot", 0)]);
        let mut cfg = fast_config();
        cfg.general.tiled_map_timeout_ms = 100;
        let session = session_of(vec![
            at(saved("foot", (5, "5")), 771),
            at(saved("code", (5, "5")), 4),
        ]);
        let report = restore_session(&session, &hypr, &cfg, &RestoreOptions::default()).unwrap();
        assert_eq!(hypr.launches(), vec!["launch code", "launch foot"]);
        assert!(
            report
                .details
                .iter()
                .any(|d| d.contains("order not guaranteed")),
            "{:?}",
            report.details
        );
    }

    // ── golden: the restore sequence as 0.1.3 + tiled-order emits it ──
    //
    // Recorded from the implementation before the plan/executor split, so the
    // split can be checked against what restore actually did rather than
    // against a reading of it: every dispatch in order, every report field and
    // every detail line, live and dry-run. Regenerate only on a deliberate
    // behaviour change, with HYPRWAKE_RECORD_GOLDEN=1, and say why.

    fn golden_config(sweep_secs: u64, tiled_ms: u64) -> Config {
        let mut c: Config = toml::from_str(
            r#"
[browsers.google-chrome]
binary = "google-chrome-stable"
local_state = "google-chrome/Local State"
profile_workspaces = { "Profile 1" = "3" }
"#,
        )
        .unwrap();
        c.general.spawn_stagger_ms = 0;
        c.general.sweep_poll_ms = 0;
        c.general.sweep_timeout_secs = sweep_secs;
        c.general.tiled_map_timeout_ms = tiled_ms;
        c.launch.use_uwsm = Some(false);
        c
    }

    fn monitor(name: &str, ws: (i32, &str), focused: bool) -> crate::session::Monitor {
        crate::session::Monitor {
            name: name.to_string(),
            width: 1920,
            height: 1080,
            transform: 0,
            active_workspace: Some(WorkspaceRef::new(ws.0, ws.1)),
            focused,
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            scale: 1.0,
            position: [0, 0],
        }
    }

    /// Two tiled windows sharing a group, a pinned floating window, a
    /// profile-driven browser, a fullscreen window saved on a monitor that is
    /// no longer attached, and a scratchpad window.
    fn mixed_session() -> Session {
        let mut foot = at(saved("foot", (1, "1")), 771);
        foot.focus_history_id = 1;
        foot.group = Some(0);
        let mut code = at(saved("code", (1, "1")), 4);
        code.focus_history_id = 0;
        code.group = Some(0);
        let mut obsidian = saved("obsidian", (2, "2"));
        obsidian.floating = true;
        obsidian.pinned = true;
        obsidian.at = [100, 100];
        obsidian.size = [900, 700];
        obsidian.focus_history_id = 2;
        let mut chrome = saved("google-chrome", (3, "3"));
        chrome.launch.spawn = false;
        chrome.focus_history_id = 3;
        let mut mpv = saved("mpv", (10, "10"));
        mpv.fullscreen = 2;
        mpv.monitor = "HDMI-A-1".to_string();
        mpv.focus_history_id = 4;
        let mut scratch = saved("foot", (-99, "special:magic"));
        scratch.focus_history_id = 5;
        let mut s = session_of(vec![foot, code, obsidian, chrome, mpv, scratch]);
        s.monitors = vec![
            monitor("eDP-1", (1, "1"), true),
            monitor("HDMI-A-1", (10, "10"), false),
        ];
        s.browser_profiles = vec![BrowserProfile {
            class: "google-chrome".to_string(),
            directory: "Profile 1".to_string(),
            name: "Work".to_string(),
            workspace: "3".to_string(),
        }];
        s
    }

    fn mixed_arrivals() -> Vec<Window> {
        let mut arrivals = vec![
            live("foot", (1, "1"), "0xa"),
            live("code", (9, "9"), "0xb"), // landed on the wrong workspace
            live("obsidian", (2, "2"), "0xc"), // tiled, but saved floating
            live("google-chrome", (3, "3"), "0xd"),
            live("mpv", (10, "10"), "0xe"), // saved fullscreen
            live("foot", (-99, "special:magic"), "0xf"),
        ];
        arrivals[0].at = [771, 30];
        arrivals
    }

    struct Case {
        name: &'static str,
        session: Session,
        frames: Vec<Vec<Window>>,
        config: Config,
        opts: RestoreOptions,
        reject: bool,
    }

    fn golden_restore_cases() -> Vec<Case> {
        let verbose = RestoreOptions {
            verbose: true,
            ..Default::default()
        };
        vec![
            Case {
                name: "mixed-verbose",
                session: mixed_session(),
                frames: vec![vec![], mixed_arrivals()],
                config: golden_config(1, 0),
                opts: verbose.clone(),
                reject: false,
            },
            Case {
                name: "mixed-quiet",
                session: mixed_session(),
                frames: vec![vec![], mixed_arrivals()],
                config: golden_config(1, 0),
                opts: RestoreOptions::default(),
                reject: false,
            },
            Case {
                name: "missing-only",
                session: session_of(vec![
                    at(saved("foot", (1, "1")), 4),
                    at(saved("code", (1, "1")), 771),
                    saved("obsidian", (2, "2")),
                ]),
                frames: vec![
                    vec![live("foot", (1, "1"), "0x1")],
                    vec![
                        live("foot", (1, "1"), "0x1"),
                        live("code", (1, "1"), "0x2"),
                        live("obsidian", (2, "2"), "0x3"),
                    ],
                ],
                config: golden_config(1, 0),
                opts: RestoreOptions {
                    missing_only: true,
                    verbose: true,
                    ..Default::default()
                },
                reject: false,
            },
            Case {
                name: "rejected",
                session: session_of(vec![saved("foot", (1, "1")), saved("code", (2, "2"))]),
                frames: vec![vec![]],
                config: golden_config(0, 0),
                opts: verbose.clone(),
                reject: true,
            },
            Case {
                name: "tiled-wait",
                session: session_of(vec![
                    at(saved("foot", (5, "5")), 771),
                    at(saved("code", (5, "5")), 4),
                ]),
                frames: vec![
                    vec![],
                    vec![live("code", (5, "5"), "0xb")],
                    vec![live("code", (5, "5"), "0xb"), live("foot", (5, "5"), "0xa")],
                ],
                config: golden_config(1, 1_000),
                opts: verbose,
                reject: false,
            },
        ]
    }

    fn record(case: &Case, dry_run: bool) -> serde_json::Value {
        let mut hypr = MockHyprland::new(case.frames.clone());
        if case.reject {
            hypr.reject = Some("nope".to_string());
        }
        let opts = RestoreOptions {
            dry_run,
            ..case.opts.clone()
        };
        let r = restore_session(&case.session, &hypr, &case.config, &opts).unwrap();
        serde_json::json!({
            "dispatched": hypr.calls(),
            "spawned": r.spawned,
            "placed": r.placed,
            "failed": r.failed,
            "unmatched": r.unmatched,
            "monitors_placed": r.monitors_placed,
            "groups_unrestored": r.groups_unrestored,
            "focus_restored": r.focus_restored,
            "already_open": r.already_open,
            "details": r.details,
        })
    }

    #[test]
    fn golden_restore_sequence_is_unchanged() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/restore-golden.json"
        );
        let mut got = serde_json::Map::new();
        for case in golden_restore_cases() {
            got.insert(
                case.name.to_string(),
                serde_json::json!({ "live": record(&case, false), "dry_run": record(&case, true) }),
            );
        }
        let got = serde_json::Value::Object(got);
        if std::env::var_os("HYPRWAKE_RECORD_GOLDEN").is_some() {
            std::fs::write(path, serde_json::to_string_pretty(&got).unwrap() + "\n").unwrap();
            return;
        }
        let want: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).expect("golden fixture")).unwrap();
        for (name, expected) in want.as_object().unwrap() {
            assert_eq!(
                &got[name], expected,
                "restore sequence drifted for case {name}"
            );
        }
        assert_eq!(got, want, "golden cases added or removed");
    }

    // ── monitor topology through a whole restore ──

    fn docked_session_for_restore() -> Session {
        let docked = crate::topology::tests::monitors("docked");
        let mut notes = saved("obsidian", (3, "3"));
        notes.monitor = "DP-1".into();
        notes.floating = true;
        notes.at = [1536 + 1280, 100];
        notes.size = [1200, 800];
        notes.launch.spawn = false; // arrives on its own; the sweep places it
        let mut s = session_of(vec![notes]);
        s.monitors = docked.iter().map(crate::topology::tests::saved).collect();
        s
    }

    #[test]
    fn topology_saved_refuses_when_a_saved_monitor_is_gone() {
        let mut hypr = MockHyprland::new(vec![vec![]]);
        hypr.monitors = crate::topology::tests::monitors("laptop");
        let opts = RestoreOptions {
            saved_topology: true,
            ..Default::default()
        };
        let err = restore_session(&docked_session_for_restore(), &hypr, &fast_config(), &opts)
            .unwrap_err();
        assert!(
            matches!(&err, RestoreError::TopologyAbsent(m) if m.contains("DP-1")),
            "{err}"
        );
        assert!(hypr.calls().is_empty(), "nothing launched before refusing");
    }

    #[test]
    fn topology_saved_follows_the_same_monitors_to_new_ports() {
        let mut hypr = MockHyprland::new(vec![vec![]]);
        hypr.monitors = crate::topology::tests::monitors("docked-elsewhere");
        let opts = RestoreOptions {
            saved_topology: true,
            dry_run: true,
            verbose: true,
            ..Default::default()
        };
        let report =
            restore_session(&docked_session_for_restore(), &hypr, &fast_config(), &opts).unwrap();
        assert!(
            report
                .details
                .iter()
                .any(|d| d.contains("workspace 3 → DP-2") && d.contains("serial")),
            "{:?}",
            report.details
        );
    }

    #[test]
    fn the_sweep_places_a_carried_window_where_the_plan_fitted_it() {
        let arrived = live("obsidian", (3, "3"), "0xc");
        let mut hypr = MockHyprland::new(vec![vec![], vec![arrived]]);
        hypr.monitors = crate::topology::tests::monitors("laptop");
        let mut cfg = fast_config();
        cfg.general.sweep_timeout_secs = 1;
        cfg.monitors.missing = crate::config::MissingMonitor::Remap;
        restore_session(
            &docked_session_for_restore(),
            &hypr,
            &cfg,
            &RestoreOptions::default(),
        )
        .unwrap();
        let calls = hypr.calls();
        assert!(
            calls
                .iter()
                .any(|c| c.contains("resize({ x = 720, y = 480, window = 'address:0xc'")),
            "{calls:#?}"
        );
        assert!(
            calls
                .iter()
                .any(|c| c.contains("move({ x = 768, y = 60, relative = false")),
            "{calls:#?}"
        );
        assert!(
            !calls.iter().any(|c| c.contains("x = 2816")),
            "the saved coordinates would be off the panel"
        );
    }

    #[test]
    fn a_legacy_config_manager_is_named_once_not_blamed_on_each_window() {
        let mut hypr = MockHyprland::new(vec![vec![]]);
        hypr.reject = Some("Invalid dispatcher".to_string());
        let session = session_of(vec![saved("foot", (1, "1")), saved("code", (2, "2"))]);
        let report =
            restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert_eq!(report.failed, 2);
        let explained = report
            .details
            .iter()
            .filter(|d| d.contains("Lua config manager"))
            .count();
        assert_eq!(explained, 1, "{:?}", report.details);
    }

    // ── layouts and groups ──

    /// A desktop that tiles. A launched window maps on the workspace its
    /// rule names, the `after`th poll later, with its mark if it is to have
    /// one; an arrangement becomes the geometry it describes, unless told to
    /// ignore the first few.
    #[derive(Default)]
    struct Desk {
        windows: RefCell<Vec<Window>>,
        coming: RefCell<Vec<(usize, Window)>>,
        polls: RefCell<usize>,
        after: HashMap<String, usize>,
        never: Vec<String>,
        unmarked: bool,
        deaf: RefCell<usize>,
        log: RefCell<Vec<String>>,
    }

    impl Desk {
        fn log(&self, starting: &str) -> Vec<String> {
            let log = self.log.borrow();
            log.iter()
                .filter(|l| l.starts_with(starting))
                .cloned()
                .collect()
        }
        fn class(&self, address: &str) -> String {
            let windows = self.windows.borrow();
            let of = |w: &&Window| w.address == address;
            windows
                .iter()
                .find(of)
                .map_or(address.into(), |w| w.class.clone())
        }
        fn change(&self, address: &str, f: impl FnOnce(&mut Window)) {
            if let Some(w) = self
                .windows
                .borrow_mut()
                .iter_mut()
                .find(|w| w.address == address)
            {
                f(w)
            }
        }
        fn tile(&self, split: &crate::compositor::Split<String>, [x, y, w, h]: [i32; 4]) -> String {
            use crate::compositor::Split;
            match split {
                Split::Tile(window) => {
                    self.change(window, |c| {
                        (c.at, c.size) = ([x + 6, y + 6], [w - 12, h - 12]);
                    });
                    self.class(window)
                }
                Split::Pair { axis, ratio, a, b } => {
                    let (one, other, sign) = match axis {
                        crate::session::Axis::Horizontal => {
                            let first = (w as f32 * ratio) as i32;
                            ([x, y, first, h], [x + first, y, w - first, h], '|')
                        }
                        crate::session::Axis::Vertical => {
                            let first = (h as f32 * ratio) as i32;
                            ([x, y, w, first], [x, y + first, w, h - first], '/')
                        }
                    };
                    format!("({} {sign} {})", self.tile(a, one), self.tile(b, other))
                }
            }
        }
    }

    type Asked<T> = Result<T, crate::compositor::CompositorError>;

    impl Compositor for Desk {
        fn windows(&self) -> Asked<Vec<Window>> {
            *self.polls.borrow_mut() += 1;
            let now = *self.polls.borrow();
            let mut coming = self.coming.borrow_mut();
            while let Some(i) = coming.iter().position(|(at, _)| *at <= now) {
                let (_, window) = coming.remove(i);
                self.log.borrow_mut().push(format!("maps {}", window.class));
                self.windows.borrow_mut().push(window);
            }
            Ok(self.windows.borrow().clone())
        }
        fn outputs(&self) -> Asked<Vec<crate::compositor::Output>> {
            Ok(vec![])
        }
        fn name(&self) -> &'static str {
            "a desk"
        }
        fn command(&self) -> &'static str {
            ""
        }
        fn spell(&self, action: &Action) -> String {
            crate::hyprland::call(action)
        }
        fn version(&self) -> Asked<String> {
            Ok("0.56.2".into())
        }
        fn perform(&self, action: &Action) -> Asked<()> {
            let line = match action {
                Action::Launch {
                    command,
                    workspace,
                    mark,
                    ..
                } => {
                    let n = self.windows.borrow().len() + self.coming.borrow().len();
                    let id = workspace.parse().unwrap_or(0);
                    let mut window = live(command, (id, workspace), &format!("0x{n}"));
                    if !self.unmarked {
                        window.tags = mark.iter().map(|m| format!("{m}*")).collect();
                    }
                    if !self.never.contains(command) {
                        let after = self.after.get(command).copied().unwrap_or(1);
                        let at = *self.polls.borrow() + after;
                        self.coming.borrow_mut().push((at, window));
                    }
                    format!("launch {command}")
                }
                Action::Unmark { window, .. } => {
                    self.change(window, |w| w.tags.clear());
                    format!("unmark {}", self.class(window))
                }
                Action::Group { tabs, shown } => {
                    for tab in tabs {
                        self.change(tab, |w| w.grouped = tabs.clone());
                    }
                    let names: Vec<String> = tabs.iter().map(|t| self.class(t)).collect();
                    format!("group {} at {shown}", names.join(" "))
                }
                Action::Arrange {
                    workspace,
                    windows: Arrangement::Tree(tree),
                    carefully,
                } => {
                    let how = if *carefully { " carefully" } else { "" };
                    if *self.deaf.borrow() > 0 {
                        *self.deaf.borrow_mut() -= 1;
                        format!("ignored{how}")
                    } else {
                        let shape = self.tile(tree, [0, 0, 1900, 1000]);
                        format!("arrange {workspace}{how}: {shape}")
                    }
                }
                Action::Fullscreen { window, .. } => {
                    self.change(window, |w| w.fullscreen = 2);
                    format!("fullscreen {}", self.class(window))
                }
                other => crate::hyprland::call(other),
            };
            self.log.borrow_mut().push(line);
            Ok(())
        }
    }

    /// foot | (code over kitty) on workspace 3, recorded at full confidence.
    fn layout_session(confidence: f32) -> Session {
        use crate::layout::tests::{leaf, node};
        use crate::session::Axis;
        let mut s = session_of(vec![
            saved("foot", (3, "3")),
            saved("code", (3, "3")),
            saved("kitty", (3, "3")),
        ]);
        s.workspaces = vec![crate::session::Workspace {
            workspace: WorkspaceRef::new(3, "3"),
            monitor: "eDP-1".into(),
            layout: Some(node(
                Axis::Horizontal,
                0.6,
                leaf(0),
                node(Axis::Vertical, 0.3, leaf(1), leaf(2)),
            )),
            columns: vec![],
            layout_kind: Some("dwindle".into()),
            layout_confidence: Some(confidence),
        }];
        s
    }

    fn layout_config(mode: crate::config::LayoutMode) -> Config {
        let mut c = fast_config();
        c.general.sweep_timeout_secs = 1;
        c.general.sweep_poll_ms = 1;
        c.general.tiled_map_timeout_ms = 300;
        c.restore.layout = mode;
        c
    }

    fn best_effort() -> Config {
        layout_config(crate::config::LayoutMode::BestEffort)
    }

    fn restored(session: &Session, desk: &Desk, config: &Config) -> RestoreReport {
        restore_session(session, desk, config, &RestoreOptions::default()).unwrap()
    }

    #[test]
    fn the_order_windows_map_in_does_not_matter() {
        let desk = Desk {
            after: [("foot".to_string(), 9), ("code".to_string(), 5)].into(),
            ..Default::default()
        };
        let report = restored(&layout_session(0.95), &desk, &best_effort());
        assert_eq!(desk.log("maps"), ["maps kitty", "maps code", "maps foot"]);
        assert_eq!(desk.log("arrange"), ["arrange 3: (foot | (code / kitty))"]);
        assert_eq!((report.layouts_rebuilt, report.unmatched), (1, 0));
        assert_eq!(desk.log("unmark").len(), 3, "no mark stays behind");
    }

    #[test]
    fn a_workspace_does_not_wait_for_another() {
        let mut s = layout_session(0.95);
        s.clients.push(saved("slow", (4, "4")));
        let desk = Desk {
            after: [("slow".to_string(), 30)].into(),
            ..Default::default()
        };
        restored(&s, &desk, &best_effort());
        let log = desk.log("");
        let at = |what: &str| log.iter().position(|l| l.starts_with(what)).unwrap();
        assert!(at("arrange 3") < at("maps slow"), "{log:#?}");
    }

    #[test]
    fn what_came_is_arranged_without_what_never_did() {
        let desk = Desk {
            never: vec!["code".into()],
            ..Default::default()
        };
        let report = restored(&layout_session(0.95), &desk, &best_effort());
        assert_eq!(desk.log("arrange"), ["arrange 3: (foot | kitty)"]);
        assert_eq!((report.layouts_rebuilt, report.unmatched), (1, 1));
    }

    #[test]
    fn a_mark_tells_two_windows_of_a_class_apart() {
        let mut s = layout_session(0.95);
        for c in &mut s.clients {
            c.class = "foot".into();
            c.initial_class = "foot".into();
        }
        // The one saved last maps first.
        let desk = Desk {
            after: [("foot".to_string(), 9), ("code".to_string(), 5)].into(),
            ..Default::default()
        };
        let report = restored(&s, &desk, &best_effort());
        assert_eq!(report.guessed, 0);
        // The commands stand for the classes here.
        assert_eq!(desk.log("arrange"), ["arrange 3: (foot | (code / kitty))"]);
        let without = Desk {
            unmarked: true,
            ..desk
        };
        without.windows.borrow_mut().clear();
        assert!(restored(&s, &without, &best_effort()).unmatched > 0);
    }

    #[test]
    fn a_window_that_changed_its_name_is_known_by_its_mark() {
        let mut s = session_of(vec![saved("foot", (3, "3"))]);
        s.clients[0].class = "org.new.Name".into();
        s.clients[0].initial_class = "org.new.Name".into();
        let report = restored(&s, &Desk::default(), &best_effort());
        assert_eq!(report.unmatched, 0);
    }

    #[test]
    fn an_arrangement_that_did_not_take_is_tried_carefully() {
        let desk = Desk {
            deaf: RefCell::new(1),
            ..Default::default()
        };
        let report = restored(&layout_session(0.95), &desk, &best_effort());
        assert_eq!(desk.log("ignored").len(), 1);
        assert_eq!(
            desk.log("arrange"),
            ["arrange 3 carefully: (foot | (code / kitty))"]
        );
        assert_eq!(report.layouts_rebuilt, 1);

        let desk = Desk {
            deaf: RefCell::new(2),
            ..Default::default()
        };
        let report = restored(&layout_session(0.95), &desk, &best_effort());
        assert_eq!((report.layouts_rebuilt, report.layouts_abandoned), (0, 1));
        assert!(
            report.details.iter().any(|d| d.contains("not rebuilt")),
            "{:?}",
            report.details
        );
    }

    #[test]
    fn a_fullscreen_window_is_made_so_after_its_workspace_is_arranged() {
        let mut s = layout_session(0.95);
        s.clients[1].fullscreen = 2;
        let desk = Desk::default();
        let report = restored(&s, &desk, &best_effort());
        let log = desk.log("");
        let at = |what: &str| log.iter().position(|l| l.starts_with(what)).unwrap();
        assert!(at("arrange 3") < at("fullscreen code"), "{log:#?}");
        assert_eq!(report.layouts_rebuilt, 1);
    }

    #[test]
    fn a_layout_below_the_confidence_bar_is_launched_in_reading_order() {
        let opts = RestoreOptions {
            dry_run: true,
            verbose: true,
            ..Default::default()
        };
        let low = layout_session(0.4);
        let report = restore_session(&low, &Desk::default(), &best_effort(), &opts).unwrap();
        assert!(
            report.details[0].contains("not rebuilt") && report.details[0].contains("0.40"),
            "{:?}",
            report.details
        );
        let strict = layout_config(crate::config::LayoutMode::Strict);
        let report = restore_session(&low, &Desk::default(), &strict, &opts).unwrap();
        assert!(
            report.details.iter().any(|d| d
                .starts_with("[layout] workspace 3: its 3 tiles put back in their saved dwindle")),
            "{:?}",
            report.details
        );
    }

    /// Three terminals tabbed in one group on workspace 4, saved in the
    /// group-bar order b, c, a, with c in front.
    fn grouped_session() -> Session {
        let mut members = vec![
            saved("a", (4, "4")),
            saved("b", (4, "4")),
            saved("c", (4, "4")),
        ];
        for (client, position) in members.iter_mut().zip([2, 0, 1]) {
            client.group = Some(0);
            client.group_position = Some(position);
            client.group_shown = position == 1;
        }
        session_of(members)
    }

    fn regroup_config() -> Config {
        let mut c = best_effort();
        c.restore.groups = crate::config::GroupMode::Regroup;
        c
    }

    #[test]
    fn a_group_is_rebuilt_in_its_saved_order_with_the_same_tab_in_front() {
        let desk = Desk::default();
        let report = restored(&grouped_session(), &desk, &regroup_config());
        assert_eq!(desk.log("group"), ["group b c a at 1"]);
        assert_eq!((report.groups_regrouped, report.groups_unrestored), (1, 0));
    }

    #[test]
    fn a_group_without_one_of_its_windows_is_still_a_group() {
        let desk = Desk {
            never: vec!["b".into()],
            ..Default::default()
        };
        let report = restored(&grouped_session(), &desk, &regroup_config());
        assert_eq!(desk.log("group"), ["group c a at 0"]);
        assert_eq!(report.groups_regrouped, 1);
        let desk = Desk {
            never: vec!["b".into(), "c".into()],
            ..Default::default()
        };
        let report = restored(&grouped_session(), &desk, &regroup_config());
        assert!(desk.log("group").is_empty());
        assert_eq!(report.groups_unrestored, 1);
    }

    #[test]
    fn groups_stay_separate_unless_asked_and_say_how_to_ask() {
        let desk = Desk::default();
        let opts = RestoreOptions {
            verbose: true,
            ..Default::default()
        };
        let report = restore_session(&grouped_session(), &desk, &best_effort(), &opts).unwrap();
        assert!(desk.log("group").is_empty());
        assert_eq!(report.groups_unrestored, 1);
        assert!(
            report
                .details
                .iter()
                .any(|d| d.contains("groups = \"regroup\"")),
            "{:?}",
            report.details
        );
    }

    // ── external providers ──

    /// A saved "mailapp" window owned by an external provider whose helper
    /// runs `body`, from a private directory.
    fn external_restore(dir: &std::path::Path, body: &str) -> (Session, Config) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let helper = dir.join("mail-helper");
        std::fs::write(&helper, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config: Config = toml::from_str(&format!(
            "[providers.mail]\nkind = \"external\"\nclasses = [\"mailapp\"]\n\
             capture = [\"{h}\", \"capture\"]\nrelaunch = [\"{h}\", \"relaunch\"]\n",
            h = helper.display()
        ))
        .unwrap();
        let fast = fast_config();
        config.general = fast.general;
        config.launch = fast.launch;
        let mut mail = saved("mailapp", (2, "2"));
        mail.launch.argv = vec!["mailapp".into(), "--tray".into()];
        mail.launch.provider = Some("mail".into());
        mail.launch.provider_state = Some(serde_json::json!({"folder": "Inbox"}));
        (session_of(vec![mail]), config)
    }

    #[test]
    fn a_relaunch_helper_decides_what_starts_and_a_dry_run_shows_its_reply() {
        let dir = tempfile::TempDir::new().unwrap();
        // Answers only if it was handed the state capture recorded.
        let (session, config) = external_restore(
            dir.path(),
            r#"req=$(cat); case "$req" in *'"folder":"Inbox"'*) echo '{"contract":1,"argv":["mailapp","--folder","Inbox"],"workspace":"name:mail"}';; *) exit 1;; esac"#,
        );
        let hypr = MockHyprland::new(vec![vec![]]);
        let opts = RestoreOptions {
            dry_run: true,
            verbose: true,
            ..Default::default()
        };
        let report = restore_session(&session, &hypr, &config, &opts).unwrap();
        assert!(
            report.details[0].starts_with("[external] mail relaunch for mailapp: {\"contract\":1"),
            "the reply comes first, verbatim: {:?}",
            report.details
        );
        assert!(
            report.details.iter().any(|d| d.contains(
                "exec_cmd([[mailapp --folder Inbox]], { workspace = 'name:mail silent' })"
            )),
            "{:?}",
            report.details
        );
        assert!(hypr.calls().is_empty(), "a dry run dispatches nothing");
    }

    #[test]
    fn a_failing_relaunch_helper_leaves_the_saved_argv() {
        let dir = tempfile::TempDir::new().unwrap();
        let (session, config) = external_restore(dir.path(), "exit 1");
        let hypr = MockHyprland::new(vec![vec![]]);
        let report = restore_session(&session, &hypr, &config, &RestoreOptions::default()).unwrap();
        assert!(
            hypr.calls()
                .iter()
                .any(|c| c.contains("exec_cmd([[mailapp --tray]], { workspace = '2 silent', ")),
            "{:#?}",
            hypr.calls()
        );
        assert!(
            report
                .details
                .iter()
                .any(|d| d.contains("external mail for mailapp") && d.contains("saved argv")),
            "{:?}",
            report.details
        );
    }

    // ── command building ──

    #[test]
    fn launch_command_quotes_the_argv() {
        let argv = vec!["foot".to_string(), "-D".to_string(), "/my dir".to_string()];
        assert_eq!(launch_command(&argv, false), "foot -D '/my dir'");
    }

    #[test]
    fn uwsm_wraps_the_command() {
        let argv = vec!["foot".to_string()];
        assert_eq!(launch_command(&argv, true), "uwsm-app -- foot");
    }

    #[test]
    fn exec_call_places_tiled_windows_silently() {
        let c = saved("foot", (2, "2"));
        let call = exec_call("foot", &c.workspace, &c);
        assert_eq!(
            call,
            "hl.dsp.exec_cmd([[foot]], { workspace = '2 silent' })"
        );
    }

    #[test]
    fn exec_call_carries_geometry_for_floating_windows() {
        let mut c = saved("foot", (1, "1"));
        c.floating = true;
        let call = exec_call("foot", &c.workspace, &c);
        assert!(call.contains("float = true"));
        assert!(call.contains("move = {10, 20}"));
        assert!(call.contains("size = {800, 600}"));
    }

    #[test]
    fn exec_call_pins_pinned_windows() {
        let mut c = saved("foot", (1, "1"));
        c.pinned = true;
        assert!(exec_call("foot", &c.workspace, &c).contains("pin = true"));
    }

    #[test]
    fn exec_call_targets_scratchpads_by_name() {
        let c = saved("foot", (-99, "special:magic"));
        assert!(exec_call("foot", &c.workspace, &c).contains("'special:magic silent'"));
    }

    #[test]
    fn fix_calls_place_then_float_then_size_then_position() {
        let mut c = saved("foot", (3, "3"));
        c.floating = true;
        c.pinned = true;
        let calls = fix_calls(&c, "0xabc");
        assert!(calls[0].contains("window.move") && calls[0].contains("workspace = '3'"));
        assert!(calls[1].contains("window.float"));
        // Size first, position last: a freshly floated window is re-centred
        // by the resize, so moving before it would be undone.
        assert!(calls[2].contains("window.resize") && calls[2].contains("x = 800, y = 600"));
        assert!(calls[3].contains("window.move") && calls[3].contains("x = 10, y = 20"));
        assert!(calls[4].contains("window.pin"));
        assert!(calls.iter().all(|c| c.contains("address:0xabc")));
    }

    #[test]
    fn positioning_is_absolute_not_relative() {
        // Without relative = false the coordinates are an offset from the
        // window's current position, which lands it somewhere else entirely.
        let mut c = saved("foot", (1, "1"));
        c.floating = true;
        let calls = fix_calls(&c, "0x1");
        let move_call = calls.iter().find(|c| c.contains("x = 10, y = 20")).unwrap();
        assert!(move_call.contains("relative = false"));
    }

    #[test]
    fn fullscreen_bit_selects_the_mode() {
        let mut c = saved("foot", (1, "1"));
        c.fullscreen = 1;
        assert!(fix_calls(&c, "0x1").last().unwrap().contains("'maximized'"));
        c.fullscreen = 2;
        assert!(fix_calls(&c, "0x1")
            .last()
            .unwrap()
            .contains("'fullscreen'"));
    }

    #[test]
    fn tiled_windows_get_no_geometry_calls() {
        let calls = fix_calls(&saved("foot", (1, "1")), "0x1");
        assert_eq!(calls.len(), 1);
    }

    // ── matching ──
    //
    // The sweep's original pairing rules, kept as pins on the shared matcher
    // that replaced them; its own table lives in `matching`.

    fn pick_match(pending: &[&SessionClient], window: &crate::compositor::Window) -> Option<usize> {
        crate::matching::best(pending, window).map(|(i, _)| i)
    }

    #[test]
    fn match_prefers_the_window_already_in_place() {
        let a = saved("foot", (1, "1"));
        let b = saved("foot", (5, "5"));
        let pending = vec![&a, &b];
        let window = live("foot", (5, "5"), "0x1");
        assert_eq!(pick_match(&pending, &window), Some(1));
    }

    #[test]
    fn match_falls_back_to_any_window_of_the_class() {
        let a = saved("foot", (1, "1"));
        let pending = vec![&a];
        assert_eq!(
            pick_match(&pending, &live("foot", (9, "9"), "0x1")),
            Some(0)
        );
    }

    #[test]
    fn a_window_that_renamed_itself_still_matches() {
        // Saved as "obsidian"; it maps under that name and then renames.
        let a = saved("obsidian", (2, "2"));
        let pending = vec![&a];
        let window = live_renamed("obsidian-v2", "obsidian", (2, "2"), "0x1");
        assert_eq!(pick_match(&pending, &window), Some(0));
    }

    #[test]
    fn an_exact_class_match_wins_over_an_initial_class_one() {
        let exact = saved("code", (1, "1"));
        let renamed = saved("obsidian", (1, "1"));
        let pending = vec![&renamed, &exact];
        let window = live_renamed("code", "obsidian", (1, "1"), "0x1");
        assert_eq!(
            pick_match(&pending, &window),
            Some(1),
            "the window's current class is the stronger signal"
        );
    }

    #[test]
    fn windows_of_another_class_never_match() {
        let a = saved("foot", (1, "1"));
        let pending = vec![&a];
        assert_eq!(pick_match(&pending, &live("kitty", (1, "1"), "0x1")), None);
    }

    #[test]
    fn a_correctly_placed_window_needs_no_work() {
        assert!(!needs_placement(
            &saved("foot", (1, "1")),
            &live("foot", (1, "1"), "0x1")
        ));
    }

    #[test]
    fn a_window_on_the_wrong_workspace_needs_placement() {
        assert!(needs_placement(
            &saved("foot", (1, "1")),
            &live("foot", (4, "4"), "0x1")
        ));
    }

    #[test]
    fn a_floating_window_that_came_back_tiled_needs_placement() {
        let mut s = saved("foot", (1, "1"));
        s.floating = true;
        assert!(needs_placement(&s, &live("foot", (1, "1"), "0x1")));
    }

    #[test]
    fn pinned_and_fullscreen_states_are_always_reapplied() {
        let mut s = saved("foot", (1, "1"));
        s.pinned = true;
        assert!(needs_placement(&s, &live("foot", (1, "1"), "0x1")));
        s.pinned = false;
        s.fullscreen = 2;
        assert!(needs_placement(&s, &live("foot", (1, "1"), "0x1")));
    }

    // ── end to end against the mock compositor ──

    // ── merging into a live desktop ──

    fn merging() -> RestoreOptions {
        RestoreOptions {
            missing_only: true,
            ..Default::default()
        }
    }

    #[test]
    fn merging_launches_only_what_is_missing() {
        let session = session_of(vec![
            saved("foot", (1, "1")),
            saved("foot", (2, "2")),
            saved("google-chrome", (3, "3")),
        ]);
        // One foot is already up; the other foot and Chrome are not.
        let hypr = MockHyprland::new(vec![vec![live("foot", (1, "1"), "0xlive")]]);
        let report = restore_session(&session, &hypr, &fast_config(), &merging()).unwrap();

        assert_eq!(report.already_open, 1);
        assert_eq!(report.spawned, 2);
        let spawns: Vec<_> = hypr
            .calls()
            .into_iter()
            .filter(|c| c.contains("exec_cmd"))
            .collect();
        assert_eq!(spawns.len(), 2);
        assert!(spawns.iter().any(|c| c.contains("[[google-chrome]]")));
    }

    #[test]
    fn merging_does_not_disturb_windows_that_are_already_open() {
        let session = session_of(vec![saved("foot", (1, "1"))]);
        // The live window sits on the wrong workspace by the session's
        // reckoning, but the user put it there.
        let hypr = MockHyprland::new(vec![vec![live("foot", (7, "7"), "0xlive")]]);
        restore_session(&session, &hypr, &fast_config(), &merging()).unwrap();
        assert!(
            !hypr.calls().iter().any(|c| c.contains("window.move")),
            "an already-open window is left where the user has it"
        );
    }

    #[test]
    fn merging_is_allowed_on_a_populated_desktop() {
        let session = session_of(vec![saved("code", (1, "1"))]);
        let busy: Vec<Window> = (0..6)
            .map(|i| live("foot", (1, "1"), &format!("0x{i}")))
            .collect();
        let hypr = MockHyprland::new(vec![busy]);
        let report = restore_session(&session, &hypr, &fast_config(), &merging()).unwrap();
        assert_eq!(report.spawned, 1, "merging is the answer to a busy desktop");
    }

    #[test]
    fn a_second_window_of_a_class_is_still_launched() {
        // Two terminals were saved and one is open: the other is missing.
        let session = session_of(vec![saved("foot", (1, "1")), saved("foot", (2, "2"))]);
        let hypr = MockHyprland::new(vec![vec![live("foot", (1, "1"), "0xlive")]]);
        let report = restore_session(&session, &hypr, &fast_config(), &merging()).unwrap();
        assert_eq!(report.already_open, 1);
        assert_eq!(report.spawned, 1);
    }

    // ── focus and the active view ──

    #[test]
    fn the_focused_client_is_the_lowest_focus_id() {
        let mut a = saved("foot", (1, "1"));
        let mut b = saved("code", (2, "2"));
        a.focus_history_id = 3;
        b.focus_history_id = 0;
        let session = session_of(vec![a, b]);
        assert_eq!(session.focused_client(), Some(1));
    }

    #[test]
    fn on_an_empty_workspace_nothing_had_the_focus() {
        let monitor = |workspace: i32| {
            serde_json::from_value(serde_json::json!({
                "name": "eDP-1", "width": 1920, "height": 1080, "focused": true,
                "active_workspace": { "id": workspace, "name": workspace.to_string() },
            }))
            .unwrap()
        };
        let mut last_used = saved("foot", (1, "1"));
        last_used.focus_history_id = 0;
        let mut session = session_of(vec![last_used]);
        session.monitors = vec![monitor(2)];
        assert_eq!(session.focused_client(), None);
        session.monitors = vec![monitor(1)];
        assert_eq!(session.focused_client(), Some(0));
    }

    #[test]
    fn restore_puts_each_monitor_back_on_its_workspace() {
        let mut session = session_of(vec![saved("foot", (3, "3"))]);
        session.monitors = vec![crate::session::Monitor {
            name: "eDP-1".into(),
            width: 1920,
            height: 1080,
            transform: 0,
            active_workspace: Some(WorkspaceRef::new(3, "3")),
            focused: true,
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            scale: 1.0,
            position: [0, 0],
        }];
        let hypr = MockHyprland::new(vec![vec![]]);
        let report =
            restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert!(report.focus_restored);
        let calls = hypr.calls();
        assert!(calls
            .iter()
            .any(|c| c.contains("focus({ monitor = 'eDP-1' })")));
        assert!(calls
            .iter()
            .any(|c| c.contains("focus({ workspace = '3' })")));
    }

    #[test]
    fn a_scratchpad_is_not_restored_as_the_resting_view() {
        // A special workspace is an overlay; coming back with it open is not
        // where the user left off.
        let mut session = session_of(vec![saved("foot", (1, "1"))]);
        session.monitors = vec![crate::session::Monitor {
            name: "eDP-1".into(),
            width: 1920,
            height: 1080,
            transform: 0,
            active_workspace: Some(WorkspaceRef::new(-99, "special:magic")),
            focused: true,
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            scale: 1.0,
            position: [0, 0],
        }];
        let hypr = MockHyprland::new(vec![vec![]]);
        restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert!(!hypr.calls().iter().any(|c| c.contains("special:magic")));
    }

    #[test]
    fn the_focused_window_is_focused_last() {
        let mut config = fast_config();
        config.general.sweep_timeout_secs = 1;
        let mut a = saved("foot", (1, "1"));
        a.focus_history_id = 0;
        let session = session_of(vec![a]);
        // The window appears during the sweep, which is what lets focus name it.
        let hypr = MockHyprland::new(vec![vec![], vec![live("foot", (1, "1"), "0xfocus")]]);
        restore_session(&session, &hypr, &config, &RestoreOptions::default()).unwrap();
        let calls = hypr.calls();
        let focus = calls.last().expect("a call was made");
        assert!(
            focus.contains("focus({ window = 'address:0xfocus' })"),
            "focus must come last, after every placement: {focus}"
        );
    }

    #[test]
    fn a_window_that_never_appeared_cannot_be_focused() {
        let mut a = saved("foot", (1, "1"));
        a.focus_history_id = 0;
        let session = session_of(vec![a]);
        let hypr = MockHyprland::new(vec![vec![]]); // nothing ever maps
        restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert!(!hypr.calls().iter().any(|c| c.contains("focus({ window")));
    }

    // ── groups ──

    #[test]
    fn grouped_clients_are_collected_into_sets() {
        let mut a = saved("foot", (1, "1"));
        let mut b = saved("foot", (1, "1"));
        let c = saved("code", (2, "2"));
        a.group = Some(0);
        b.group = Some(0);
        let session = session_of(vec![a, b, c]);
        let sets = grouped_sets(&session);
        assert_eq!(sets.len(), 1);
        assert_eq!(sets.get(&0).unwrap(), &vec![0, 1]);
    }

    #[test]
    fn a_group_that_lost_all_but_one_member_is_not_a_group() {
        let mut a = saved("foot", (1, "1"));
        a.group = Some(3);
        assert!(grouped_sets(&session_of(vec![a])).is_empty());
    }

    #[test]
    fn restore_reports_groups_it_cannot_reassemble() {
        let mut a = saved("foot", (1, "1"));
        let mut b = saved("foot", (1, "1"));
        a.group = Some(0);
        b.group = Some(0);
        let session = session_of(vec![a, b]);
        let hypr = MockHyprland::new(vec![vec![]]);
        let opts = RestoreOptions {
            verbose: true,
            ..Default::default()
        };
        let report = restore_session(&session, &hypr, &fast_config(), &opts).unwrap();
        assert_eq!(report.groups_unrestored, 1);
        assert!(
            report.details.iter().any(|d| d.contains("group 0")),
            "the user should be told the windows came back ungrouped"
        );
    }

    // ── multi-monitor ──

    fn on_monitor(class: &str, ws: (i32, &str), monitor: &str) -> SessionClient {
        let mut c = saved(class, ws);
        c.monitor = monitor.to_string();
        c
    }

    #[test]
    fn each_workspace_maps_to_its_monitor() {
        let session = session_of(vec![
            on_monitor("foot", (1, "1"), "eDP-1"),
            on_monitor("code", (2, "2"), "DP-1"),
            on_monitor("chrome", (2, "2"), "DP-1"),
        ]);
        let map = workspace_monitors(&session);
        assert_eq!(map.get("1").unwrap(), "eDP-1");
        assert_eq!(map.get("2").unwrap(), "DP-1");
    }

    #[test]
    fn a_disagreeing_workspace_takes_the_majority_monitor() {
        // A window can move mid-snapshot; the common answer should win.
        let session = session_of(vec![
            on_monitor("a", (3, "3"), "DP-1"),
            on_monitor("b", (3, "3"), "DP-1"),
            on_monitor("c", (3, "3"), "eDP-1"),
        ]);
        assert_eq!(workspace_monitors(&session).get("3").unwrap(), "DP-1");
    }

    #[test]
    fn special_workspaces_are_not_bound_to_a_monitor() {
        // A scratchpad appears on whichever monitor summons it.
        let session = session_of(vec![on_monitor("foot", (-99, "special:magic"), "DP-1")]);
        assert!(workspace_monitors(&session).is_empty());
    }

    #[test]
    fn workspaces_without_a_recorded_monitor_are_skipped() {
        let session = session_of(vec![on_monitor("foot", (1, "1"), "")]);
        assert!(workspace_monitors(&session).is_empty());
    }

    #[test]
    fn the_workspace_move_call_targets_both_by_name() {
        assert_eq!(
            Action::WorkspaceToMonitor {
                workspace: "2".into(),
                monitor: "DP-1".into()
            }
            .to_string(),
            "hl.dsp.workspace.move({ workspace = '2', monitor = 'DP-1' })"
        );
    }

    #[test]
    fn restore_sends_workspaces_back_to_their_monitors() {
        let session = session_of(vec![
            on_monitor("foot", (1, "1"), "eDP-1"),
            on_monitor("code", (2, "2"), "eDP-1"),
        ]);
        let hypr = MockHyprland::new(vec![vec![]]); // mock reports monitor eDP-1
        let report =
            restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert_eq!(report.monitors_placed, 2);
        let moves: Vec<_> = hypr
            .calls()
            .into_iter()
            .filter(|c| c.contains("workspace.move"))
            .collect();
        assert_eq!(moves.len(), 2);
        assert!(moves.iter().any(|c| c.contains("workspace = '1'")));
    }

    #[test]
    fn a_detached_monitor_is_left_alone() {
        // The session was saved docked; this restore is on the road.
        let session = session_of(vec![on_monitor("foot", (1, "1"), "DP-9-not-attached")]);
        let hypr = MockHyprland::new(vec![vec![]]);
        let report =
            restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert_eq!(report.monitors_placed, 0);
        assert!(
            !hypr.calls().iter().any(|c| c.contains("workspace.move")),
            "nothing should be moved to a monitor that is not there"
        );
    }

    #[test]
    fn restore_spawns_every_window_once() {
        let session = session_of(vec![
            saved("foot", (1, "1")),
            saved("google-chrome", (2, "2")),
        ]);
        let hypr = MockHyprland::new(vec![vec![]]);
        let report =
            restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert_eq!(report.spawned, 2);
        // Only the spawns: a restore also issues placement and monitor calls.
        let spawns: Vec<_> = hypr
            .calls()
            .into_iter()
            .filter(|c| c.contains("exec_cmd"))
            .collect();
        assert_eq!(spawns.len(), 2);
        assert!(spawns[0].contains("[[foot]]"));
        assert!(spawns[1].contains("[[google-chrome]]"));
    }

    #[test]
    fn restore_skips_windows_marked_no_spawn() {
        let mut second = saved("google-chrome", (2, "2"));
        second.launch.spawn = false;
        let session = session_of(vec![saved("google-chrome", (1, "1")), second]);
        let hypr = MockHyprland::new(vec![vec![]]);
        let report =
            restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert_eq!(report.spawned, 1);
    }

    #[test]
    fn restore_refuses_to_run_over_a_populated_desktop() {
        let session = session_of(vec![saved("foot", (1, "1"))]);
        let busy: Vec<Window> = (0..5)
            .map(|i| live("foot", (1, "1"), &format!("0x{i}")))
            .collect();
        let hypr = MockHyprland::new(vec![busy]);
        let err = restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default())
            .unwrap_err();
        assert!(matches!(err, RestoreError::DesktopPopulated(5)));
        assert!(
            hypr.calls().is_empty(),
            "nothing may be launched after the refusal"
        );
    }

    #[test]
    fn force_overrides_the_populated_desktop_check() {
        let session = session_of(vec![saved("foot", (1, "1"))]);
        let busy: Vec<Window> = (0..5)
            .map(|i| live("foot", (1, "1"), &format!("0x{i}")))
            .collect();
        let hypr = MockHyprland::new(vec![busy]);
        let opts = RestoreOptions {
            force: true,
            ..Default::default()
        };
        assert!(restore_session(&session, &hypr, &fast_config(), &opts).is_ok());
    }

    #[test]
    fn dry_run_dispatches_nothing_but_reports_everything() {
        let session = session_of(vec![saved("foot", (1, "1"))]);
        let hypr = MockHyprland::new(vec![vec![]]);
        let opts = RestoreOptions {
            dry_run: true,
            verbose: true,
            ..Default::default()
        };
        let report = restore_session(&session, &hypr, &fast_config(), &opts).unwrap();
        assert!(hypr.calls().is_empty());
        assert_eq!(report.spawned, 1);
        assert!(report
            .details
            .iter()
            .any(|d| d.contains("hyprctl dispatch")));
    }

    #[test]
    fn a_failed_spawn_is_counted_and_reported() {
        let session = session_of(vec![saved("foot", (1, "1"))]);
        let mut hypr = MockHyprland::new(vec![vec![]]);
        hypr.reject = Some("unknown dispatcher".to_string());
        let report =
            restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert_eq!(report.failed, 1);
        assert_eq!(report.spawned, 0);
        assert!(report.details[0].starts_with("FAIL spawn foot"));
    }

    #[test]
    fn the_sweep_places_a_window_that_arrived_on_the_wrong_workspace() {
        let mut config = fast_config();
        config.general.sweep_timeout_secs = 1;

        // The window shows up on workspace 1 although it was saved on 5:
        // the single-instance case the exec rules cannot reach.
        let session = session_of(vec![saved("google-chrome", (5, "5"))]);
        let hypr = MockHyprland::new(vec![
            vec![],                                         // pre-spawn snapshot
            vec![live("google-chrome", (1, "1"), "0xnew")], // sweep sees it
        ]);
        let report = restore_session(&session, &hypr, &config, &RestoreOptions::default()).unwrap();

        assert_eq!(report.placed, 1);
        assert_eq!(report.unmatched, 0);
        let move_call = hypr
            .calls()
            .into_iter()
            .find(|c| c.contains("window.move"))
            .expect("the stray window must be moved");
        assert!(move_call.contains("workspace = '5'"));
        assert!(move_call.contains("address:0xnew"));
    }

    #[test]
    fn the_sweep_leaves_correctly_placed_windows_alone() {
        let mut config = fast_config();
        config.general.sweep_timeout_secs = 1;
        let session = session_of(vec![saved("foot", (3, "3"))]);
        let hypr = MockHyprland::new(vec![vec![], vec![live("foot", (3, "3"), "0xnew")]]);
        let report = restore_session(&session, &hypr, &config, &RestoreOptions::default()).unwrap();
        assert_eq!(report.placed, 0);
        assert_eq!(report.unmatched, 0);
        assert!(!hypr.calls().iter().any(|c| c.contains("window.move")));
    }

    #[test]
    fn windows_that_never_appear_are_reported_as_unmatched() {
        let session = session_of(vec![saved("foot", (1, "1"))]);
        let hypr = MockHyprland::new(vec![vec![]]);
        let report =
            restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert_eq!(report.unmatched, 1);
    }
}
