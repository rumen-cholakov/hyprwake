//! Bringing a saved session back.
//!
//! Windows are not launched and then chased. Each program is started through
//! the compositor's own `exec_cmd` dispatcher carrying window rules, so
//! Hyprland places the window the moment it maps — on the right workspace,
//! silently, without stealing focus.
//!
//! Rules only reach windows the compositor can attribute to the process it
//! spawned. Single-instance programs (Electron apps, browsers, Obsidian)
//! hand the request to an existing process and the new window arrives
//! unattributed, so a sweep afterwards pairs stray windows with their saved
//! entry by class and places them explicitly.

use crate::compositor::{Action, Direction, Geometry};
use crate::config::Config;
use crate::hyprctl::{HyprClient, HyprctlClient, HyprctlError};
use crate::layout::{self, ReplayOp};
use crate::logging::log;
use crate::lua::shell_join;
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
    Hyprctl(#[from] HyprctlError),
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
    /// `--topology saved`: refuse unless every saved monitor is attached,
    /// and match them by identity rather than by connector.
    pub saved_topology: bool,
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
    /// Groups rebuilt as groups, every member in.
    pub groups_regrouped: usize,
    /// Whether the view and focus were put back.
    pub focus_restored: bool,
    /// Windows the session wanted that were already open.
    pub already_open: usize,
    /// `--layout-only`: saved windows that are not open, so not placed.
    pub not_open: usize,
    /// Workspaces whose saved split tree was rebuilt, and those where the
    /// rebuild was abandoned part way (the details say why).
    pub layouts_rebuilt: usize,
    pub layouts_abandoned: usize,
    /// Pairings that nothing but saved order decided: several saved windows
    /// were equally good candidates. Each is named in the log.
    pub guessed: usize,
    pub details: Vec<String>,
}

/// A restore that has been decided and passed every check, but not begun.
///
/// Split from carrying it out so a caller can act in between: what is about
/// to be restored is worth keeping a copy of, but only once it is certain
/// that it will be. A refused restore used to overwrite that copy.
pub struct Prepared {
    pub plan: RestorePlan,
    session: Session,
    initial: Vec<HyprClient>,
}

/// Decide a restore against the desktop as it is. Changes nothing.
pub fn prepare(
    session: &Session,
    hyprctl: &dyn HyprctlClient,
    config: &Config,
    opts: &RestoreOptions,
) -> Result<Prepared, RestoreError> {
    let initial = live_windows(hyprctl, config)?;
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
    let (plan, session) =
        plan_against(session, &initial, hyprctl, config, opts, config.use_uwsm())?;
    Ok(Prepared {
        plan,
        session,
        initial,
    })
}

impl Prepared {
    /// What [`run`](Self::run) would do, as text.
    pub fn render(&self, opts: &RestoreOptions) -> RestoreReport {
        crate::plan::render(&self.plan, opts)
    }

    pub fn run(
        self,
        hyprctl: &dyn HyprctlClient,
        config: &Config,
        opts: &RestoreOptions,
    ) -> RestoreReport {
        log(format!(
            "restore: {} saved windows, launching {}{}",
            self.session.clients.len(),
            self.plan.launches,
            if config.use_uwsm() {
                " via uwsm-app"
            } else {
                ""
            }
        ));
        let report = Executor::new(
            &self.plan,
            &self.session,
            hyprctl,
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
    hyprctl: &dyn HyprctlClient,
    config: &Config,
    opts: &RestoreOptions,
) -> Result<RestoreReport, RestoreError> {
    let prepared = prepare(session, hyprctl, config, opts)?;
    Ok(if opts.dry_run {
        prepared.render(opts)
    } else {
        prepared.run(hyprctl, config, opts)
    })
}

fn plan_against(
    session: &Session,
    initial: &[HyprClient],
    hyprctl: &dyn HyprctlClient,
    config: &Config,
    opts: &RestoreOptions,
    use_uwsm: bool,
) -> Result<(RestorePlan, Session), RestoreError> {
    let monitors = match hyprctl.get_monitors() {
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
    // An address from another run of the compositor may by now be some other
    // window's.
    let mut session = session;
    if session.instance.is_none() || session.instance != hyprctl.instance() {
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

/// Where windows wait while the workspace they belong to is put together
/// around them. Special, so nothing about it shows.
const PARKED: &str = "special:hyprwake";

/// Carries a plan out. Every dispatch, sleep and poll of a restore is here.
struct Executor<'a> {
    plan: &'a RestorePlan,
    session: &'a Session,
    hyprctl: &'a dyn HyprctlClient,
    config: &'a Config,
    opts: &'a RestoreOptions,
    report: RestoreReport,

    /// Windows open before the restore, until the sweep takes them as known.
    initial: Vec<HyprClient>,
    /// The window each saved client turned into, as far as is known.
    paired: HashMap<usize, String>,
    /// Those pinned down as they were launched, rather than by the sweep.
    anchors: HashMap<usize, String>,

    /// Windows already on each workspace plus those this restore has
    /// launched there, and the workspace of the last tiled launch that
    /// succeeded: the tiled-order wait is judged on what happened, not on
    /// what was planned, so a failed launch never becomes a wait for a
    /// window that will not come.
    on_workspace: HashMap<String, usize>,
    last_tiled: Option<String>,

    /// Layout rebuilds begun, and those given up on, with why.
    layouts_begun: Vec<String>,
    layouts_abandoned: BTreeMap<String, String>,

    /// Group rebuilds begun, and those given up on, with why.
    groups_begun: Vec<(u32, Vec<String>)>,
    groups_failed: BTreeMap<u32, String>,
    /// Each group's first window, and the member that joined last: Hyprland
    /// puts a joining window right after the focused tab, so focusing the
    /// last one keeps the saved order.
    group_heads: HashMap<u32, String>,
    group_last: HashMap<u32, String>,

    explained_config_manager: bool,
    began: Instant,
    /// Set once it is known whether someone is already using the desktop,
    /// in which case where they are looking is left alone.
    in_use: Option<bool>,
}

impl<'a> Executor<'a> {
    fn new(
        plan: &'a RestorePlan,
        session: &'a Session,
        hyprctl: &'a dyn HyprctlClient,
        config: &'a Config,
        opts: &'a RestoreOptions,
        initial: Vec<HyprClient>,
    ) -> Self {
        let mut on_workspace: HashMap<String, usize> = HashMap::new();
        for window in &initial {
            *on_workspace.entry(window.workspace.selector()).or_default() += 1;
        }
        Executor {
            plan,
            session,
            hyprctl,
            config,
            opts,
            report: RestoreReport {
                already_open: plan.already_open,
                groups_unrestored: plan.groups_unrestored,
                not_open: plan.not_open,
                ..Default::default()
            },
            initial,
            paired: HashMap::new(),
            anchors: HashMap::new(),
            on_workspace,
            last_tiled: None,
            layouts_begun: Vec::new(),
            layouts_abandoned: BTreeMap::new(),
            groups_begun: Vec::new(),
            groups_failed: BTreeMap::new(),
            group_heads: HashMap::new(),
            group_last: HashMap::new(),
            explained_config_manager: false,
            began: Instant::now(),
            in_use: None,
        }
    }

    fn run(mut self) -> RestoreReport {
        for step in &self.plan.steps {
            self.step(step);
        }
        self.sum_up_groups();
        self.sum_up_layouts();
        self.report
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
                self.place(class, &workspace.selector(), calls);
            }
            Step::Spawn {
                class,
                workspace,
                tiled,
                wait_for_previous,
                call,
                ..
            } => self.spawn(class, workspace, *tiled, *wait_for_previous, call),
            Step::SpawnProfile { name, call, .. } => self.spawn_profile(name, call),
            Step::LayoutBegin {
                workspace,
                kind,
                windows,
                confidence,
            } => {
                self.layouts_begun.push(workspace.clone());
                log(format!(
                    "layout: rebuilding workspace {workspace}, a {kind} tree of {windows} \
                     windows at confidence {confidence:.2}"
                ));
            }
            Step::LayoutSpawn {
                client,
                class,
                workspace,
                call,
                ..
            } => self.layout_spawn(*client, class, workspace, call),
            Step::LayoutMessage {
                workspace,
                focus,
                class,
                message,
                call,
            } => self.layout_message(workspace, *focus, class, message, call),
            Step::LayoutSkipped { workspace, reason } => self.note(format!(
                "layout: workspace {workspace} not rebuilt: {reason}"
            )),
            Step::Arrange {
                workspace, kind, ..
            } => self.arrange(workspace, kind),
            Step::GroupBegin { group, classes, .. } => {
                self.groups_begun.push((*group, classes.clone()));
            }
            Step::GroupSpawn {
                group,
                client,
                class,
                workspace,
                first,
                call,
                ..
            } => self.group_spawn(*group, *client, class, workspace, *first, call),
            Step::Regroup {
                group,
                workspace,
                clients,
                classes,
            } => {
                self.groups_begun.push((*group, classes.clone()));
                if let Err(why) = self.regroup(workspace, clients) {
                    self.groups_failed.insert(*group, why);
                }
            }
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

    fn windows(&self) -> Vec<HyprClient> {
        live_windows(self.hyprctl, self.config).unwrap_or_default()
    }

    fn addresses(&self) -> HashSet<String> {
        self.windows().into_iter().map(|w| w.address).collect()
    }

    /// Where the plan puts a saved window: where it was saved, unless its
    /// monitor changed.
    fn target(&self, client: usize) -> SessionClient {
        crate::plan::with_geometry(
            &self.session.clients[client],
            self.plan.geometry.get(&client),
        )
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

    fn launch_failed(&mut self, class: &str, e: &HyprctlError) {
        self.report.failed += 1;
        self.report.details.push(format!("FAIL spawn {class}: {e}"));
        log(format!("spawn failed for {class}: {e}"));
        // Every restore call is a Lua dispatcher. A Hyprland on a legacy
        // hyprland.conf rejects all of them, and a failure per window hides
        // that there is one cause.
        if !self.explained_config_manager && e.to_string().contains("Invalid dispatcher") {
            self.explained_config_manager = true;
            self.announce(
                "this Hyprland is not running the Lua config manager, which every restore call \
                 needs: Hyprland 0.55 or later with a hyprland.lua config. Nothing launched is \
                 at fault."
                    .to_string(),
            );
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
        match self.hyprctl.perform(call) {
            Ok(()) => {
                if tiled {
                    *self.on_workspace.entry(workspace.to_string()).or_default() += 1;
                    self.last_tiled = Some(workspace.to_string());
                }
                self.launched(class, workspace);
            }
            Err(e) => self.launch_failed(class, &e),
        }
    }

    fn spawn_profile(&mut self, name: &str, call: &Action) {
        self.stagger();
        match self.hyprctl.perform(call) {
            Ok(()) => self.report.spawned += 1,
            Err(e) => {
                self.report.failed += 1;
                self.report
                    .details
                    .push(format!("FAIL profile {name}: {e}"));
            }
        }
    }

    // ── layouts, as windows are launched ──

    /// Give up rebuilding a workspace's tree, keeping the first reason.
    fn abandon(&mut self, workspace: &str, why: String) {
        self.layouts_abandoned
            .entry(workspace.to_string())
            .or_insert_with(|| {
                log(format!("layout: workspace {workspace}: {why}"));
                why
            });
    }

    fn layout_spawn(&mut self, client: usize, class: &str, workspace: &str, call: &Action) {
        let known = self.addresses();
        if let Err(e) = self.hyprctl.perform(call) {
            self.launch_failed(class, &e);
            self.abandon(workspace, format!("launching {class} failed"));
            return;
        }
        self.launched(class, workspace);
        if self.layouts_abandoned.contains_key(workspace) {
            return;
        }
        match self.wait_for_new(workspace, &known) {
            Some(address) => {
                self.anchors.insert(client, address);
            }
            None => self.abandon(workspace, format!("{class} did not appear on it in time")),
        }
    }

    fn layout_message(
        &mut self,
        workspace: &str,
        focus: usize,
        class: &str,
        message: &str,
        call: &Action,
    ) {
        if self.layouts_abandoned.contains_key(workspace) {
            return;
        }
        let Some(address) = self.anchors.get(&focus) else {
            self.abandon(
                workspace,
                format!("the {class} window to {message} from is missing"),
            );
            return;
        };
        let sent = self
            .hyprctl
            .perform(&Action::FocusWindow(address.clone()))
            .and_then(|()| self.hyprctl.perform(call));
        if let Err(e) = sent {
            self.abandon(workspace, format!("\"{message}\" was refused: {e}"));
        }
    }

    fn sum_up_layouts(&mut self) {
        for workspace in std::mem::take(&mut self.layouts_begun) {
            match self.layouts_abandoned.get(&workspace) {
                Some(why) => {
                    self.report.layouts_abandoned += 1;
                    self.report.details.push(format!(
                        "layout on workspace {workspace} not rebuilt: {why}; its windows are \
                         there, tiled as they came"
                    ));
                }
                None => {
                    self.report.layouts_rebuilt += 1;
                    self.detail(|| format!("layout on workspace {workspace} rebuilt"));
                }
            }
        }
    }

    // ── layouts, from windows already there ──

    /// Rebuild a workspace's saved tree out of windows that are open.
    ///
    /// All but the tree's first window are parked out of sight, and come
    /// back one at a time through the same steps a launched rebuild takes:
    /// Hyprland places a window that is moved in as it places one that maps.
    /// The first stays, so the workspace does too, on its monitor.
    fn arrange(&mut self, workspace: &str, kind: &str) {
        let Some(tree) = self
            .session
            .workspaces
            .iter()
            .find(|w| w.workspace.selector() == workspace)
            .and_then(|w| w.layout.as_ref())
        else {
            return;
        };
        if self.in_use() {
            return self.note(format!(
                "layout: workspace {workspace} not rebuilt: the desktop is in use"
            ));
        }
        let leaves = layout::leaves(tree);
        let mut members: HashMap<usize, String> = HashMap::new();
        for &leaf in &leaves {
            match self.paired.get(&leaf) {
                Some(address) => {
                    members.insert(leaf, address.clone());
                }
                None => {
                    return self.note(format!(
                        "layout: workspace {workspace} not rebuilt: its {} window is not open",
                        self.session.clients[leaf].class
                    ))
                }
            }
        }
        let here: Vec<HyprClient> = self
            .windows()
            .into_iter()
            .filter(|w| w.workspace.selector() == workspace && !w.floating)
            .collect();
        let expected = |w: &HyprClient| members.values().any(|a| *a == w.address);
        if here.len() != leaves.len() || !here.iter().all(expected) {
            return self.note(format!(
                "layout: workspace {workspace} not rebuilt: other windows are tiled on it"
            ));
        }

        if here.iter().any(|w| w.fullscreen > 0) {
            return self.note(format!(
                "layout: workspace {workspace} not rebuilt: one of its windows is fullscreen"
            ));
        }

        // Already as it was: nothing to do, and nothing to see.
        let opts = layout::LayoutOptions::read(self.hyprctl);
        let rects: Vec<(usize, layout::Rect)> = leaves
            .iter()
            .filter_map(|leaf| {
                let w = here.iter().find(|w| w.address == members[leaf])?;
                Some((*leaf, layout::Rect::new(w.at, w.size)))
            })
            .collect();
        if layout::infer(&rects, &opts).is_some_and(|now| layout::same(tree, &now.tree, 0.01)) {
            return self.detail(|| format!("layout on workspace {workspace} already as saved"));
        }

        self.layouts_begun.push(workspace.to_string());
        log(format!(
            "layout: rearranging workspace {workspace} into a {kind} tree of {} windows",
            leaves.len()
        ));
        if let Err(e) = self.rearrange(workspace, kind, tree, &members) {
            // Whatever is still parked belongs on the workspace.
            for address in members.values() {
                let _ = self.hyprctl.perform(&Action::SendToWorkspace {
                    window: address.clone(),
                    workspace: workspace.to_string(),
                });
            }
            self.abandon(workspace, format!("a step was refused: {e}"));
        }
    }

    fn rearrange(
        &self,
        workspace: &str,
        kind: &str,
        tree: &crate::session::LayoutNode,
        members: &HashMap<usize, String>,
    ) -> Result<(), HyprctlError> {
        let send = |leaf: &usize, to: &str| {
            self.hyprctl.perform(&Action::SendToWorkspace {
                window: members[leaf].clone(),
                workspace: to.to_string(),
            })
        };
        let ops = layout::replay(tree, kind);
        let mut arriving = ops.iter().filter_map(|op| match op {
            ReplayOp::Spawn(leaf) => Some(leaf),
            ReplayOp::Message { .. } => None,
        });
        let first = arriving.next();
        for leaf in arriving {
            send(leaf, PARKED)?;
        }
        for op in &ops {
            match op {
                ReplayOp::Spawn(leaf) if Some(leaf) == first => {}
                ReplayOp::Spawn(leaf) => send(leaf, workspace)?,
                ReplayOp::Message { focus, message } => {
                    self.hyprctl
                        .perform(&Action::FocusWindow(members[focus].clone()))?;
                    self.hyprctl.perform(&Action::Layout(message.clone()))?;
                }
            }
        }
        Ok(())
    }

    // ── groups ──

    fn group_spawn(
        &mut self,
        group: u32,
        client: usize,
        class: &str,
        workspace: &str,
        first: bool,
        call: &Action,
    ) {
        // Each later member must open while the group has focus.
        if !first && !self.groups_failed.contains_key(&group) {
            if let Err(why) = self.focus_group(&self.group_last[&group], &self.group_heads[&group])
            {
                self.groups_failed.insert(group, why);
            }
        }
        let known = self.addresses();
        if let Err(e) = self.hyprctl.perform(call) {
            self.report.failed += 1;
            self.report.details.push(format!("FAIL spawn {class}: {e}"));
            self.groups_failed
                .entry(group)
                .or_insert_with(|| format!("launching {class} failed"));
            return;
        }
        *self.on_workspace.entry(workspace.to_string()).or_default() += 1;
        self.last_tiled = Some(workspace.to_string());
        self.launched(class, workspace);
        if self.groups_failed.contains_key(&group) {
            return;
        }
        let Some(address) = self.wait_for_new(workspace, &known) else {
            self.groups_failed
                .insert(group, format!("{class} did not appear in time"));
            return;
        };
        self.anchors.insert(client, address.clone());
        self.group_last.insert(group, address.clone());
        if first {
            match self.hyprctl.perform(&Action::ToggleGroup {
                window: address.clone(),
            }) {
                Ok(()) => {
                    self.group_heads.insert(group, address);
                }
                Err(e) => {
                    self.groups_failed
                        .insert(group, format!("making {class} a group failed: {e}"));
                }
            }
        } else if !self.in_group(&address, &self.group_heads[&group]) {
            self.groups_failed.insert(
                group,
                format!(
                    "{class} opened beside the group, not in it — focus may have moved to a \
                     window that mapped late, or group:auto_group is off"
                ),
            );
        }
    }

    /// Put windows that are open into one group, tabs in the order given.
    ///
    /// A window joins the group *beside* it, so each is taken off the
    /// workspace and brought back next to the focused group first; which
    /// side it lands on depends on the shape of the space, so every side is
    /// tried and membership checked.
    fn regroup(&self, workspace: &str, clients: &[usize]) -> Result<(), String> {
        let class = |c: &usize| &self.session.clients[*c].class;
        let mut members = Vec::new();
        for c in clients {
            let address = self
                .paired
                .get(c)
                .ok_or_else(|| format!("its {} window is not open", class(c)))?;
            members.push((class(c), address.clone()));
        }
        let live = self.windows();
        let window = |address: &str| live.iter().find(|w| w.address == address);
        let (_, head) = &members[0];
        let tabs = window(head).map(|w| w.grouped.clone()).unwrap_or_default();
        if tabs.iter().eq(members.iter().map(|(_, a)| a)) {
            return Ok(());
        }
        // Another group's member, or this group in another order: start from
        // windows that are in none.
        for (_, address) in &members {
            if window(address).is_some_and(|w| !w.grouped.is_empty()) {
                return Err(
                    "some of its windows are already grouped differently, and taking that \
                     group apart is left to you"
                        .into(),
                );
            }
        }
        let ask = |action: Action| self.hyprctl.perform(&action).map_err(|e| e.to_string());
        let send = |address: &str, to: &str| {
            ask(Action::SendToWorkspace {
                window: address.to_string(),
                workspace: to.to_string(),
            })
        };
        ask(Action::ToggleGroup {
            window: head.clone(),
        })?;
        for pair in members.windows(2) {
            let [(_, last), (class, address)] = pair else {
                continue;
            };
            send(address, PARKED)?;
            let joined = self.focus_group(last, head).and_then(|()| {
                send(address, workspace)?;
                // With group:auto_group a window moved in may join by itself.
                for side in Direction::ALL {
                    if self.in_group(address, head) {
                        return Ok(());
                    }
                    let _ = self.hyprctl.perform(&Action::JoinGroup {
                        window: address.clone(),
                        side,
                    });
                }
                if self.in_group(address, head) {
                    Ok(())
                } else {
                    Err(format!("{class} would not join it from any side"))
                }
            });
            if let Err(why) = joined {
                let _ = send(address, workspace);
                return Err(why);
            }
        }
        Ok(())
    }

    /// Focus the group at its member `tab`, and check the focus held: a
    /// window that maps late can take it, and a member launched then would
    /// open beside the group instead of in it. `head` is the group's first
    /// window.
    fn focus_group(&self, tab: &str, head: &str) -> Result<(), String> {
        for _ in 0..2 {
            self.hyprctl
                .perform(&Action::FocusWindow(tab.to_string()))
                .map_err(|e| format!("focusing the group failed: {e}"))?;
            let focused = self.windows().into_iter().find(|w| w.focus_history_id == 0);
            if focused.is_some_and(|w| w.address == head || w.grouped.iter().any(|a| a == head)) {
                return Ok(());
            }
        }
        Err("focus would not stay on the group; another window kept taking it".into())
    }

    /// Whether the window at `address` is in the group whose first window is
    /// `head`.
    fn in_group(&self, address: &str, head: &str) -> bool {
        self.windows()
            .iter()
            .any(|w| w.address == address && w.grouped.iter().any(|a| a == head))
    }

    fn sum_up_groups(&mut self) {
        for (group, classes) in std::mem::take(&mut self.groups_begun) {
            match self.groups_failed.get(&group) {
                Some(why) => {
                    self.report.groups_unrestored += 1;
                    let why = format!("rebuilding it failed: {why}");
                    self.announce(Step::group_note(group, &classes, &why));
                }
                None => {
                    self.report.groups_regrouped += 1;
                    self.note(format!("group {group} rebuilt: {}", classes.join(", ")));
                }
            }
        }
    }

    // ── placing ──

    /// Send what puts one window where it was, and count how it went.
    fn place(&mut self, class: &str, workspace: &str, calls: &[Action]) {
        let mut ok = true;
        for call in calls {
            if let Err(e) = self.hyprctl.perform(call) {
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
    /// entries, and place the ones the launch rules could not reach.
    fn sweep(&mut self, expect: &[usize]) {
        // Windows a layout or group rebuild already pinned down are paired,
        // not swept: the sweep could hand them to another saved entry of the
        // same class.
        let mut seen: HashSet<String> = std::mem::take(&mut self.initial)
            .into_iter()
            .map(|c| c.address)
            .collect();
        seen.extend(self.anchors.values().cloned());
        self.paired
            .extend(self.anchors.iter().map(|(i, a)| (*i, a.clone())));

        let mut pending: Vec<(usize, SessionClient)> = expect
            .iter()
            .filter(|i| !self.anchors.contains_key(i))
            .map(|&i| (i, self.target(i)))
            .collect();
        let deadline = Instant::now() + Duration::from_secs(self.config.general.sweep_timeout_secs);
        let poll = Duration::from_millis(self.config.general.sweep_poll_ms);

        while !pending.is_empty() && Instant::now() < deadline {
            sleep(poll);
            let now = match live_windows(self.hyprctl, self.config) {
                Ok(w) => w,
                Err(e) => {
                    log(format!("sweep: query failed: {e}"));
                    continue;
                }
            };
            for window in now {
                if seen.contains(&window.address) {
                    continue;
                }
                let candidates: Vec<&SessionClient> = pending.iter().map(|(_, c)| c).collect();
                let Some((at, basis)) = crate::matching::best(&candidates, &window) else {
                    continue;
                };
                let (index, saved) = pending.remove(at);
                seen.insert(window.address.clone());
                self.paired.insert(index, window.address.clone());
                self.note(format!(
                    "paired {} → {} ({basis})",
                    saved.class, window.address
                ));
                if basis.tied > 0 {
                    self.report.guessed += 1;
                }
                if needs_placement(&saved, &window) {
                    let calls = placement(&saved, &window.address);
                    self.place(&saved.class, &saved.workspace.selector(), &calls);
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
        match self.hyprctl.perform(call) {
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
        match self.hyprctl.perform(call) {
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
        let ours: HashSet<&String> = self.paired.values().chain(self.anchors.values()).collect();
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

    /// The address of a window that maps on `workspace` and is not one of
    /// `known`, or `None` once the wait runs out.
    fn wait_for_new(&self, workspace: &str, known: &HashSet<String>) -> Option<String> {
        let budget = match self.config.general.tiled_map_timeout_ms {
            0 => LAYOUT_MAP_TIMEOUT_MS,
            ms => ms,
        };
        self.poll_windows(budget, |windows| {
            windows
                .iter()
                .find(|w| w.workspace.selector() == workspace && !known.contains(&w.address))
                .map(|w| w.address.clone())
        })
    }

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

    fn poll_windows<T>(
        &self,
        budget_ms: u64,
        look: impl Fn(&[HyprClient]) -> Option<T>,
    ) -> Option<T> {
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

/// How long a window launched for a layout rebuild may take to map, when
/// `tiled_map_timeout_ms` is 0. Rebuilding cannot go on without it: the next
/// split is made from it.
const LAYOUT_MAP_TIMEOUT_MS: u64 = 10_000;

/// How often to look while waiting for a window. Short, because the thing
/// being waited on is usually a terminal that maps in a few milliseconds.
const MAP_POLL_MS: u64 = 10;

/// Whether a window still needs correcting to be as it was saved.
pub fn needs_placement(saved: &SessionClient, window: &HyprClient) -> bool {
    let misplaced = !saved.workspace.same(&window.workspace);
    let geometry_off =
        saved.floating && (!window.floating || window.at != saved.at || window.size != saved.size);
    misplaced
        || geometry_off
        || saved.fullscreen != window.fullscreen && saved.fullscreen > 0
        || saved.pinned && !window.pinned
}

/// The window groups recorded in a session, as sets of client indices.
///
/// Hyprland 0.56 offers no way to put a window into an existing group by
/// address, so rebuilding one takes a detour (`Executor::group_spawn` and
/// `Executor::regroup`), and where none is taken the restore says so rather
/// than leaving the user to notice.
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
pub fn launch(command: &str, workspace: &WorkspaceRef, client: &SessionClient) -> Action {
    Action::Launch {
        command: command.to_string(),
        workspace: workspace.selector(),
        float: client.floating.then_some(Geometry {
            at: client.at,
            size: client.size,
        }),
        pinned: client.pinned,
    }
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
fn live_windows(
    hyprctl: &dyn HyprctlClient,
    config: &Config,
) -> Result<Vec<HyprClient>, RestoreError> {
    Ok(hyprctl
        .get_clients()?
        .into_iter()
        .filter(|c| c.is_restorable() && !config.is_ignored(&c.class))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hyprctl::mock::MockHyprctl;
    use crate::hyprctl::HyprClient;
    use crate::session::{BrowserProfile, LaunchInfo};
    use chrono::Utc;

    // What Hyprland is sent, as text: these tests pin the calls themselves.
    fn exec_call(command: &str, ws: &WorkspaceRef, client: &SessionClient) -> String {
        launch(command, ws, client).to_string()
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
            identity: Default::default(),
            launch: LaunchInfo {
                argv: vec![class.to_string()],
                spawn: true,
                provider: None,
                provider_state: None,
            },
        }
    }

    fn live_renamed(class: &str, initial: &str, ws: (i32, &str), addr: &str) -> HyprClient {
        let mut c = live(class, ws, addr);
        c.initial_class = initial.to_string();
        c
    }

    fn live(class: &str, ws: (i32, &str), addr: &str) -> HyprClient {
        HyprClient {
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
            monitors: vec![],
            clients,
            browser_profiles: vec![],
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

    impl HyprctlClient for SlowMaps {
        fn get_clients(&self) -> Result<Vec<HyprClient>, crate::hyprctl::HyprctlError> {
            *self.polls.borrow_mut() += 1;
            let now = *self.polls.borrow();
            let mapped: Vec<HyprClient> = self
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
        fn get_monitors(
            &self,
        ) -> Result<Vec<crate::hyprctl::HyprMonitor>, crate::hyprctl::HyprctlError> {
            Ok(vec![])
        }
        fn dispatch(&self, call: &str) -> Result<(), crate::hyprctl::HyprctlError> {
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
        fn get_hyprland_version(&self) -> Result<String, crate::hyprctl::HyprctlError> {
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

    fn mixed_arrivals() -> Vec<HyprClient> {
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
        frames: Vec<Vec<HyprClient>>,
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
        let mut hypr = MockHyprctl::new(case.frames.clone());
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
        let mut hypr = MockHyprctl::new(vec![vec![]]);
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
        let mut hypr = MockHyprctl::new(vec![vec![]]);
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
        let mut hypr = MockHyprctl::new(vec![vec![], vec![arrived]]);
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
        let mut hypr = MockHyprctl::new(vec![vec![]]);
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

    // ── layout rebuild ──

    /// A compositor that maps each launched window one poll later, on the
    /// workspace its launch rule names, and logs every dispatch in order.
    /// Classes in `never` launch but never map.
    struct Tiler {
        launched: RefCell<Vec<(String, String, usize)>>,
        polls: RefCell<usize>,
        log: RefCell<Vec<String>>,
        never: Vec<String>,
    }

    impl Tiler {
        fn new(never: &[&str]) -> Self {
            Tiler {
                launched: RefCell::new(vec![]),
                polls: RefCell::new(0),
                log: RefCell::new(vec![]),
                never: never.iter().map(|s| s.to_string()).collect(),
            }
        }
        fn log(&self) -> Vec<String> {
            self.log.borrow().clone()
        }
    }

    impl HyprctlClient for Tiler {
        fn get_clients(&self) -> Result<Vec<HyprClient>, crate::hyprctl::HyprctlError> {
            *self.polls.borrow_mut() += 1;
            let now = *self.polls.borrow();
            Ok(self
                .launched
                .borrow()
                .iter()
                .enumerate()
                .filter(|(_, (class, _, at))| now >= *at && !self.never.contains(class))
                .map(|(i, (class, ws, _))| {
                    live(class, (ws.parse().unwrap(), ws), &format!("0x{i}"))
                })
                .collect())
        }
        fn get_monitors(
            &self,
        ) -> Result<Vec<crate::hyprctl::HyprMonitor>, crate::hyprctl::HyprctlError> {
            Ok(vec![])
        }
        fn dispatch(&self, call: &str) -> Result<(), crate::hyprctl::HyprctlError> {
            if let Some(rest) = call.strip_prefix("hl.dsp.exec_cmd([[") {
                let class = rest.split("]]").next().unwrap().to_string();
                let ws = call
                    .split("workspace = '")
                    .nth(1)
                    .and_then(|s| s.split(' ').next())
                    .unwrap()
                    .to_string();
                let at = *self.polls.borrow() + 1;
                self.launched.borrow_mut().push((class.clone(), ws, at));
                self.log.borrow_mut().push(format!("launch {class}"));
            } else if let Some(rest) = call.strip_prefix("hl.dsp.focus({ window = 'address:") {
                let address = rest.split('\'').next().unwrap();
                let i: usize = address.trim_start_matches("0x").parse().unwrap();
                let class = self.launched.borrow()[i].0.clone();
                self.log.borrow_mut().push(format!("focus {class}"));
            } else if let Some(rest) = call.strip_prefix("hl.dsp.layout('") {
                self.log
                    .borrow_mut()
                    .push(format!("layout {}", rest.trim_end_matches("')")));
            }
            Ok(())
        }
        fn get_hyprland_version(&self) -> Result<String, crate::hyprctl::HyprctlError> {
            Ok("0.56.2".into())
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
            layout_kind: Some("dwindle".into()),
            layout_confidence: Some(confidence),
        }];
        s
    }

    fn layout_config(mode: crate::config::LayoutMode) -> Config {
        let mut c = fast_config();
        c.general.sweep_timeout_secs = 1;
        c.general.tiled_map_timeout_ms = 300;
        c.restore.layout = mode;
        c
    }

    #[test]
    fn a_saved_tree_is_rebuilt_split_by_split() {
        let hypr = Tiler::new(&[]);
        let report = restore_session(
            &layout_session(0.95),
            &hypr,
            &layout_config(crate::config::LayoutMode::BestEffort),
            &RestoreOptions::default(),
        )
        .unwrap();
        assert_eq!(
            hypr.log(),
            vec![
                "launch foot",
                "focus foot",
                "layout preselect r",
                "launch code",
                "focus foot",
                "layout splitratio 1.200 exact",
                "focus code",
                "layout preselect d",
                "launch kitty",
                "focus code",
                "layout splitratio 0.600 exact",
                // The restore ends on the window that had focus, which the
                // rebuild already knows.
                "focus foot",
            ]
        );
        assert_eq!(report.layouts_rebuilt, 1);
        assert_eq!(report.spawned, 3);
        assert_eq!(report.unmatched, 0, "rebuilt windows are already paired");
    }

    #[test]
    fn a_window_that_never_maps_abandons_the_rebuild_but_not_the_restore() {
        let hypr = Tiler::new(&["code"]);
        let report = restore_session(
            &layout_session(0.95),
            &hypr,
            &layout_config(crate::config::LayoutMode::BestEffort),
            &RestoreOptions::default(),
        )
        .unwrap();
        let log = hypr.log();
        assert!(log.contains(&"launch kitty".to_string()), "{log:?}");
        assert!(
            !log.iter().any(|l| l.contains("preselect d")),
            "no split is made from a window that is not there: {log:?}"
        );
        assert_eq!(report.layouts_abandoned, 1);
        assert!(
            report
                .details
                .iter()
                .any(|d| d.contains("workspace 3 not rebuilt") && d.contains("code")),
            "{:?}",
            report.details
        );
    }

    #[test]
    fn a_tree_below_the_confidence_bar_is_launched_in_reading_order() {
        let hypr = Tiler::new(&[]);
        let opts = RestoreOptions {
            dry_run: true,
            verbose: true,
            ..Default::default()
        };
        let low = layout_session(0.4);
        let config = layout_config(crate::config::LayoutMode::BestEffort);
        let report = restore_session(&low, &hypr, &config, &opts).unwrap();
        assert!(
            report.details[0].contains("not rebuilt") && report.details[0].contains("0.40"),
            "{:?}",
            report.details
        );
        assert!(!report.details.iter().any(|d| d.contains("preselect")));

        let strict = layout_config(crate::config::LayoutMode::Strict);
        let report = restore_session(&low, &hypr, &strict, &opts).unwrap();
        assert!(
            report.details[0].starts_with("[layout] workspace 3: rebuilding a dwindle tree of 3"),
            "{:?}",
            report.details
        );
        assert!(report
            .details
            .iter()
            .any(|d| d.contains("hl.dsp.layout('preselect r')")));
    }

    // ── window groups ──

    /// A compositor with groups: launches map on the next poll on the
    /// workspace their rule names; `group.toggle` makes a window a group;
    /// focus moves to a window by address; and, as `group:auto_group` does,
    /// a window opening while a group has focus joins it — unless
    /// `auto_group` is off.
    /// One window in the [`Grouper`]: address, class, workspace, the group
    /// it is in, and the poll on which it maps.
    type FakeWindow = (String, String, String, Vec<String>, usize);

    struct Grouper {
        windows: RefCell<Vec<FakeWindow>>,
        focused: RefCell<Option<String>>,
        polls: RefCell<usize>,
        auto_group: bool,
    }

    impl Grouper {
        fn new(auto_group: bool) -> Self {
            Grouper {
                windows: RefCell::new(vec![]),
                focused: RefCell::new(None),
                polls: RefCell::new(0),
                auto_group,
            }
        }
        fn groups(&self) -> Vec<Vec<String>> {
            let mut out: Vec<Vec<String>> = Vec::new();
            for (_, _, _, grouped, _) in self.windows.borrow().iter() {
                if grouped.len() > 1 && !out.contains(grouped) {
                    out.push(grouped.clone());
                }
            }
            out
        }
        fn class_of(&self, address: &str) -> String {
            self.windows
                .borrow()
                .iter()
                .find(|w| w.0 == address)
                .map(|w| w.1.clone())
                .unwrap()
        }
    }

    impl HyprctlClient for Grouper {
        fn get_clients(&self) -> Result<Vec<HyprClient>, crate::hyprctl::HyprctlError> {
            *self.polls.borrow_mut() += 1;
            let now = *self.polls.borrow();
            let focused = self.focused.borrow().clone();
            Ok(self
                .windows
                .borrow()
                .iter()
                .filter(|w| now >= w.4)
                .map(|(addr, class, ws, grouped, _)| {
                    let mut c = live(class, (ws.parse().unwrap(), ws), addr);
                    c.grouped = grouped.clone();
                    c.focus_history_id = if focused.as_deref() == Some(addr) {
                        0
                    } else {
                        1
                    };
                    c
                })
                .collect())
        }
        fn get_monitors(
            &self,
        ) -> Result<Vec<crate::hyprctl::HyprMonitor>, crate::hyprctl::HyprctlError> {
            Ok(vec![])
        }
        fn dispatch(&self, call: &str) -> Result<(), crate::hyprctl::HyprctlError> {
            let address_in = |call: &str| {
                call.split("address:")
                    .nth(1)
                    .map(|s| s.split('\'').next().unwrap().to_string())
            };
            if let Some(rest) = call.strip_prefix("hl.dsp.exec_cmd([[") {
                let class = rest.split("]]").next().unwrap().to_string();
                let ws = call
                    .split("workspace = '")
                    .nth(1)
                    .and_then(|s| s.split(' ').next())
                    .unwrap()
                    .to_string();
                let mut windows = self.windows.borrow_mut();
                let address = format!("0x{}", windows.len());
                // auto_group: join the focused group if it is on this workspace.
                let host = self.focused.borrow().clone().and_then(|f| {
                    windows
                        .iter()
                        .find(|w| w.0 == f && w.2 == ws && !w.3.is_empty())
                        .map(|w| w.3.clone())
                });
                let grouped = match host.filter(|_| self.auto_group) {
                    Some(mut members) => {
                        // Hyprland inserts after the focused tab.
                        let focused = self.focused.borrow().clone().unwrap();
                        let at = members.iter().position(|m| *m == focused).unwrap() + 1;
                        members.insert(at, address.clone());
                        for w in windows.iter_mut().filter(|w| members.contains(&w.0)) {
                            w.3 = members.clone();
                        }
                        members
                    }
                    None => vec![],
                };
                let maps_at = *self.polls.borrow() + 1;
                windows.push((address.clone(), class, ws, grouped, maps_at));
                *self.focused.borrow_mut() = Some(address);
            } else if call.starts_with("hl.dsp.group.toggle(") {
                let a = address_in(call).unwrap();
                for w in self.windows.borrow_mut().iter_mut().filter(|w| w.0 == a) {
                    w.3 = vec![a.clone()];
                }
            } else if call.starts_with("hl.dsp.focus({ window") {
                *self.focused.borrow_mut() = address_in(call);
            }
            Ok(())
        }
        fn get_hyprland_version(&self) -> Result<String, crate::hyprctl::HyprctlError> {
            Ok("0.56.2".into())
        }
    }

    /// Three terminals tabbed in one group on workspace 4, saved in the
    /// group-bar order b, c, a.
    fn grouped_session() -> Session {
        let mut members = vec![
            saved("a", (4, "4")),
            saved("b", (4, "4")),
            saved("c", (4, "4")),
        ];
        for (client, position) in members.iter_mut().zip([2, 0, 1]) {
            client.group = Some(0);
            client.group_position = Some(position);
        }
        session_of(members)
    }

    fn regroup_config() -> Config {
        let mut c = fast_config();
        c.general.sweep_timeout_secs = 1;
        c.general.tiled_map_timeout_ms = 300;
        c.restore.groups = crate::config::GroupMode::Regroup;
        c
    }

    #[test]
    fn a_group_is_rebuilt_in_its_saved_order() {
        let hypr = Grouper::new(true);
        let report = restore_session(
            &grouped_session(),
            &hypr,
            &regroup_config(),
            &RestoreOptions::default(),
        )
        .unwrap();
        let groups = hypr.groups();
        assert_eq!(groups.len(), 1, "{groups:?}");
        let order: Vec<String> = groups[0].iter().map(|a| hypr.class_of(a)).collect();
        assert_eq!(order, vec!["b", "c", "a"]);
        assert_eq!(report.groups_regrouped, 1);
        assert_eq!(report.groups_unrestored, 0);
        assert_eq!(report.unmatched, 0, "group members are paired as they map");
    }

    #[test]
    fn a_member_that_opens_beside_the_group_is_reported_not_forced() {
        let hypr = Grouper::new(false);
        let report = restore_session(
            &grouped_session(),
            &hypr,
            &regroup_config(),
            &RestoreOptions::default(),
        )
        .unwrap();
        assert_eq!(report.spawned, 3, "every member is still launched");
        assert_eq!(report.groups_regrouped, 0);
        assert_eq!(report.groups_unrestored, 1);
        assert!(
            report
                .details
                .iter()
                .any(|d| d.contains("opened beside the group") && d.contains("auto_group")),
            "{:?}",
            report.details
        );
    }

    #[test]
    fn groups_stay_separate_unless_asked_and_say_how_to_ask() {
        let hypr = Grouper::new(true);
        let opts = RestoreOptions {
            verbose: true,
            ..Default::default()
        };
        let report = restore_session(
            &grouped_session(),
            &hypr,
            &layout_config(crate::config::LayoutMode::ReadingOrder),
            &opts,
        )
        .unwrap();
        assert!(hypr.groups().is_empty());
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
        let hypr = MockHyprctl::new(vec![vec![]]);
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
        let hypr = MockHyprctl::new(vec![vec![]]);
        let report = restore_session(&session, &hypr, &config, &RestoreOptions::default()).unwrap();
        assert!(
            hypr.calls()
                .iter()
                .any(|c| c.contains("exec_cmd([[mailapp --tray]], { workspace = '2 silent' })")),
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

    fn pick_match(
        pending: &[&SessionClient],
        window: &crate::hyprctl::HyprClient,
    ) -> Option<usize> {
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
        let hypr = MockHyprctl::new(vec![vec![live("foot", (1, "1"), "0xlive")]]);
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
        let hypr = MockHyprctl::new(vec![vec![live("foot", (7, "7"), "0xlive")]]);
        restore_session(&session, &hypr, &fast_config(), &merging()).unwrap();
        assert!(
            !hypr.calls().iter().any(|c| c.contains("window.move")),
            "an already-open window is left where the user has it"
        );
    }

    #[test]
    fn merging_is_allowed_on_a_populated_desktop() {
        let session = session_of(vec![saved("code", (1, "1"))]);
        let busy: Vec<HyprClient> = (0..6)
            .map(|i| live("foot", (1, "1"), &format!("0x{i}")))
            .collect();
        let hypr = MockHyprctl::new(vec![busy]);
        let report = restore_session(&session, &hypr, &fast_config(), &merging()).unwrap();
        assert_eq!(report.spawned, 1, "merging is the answer to a busy desktop");
    }

    #[test]
    fn a_second_window_of_a_class_is_still_launched() {
        // Two terminals were saved and one is open: the other is missing.
        let session = session_of(vec![saved("foot", (1, "1")), saved("foot", (2, "2"))]);
        let hypr = MockHyprctl::new(vec![vec![live("foot", (1, "1"), "0xlive")]]);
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
        let hypr = MockHyprctl::new(vec![vec![]]);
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
        let hypr = MockHyprctl::new(vec![vec![]]);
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
        let hypr = MockHyprctl::new(vec![vec![], vec![live("foot", (1, "1"), "0xfocus")]]);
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
        let hypr = MockHyprctl::new(vec![vec![]]); // nothing ever maps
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
        let hypr = MockHyprctl::new(vec![vec![]]);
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
        let hypr = MockHyprctl::new(vec![vec![]]); // mock reports monitor eDP-1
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
        let hypr = MockHyprctl::new(vec![vec![]]);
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
        let hypr = MockHyprctl::new(vec![vec![]]);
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
        let hypr = MockHyprctl::new(vec![vec![]]);
        let report =
            restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert_eq!(report.spawned, 1);
    }

    #[test]
    fn restore_refuses_to_run_over_a_populated_desktop() {
        let session = session_of(vec![saved("foot", (1, "1"))]);
        let busy: Vec<HyprClient> = (0..5)
            .map(|i| live("foot", (1, "1"), &format!("0x{i}")))
            .collect();
        let hypr = MockHyprctl::new(vec![busy]);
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
        let busy: Vec<HyprClient> = (0..5)
            .map(|i| live("foot", (1, "1"), &format!("0x{i}")))
            .collect();
        let hypr = MockHyprctl::new(vec![busy]);
        let opts = RestoreOptions {
            force: true,
            ..Default::default()
        };
        assert!(restore_session(&session, &hypr, &fast_config(), &opts).is_ok());
    }

    #[test]
    fn dry_run_dispatches_nothing_but_reports_everything() {
        let session = session_of(vec![saved("foot", (1, "1"))]);
        let hypr = MockHyprctl::new(vec![vec![]]);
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
        let mut hypr = MockHyprctl::new(vec![vec![]]);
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
        let hypr = MockHyprctl::new(vec![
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
        let hypr = MockHyprctl::new(vec![vec![], vec![live("foot", (3, "3"), "0xnew")]]);
        let report = restore_session(&session, &hypr, &config, &RestoreOptions::default()).unwrap();
        assert_eq!(report.placed, 0);
        assert_eq!(report.unmatched, 0);
        assert!(!hypr.calls().iter().any(|c| c.contains("window.move")));
    }

    #[test]
    fn windows_that_never_appear_are_reported_as_unmatched() {
        let session = session_of(vec![saved("foot", (1, "1"))]);
        let hypr = MockHyprctl::new(vec![vec![]]);
        let report =
            restore_session(&session, &hypr, &fast_config(), &RestoreOptions::default()).unwrap();
        assert_eq!(report.unmatched, 1);
    }
}
