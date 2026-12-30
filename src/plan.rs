//! What a restore will do, decided before anything is done.
//!
//! [`plan`] is pure: it reads the saved session and a snapshot of the live
//! desktop and returns the steps, with no compositor and no clock. [`render`]
//! turns a plan into the dry-run text, and `restore::Executor` carries one out,
//! owning every dispatch, sleep and poll. Dry-run and live restore walk the
//! same description, so a new kind of step — layout replay — extends the plan
//! instead of forking restore a third time.
//!
//! The sweep stays reactive and belongs to the executor: single-instance
//! programs produce windows no plan can name in advance. The plan says which
//! saved windows it expects; the executor pairs whatever arrives.

use crate::browsers::profile_argv;
use crate::compositor::Action;
pub use crate::compositor::Geometry;
use crate::config::Config;
use crate::config::MissingMonitor;
use crate::config::{GroupMode, LayoutMode};
use crate::hyprctl::{focus_unknown, toggle_group_unknown, HyprClient, HyprMonitor};
use crate::layout::{self, ReplayOp};
use crate::matching;
use crate::provider::ProviderSet;
use crate::restore::{
    grouped_sets, launch, launch_command, needs_placement, placement, workspace_monitors,
    RestoreOptions, RestoreReport,
};
use crate::session::{LayoutNode, Session, SessionClient, Workspace};
use crate::topology::{self, Placement};
use crate::workspace::WorkspaceRef;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};

/// One thing a restore does. Serialised for `restore --dry-run --json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum Step {
    /// An external provider's relaunch helper was asked what to start for a
    /// saved window. `reply` is what it printed, verbatim; `rejected` says
    /// why it was not used, in which case the saved argv is launched.
    ExternalRelaunch {
        client: usize,
        class: String,
        provider: String,
        reply: Option<String>,
        rejected: Option<String>,
    },
    /// `--missing-only`: this saved window is already on screen, as the
    /// window at `address`.
    AlreadyOpen {
        client: usize,
        class: String,
        address: String,
    },
    /// `--layout-only`: put the open window at `address` where this saved
    /// one was.
    Place {
        client: usize,
        class: String,
        address: String,
        calls: Vec<Action>,
    },
    /// Launch a saved window's program, with rules that place it as it maps.
    Spawn {
        client: usize,
        class: String,
        workspace: String,
        /// Tiled windows are launched one at a time per workspace: dwindle
        /// tiles in the order windows *map*, so a fast terminal launched
        /// second would otherwise overtake a slow browser launched first.
        tiled: bool,
        /// Wait for the previous tiled window on this workspace to map first.
        wait_for_previous: bool,
        command: String,
        call: Action,
    },
    /// A workspace whose saved split tree is rebuilt, split by split, before
    /// anything else is launched onto it.
    LayoutBegin {
        workspace: String,
        kind: String,
        windows: usize,
        confidence: f32,
    },
    /// Launch a window of a tree being rebuilt and wait for it to map: the
    /// steps after it focus it to split or size it.
    LayoutSpawn {
        client: usize,
        class: String,
        workspace: String,
        command: String,
        call: Action,
    },
    /// Focus a window of a tree being rebuilt, then send the layout `call`.
    LayoutMessage {
        workspace: String,
        focus: usize,
        class: String,
        message: String,
        call: Action,
    },
    /// A saved tree that is not rebuilt, and why. Its windows are launched in
    /// reading order instead.
    LayoutSkipped { workspace: String, reason: String },
    /// Rebuild a saved tree out of windows that are open by now, whoever
    /// opened them: all but the first are taken off the workspace and moved
    /// back in split by split.
    Arrange {
        workspace: String,
        kind: String,
        windows: usize,
        confidence: f32,
    },
    /// Launch one browser profile in its own window.
    SpawnProfile {
        class: String,
        name: String,
        workspace: String,
        command: String,
        call: Action,
    },
    /// Pair windows that arrive with these saved entries, and place the ones
    /// the launch rules could not reach.
    Sweep { expect: Vec<usize> },
    /// Send a workspace back to the monitor it was on — or, when that
    /// monitor is gone and config says so, to another one.
    MoveWorkspace {
        workspace: String,
        monitor: String,
        call: Action,
        /// Why this monitor, whenever it is not simply the same connector.
        reason: Option<String>,
    },
    /// The monitor a workspace was on is not attached; leave it be.
    MonitorMissing { workspace: String, monitor: String },
    /// Members of a window group come back as separate windows.
    GroupUnrestored {
        group: u32,
        classes: Vec<String>,
        reason: String,
    },
    /// A window group rebuilt as one: its members are launched in their
    /// saved order, the first made a group and the rest launched into it.
    GroupBegin {
        group: u32,
        workspace: String,
        classes: Vec<String>,
    },
    /// Launch one member of a group being rebuilt and wait for it to map.
    /// The first is made a group; each later one is launched while the
    /// group has focus, so the compositor's `group:auto_group` takes it in.
    GroupSpawn {
        group: u32,
        client: usize,
        class: String,
        workspace: String,
        first: bool,
        command: String,
        call: Action,
    },
    /// Put windows that are open by now into one group, in this order.
    Regroup {
        group: u32,
        workspace: String,
        clients: Vec<usize>,
        classes: Vec<String>,
    },
    /// Bring a monitor or a workspace forward.
    Focus { call: Action },
    /// Focus whichever window the saved focused client turned into.
    FocusWindow { client: usize },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RestorePlan {
    pub steps: Vec<Step>,
    /// Floating windows carried to a different monitor: the position and
    /// size to restore them at instead of the saved ones.
    pub geometry: BTreeMap<usize, Geometry>,
    /// Programs this restore launches: windows plus browser profiles.
    pub launches: usize,
    pub already_open: usize,
    /// `--layout-only`: saved windows with no open window to stand for them.
    pub not_open: usize,
    pub groups_unrestored: usize,
    /// The windows on screen when this was decided, by address.
    #[serde(skip)]
    pub open_before: HashSet<String>,
}

/// Decide the restore.
///
/// `monitors` are the monitors attached now, or `None` when they could not be
/// read, in which case workspaces are left where they land. `use_uwsm` is
/// passed in rather than probed, which keeps this pure.
pub fn plan(
    session: &Session,
    live: &[HyprClient],
    monitors: Option<&[HyprMonitor]>,
    config: &Config,
    opts: &RestoreOptions,
    use_uwsm: bool,
) -> RestorePlan {
    // Where each saved monitor's workspaces go. Decided first: a floating
    // window carried to another monitor launches with its new geometry.
    let by_identity =
        opts.saved_topology || config.monitors.missing != MissingMonitor::PreserveNumbers;
    let wanted = workspace_monitors(session);
    let placements: BTreeMap<&str, Placement<'_>> = monitors
        .into_iter()
        .flat_map(|live| {
            wanted
                .values()
                .chain(session.monitors.iter().map(|m| &m.name))
                .map(move |saved| {
                    let record = session.monitors.iter().find(|m| &m.name == saved);
                    (
                        saved.as_str(),
                        topology::place(saved, record, live, &config.monitors, by_identity),
                    )
                })
        })
        .collect();
    let geometry = if by_identity {
        carried_geometry(session, &wanted, &placements)
    } else {
        BTreeMap::new()
    };

    // Which saved windows are already on screen, paired the way the sweep
    // pairs arrivals. A terminal open on workspace 2 is the one saved there,
    // so it is the one saved on workspace 1 that is missing.
    let open: HashMap<usize, &HyprClient> = if opts.missing_only || opts.layout_only {
        already_on_screen(session, live)
    } else {
        HashMap::new()
    };

    let mut planner = Planner {
        session,
        live,
        config,
        opts,
        use_uwsm,
        geometry,
        open,
        rebuilt: HashSet::new(),
        steps: Vec::new(),
        after: Vec::new(),
        already_open: 0,
        not_open: 0,
    };
    planner.layouts();
    let (launched, unrestored) = planner.groups();
    if opts.layout_only {
        planner.place();
    } else {
        planner.launches(&launched);
        planner.profiles();
        // Everything not already on screen: windows launched above, and
        // those their programs reopen on their own.
        let expect = (0..session.clients.len())
            .filter(|i| !planner.open.contains_key(i))
            .collect();
        planner.steps.push(Step::Sweep { expect });
    }
    if monitors.is_some() {
        planner.workspaces(&wanted, &placements);
    }
    let after = std::mem::take(&mut planner.after);
    planner.steps.extend(after);
    for (group, members, reason) in &unrestored {
        planner.steps.push(Step::GroupUnrestored {
            group: *group,
            classes: planner.classes(members),
            reason: reason.clone(),
        });
    }
    planner.focus(by_identity.then_some(&placements));

    let launches = planner.steps.iter().filter(|s| s.is_launch()).count();
    RestorePlan {
        steps: planner.steps,
        geometry: planner.geometry,
        launches,
        already_open: planner.already_open,
        not_open: planner.not_open,
        groups_unrestored: unrestored.len(),
        open_before: live.iter().map(|w| w.address.clone()).collect(),
    }
}

/// Which live window each saved one is. In the compositor run it was saved
/// in, a window is known by its address; anything else is matched the way
/// the sweep matches arrivals.
fn already_on_screen<'a>(
    session: &Session,
    live: &'a [HyprClient],
) -> HashMap<usize, &'a HyprClient> {
    // A terminal elsewhere is not the one a context on workspace 3 wants.
    let live = crate::context::within_scope(session, live);
    let mut open: HashMap<usize, &HyprClient> = HashMap::new();
    for (i, client) in session.clients.iter().enumerate() {
        let same = |w: &&&HyprClient| w.address == client.address && w.class == client.class;
        if let Some(window) = live.iter().find(same) {
            open.insert(i, window);
        }
    }
    let left: Vec<usize> = (0..session.clients.len())
        .filter(|i| !open.contains_key(i))
        .collect();
    let windows: Vec<&HyprClient> = live
        .iter()
        .copied()
        .filter(|w| !open.values().any(|o| o.address == w.address))
        .collect();
    let saved: Vec<&SessionClient> = left.iter().map(|&i| &session.clients[i]).collect();
    let pairs = matching::pair_all(&saved, &windows);
    for (pair, window) in pairs.into_iter().zip(windows) {
        if let Some((i, _)) = pair {
            open.insert(left[i], window);
        }
    }
    open
}

/// A plan being put together.
struct Planner<'a> {
    session: &'a Session,
    live: &'a [HyprClient],
    config: &'a Config,
    opts: &'a RestoreOptions,
    use_uwsm: bool,
    geometry: BTreeMap<usize, Geometry>,
    /// Saved windows that are already on screen, and as which.
    open: HashMap<usize, &'a HyprClient>,
    /// Saved windows a layout rebuild launches.
    rebuilt: HashSet<usize>,
    steps: Vec<Step>,
    /// What can only be done once every window is there.
    after: Vec<Step>,
    already_open: usize,
    not_open: usize,
}

/// How something saved as a whole — a split tree, a group — is put back.
enum Rebuild<T> {
    /// Launched piece by piece into place.
    Launched(T),
    /// Put together from windows that are open once the sweep is done.
    Afterwards(T),
}

type SavedTree<'a> = (&'a LayoutNode, &'a str);
type Unrestored = (u32, Vec<usize>, String);

impl<'a> Planner<'a> {
    fn command(&self, client: &SessionClient) -> String {
        launch_command(&client.launch.argv, self.use_uwsm)
    }

    /// What launches a saved window where the plan puts it.
    fn launch(&self, index: usize) -> (String, Action) {
        let client = &self.session.clients[index];
        let command = self.command(client);
        let placed = with_geometry(client, self.geometry.get(&index));
        let call = launch(&command, &client.workspace, &placed);
        (command, call)
    }

    fn classes(&self, members: &[usize]) -> Vec<String> {
        members
            .iter()
            .map(|i| self.session.clients[*i].class.clone())
            .collect()
    }

    // ── saved trees ──

    /// Saved trees to rebuild, workspace by workspace, before the windows
    /// launched in reading order.
    fn layouts(&mut self) {
        for ws in &self.session.workspaces {
            let workspace = ws.workspace.selector();
            let confidence = ws.layout_confidence.unwrap_or(0.0);
            match self.layout(ws) {
                Ok(None) => {}
                Err(reason) => self.steps.push(Step::LayoutSkipped { workspace, reason }),
                Ok(Some(Rebuild::Afterwards((tree, kind)))) => self.after.push(Step::Arrange {
                    workspace,
                    kind: kind.to_string(),
                    windows: layout::leaves(tree).len(),
                    confidence,
                }),
                Ok(Some(Rebuild::Launched((tree, kind)))) => {
                    self.steps.push(Step::LayoutBegin {
                        workspace: workspace.clone(),
                        kind: kind.to_string(),
                        windows: layout::leaves(tree).len(),
                        confidence,
                    });
                    for op in layout::replay(tree, kind) {
                        let step = self.layout_step(op, &workspace);
                        self.steps.push(step);
                    }
                }
            }
        }
    }

    fn layout_step(&mut self, op: ReplayOp, workspace: &str) -> Step {
        let class = |i: usize| self.session.clients[i].class.clone();
        match op {
            ReplayOp::Spawn(index) => {
                self.rebuilt.insert(index);
                let (command, call) = self.launch(index);
                Step::LayoutSpawn {
                    client: index,
                    class: class(index),
                    workspace: workspace.to_string(),
                    command,
                    call,
                }
            }
            ReplayOp::Message { focus, message } => Step::LayoutMessage {
                workspace: workspace.to_string(),
                focus,
                class: class(focus),
                call: Action::Layout(message.clone()),
                message,
            },
        }
    }

    /// Whether and how a workspace's saved tree is rebuilt: `Ok(None)` when
    /// there is nothing to decide (reading order is configured, or nothing
    /// was recorded), `Err` with the reason a recorded tree is passed over.
    fn layout(&self, ws: &'a Workspace) -> Result<Option<Rebuild<SavedTree<'a>>>, String> {
        let mode = self.config.restore.layout;
        let wanted = match mode {
            LayoutMode::BestEffort | LayoutMode::Strict => true,
            // Asked for by name, so only "off" says no.
            LayoutMode::ReadingOrder => self.opts.layout_only,
            LayoutMode::Off => false,
        };
        let (true, Some(kind)) = (wanted, ws.layout_kind.as_deref()) else {
            return Ok(None);
        };
        let confidence = ws.layout_confidence.unwrap_or(0.0);
        let Some(tree) = &ws.layout else {
            return Err("no split tree could be read from its windows when it was saved".into());
        };
        if ws.workspace.is_special() {
            return Err(
                "a special workspace is an overlay; its windows are not rebuilt as a tree".into(),
            );
        }
        let threshold = self.config.restore.layout_min_confidence;
        if mode != LayoutMode::Strict && confidence < threshold {
            return Err(format!(
                "its tree was read at confidence {confidence:.2}, below the {threshold:.2} \
                 layout_min_confidence"
            ));
        }
        let clients = &self.session.clients;
        let leaves = layout::leaves(tree);
        let tiled: HashSet<usize> = (0..clients.len())
            .filter(|&i| clients[i].workspace.same(&ws.workspace) && !clients[i].floating)
            .collect();
        if leaves.len() != tiled.len() || leaves.iter().any(|i| !tiled.contains(i)) {
            return Err("its tree does not cover the windows saved on it".into());
        }
        if self.opts.layout_only {
            return match leaves.iter().find(|i| !self.open.contains_key(i)) {
                Some(&i) => Err(format!("its {} window is not open", clients[i].class)),
                None => Ok(Some(Rebuild::Afterwards((tree, kind)))),
            };
        }
        // A window that is none of ours keeps its place.
        let stranger = self.live.iter().any(|w| {
            w.workspace.same(&ws.workspace)
                && !w.floating
                && !leaves
                    .iter()
                    .any(|i| self.open.get(i).is_some_and(|o| o.address == w.address))
        });
        if stranger {
            return Err("it already has windows open".into());
        }
        // Launched split by split when every window is ours to launch.
        // Otherwise -- a browser that reopens its own, a window already here
        // -- the tree is put together once they have all arrived.
        let ours = leaves
            .iter()
            .all(|i| clients[*i].launch.spawn && !self.open.contains_key(i));
        Ok(Some(if ours {
            Rebuild::Launched((tree, kind))
        } else {
            Rebuild::Afterwards((tree, kind))
        }))
    }

    // ── window groups ──

    /// Window groups to launch as groups, and why the others are not.
    /// Those put together afterwards are queued.
    fn groups(&mut self) -> (BTreeMap<u32, Vec<usize>>, Vec<Unrestored>) {
        let mut launched = BTreeMap::new();
        let mut unrestored = Vec::new();
        for (group, members) in grouped_sets(self.session) {
            if self.opts.layout_only && self.still_grouped(&members) {
                continue;
            }
            match self.group(&members) {
                Ok(Rebuild::Launched(ordered)) => {
                    launched.insert(group, ordered);
                }
                Ok(Rebuild::Afterwards(ordered)) => self.after.push(Step::Regroup {
                    group,
                    workspace: self.session.clients[ordered[0]].workspace.selector(),
                    classes: self.classes(&ordered),
                    clients: ordered,
                }),
                Err(reason) => unrestored.push((group, members, reason)),
            }
        }
        (launched, unrestored)
    }

    /// Whether these windows are open and in one group already.
    fn still_grouped(&self, members: &[usize]) -> bool {
        let open: Option<Vec<&&HyprClient>> = members.iter().map(|i| self.open.get(i)).collect();
        open.is_some_and(|open| {
            open[0].grouped.len() == open.len()
                && open.iter().all(|w| open[0].grouped.contains(&w.address))
        })
    }

    /// Whether and how a window group is rebuilt, with its members in tab
    /// order, or why it comes back as separate windows.
    fn group(&self, members: &[usize]) -> Result<Rebuild<Vec<usize>>, String> {
        let clients = &self.session.clients;
        if self.config.restore.groups != GroupMode::Regroup {
            return Err("set [restore] groups = \"regroup\" to rebuild window groups".into());
        }
        let first = &clients[members[0]];
        if members
            .iter()
            .any(|&i| !clients[i].workspace.same(&first.workspace))
        {
            return Err("its members were saved on different workspaces".into());
        }
        if first.workspace.is_special() {
            return Err("it was on a special workspace, which focusing would toggle".into());
        }
        if members.iter().any(|i| self.rebuilt.contains(i)) {
            return Err("its windows are part of a layout rebuild".into());
        }
        let mut ordered = members.to_vec();
        ordered.sort_by_key(|&i| (clients[i].group_position.unwrap_or(u32::MAX), i));
        if self.opts.layout_only {
            return match members.iter().find(|i| !self.open.contains_key(i)) {
                Some(&i) => Err(format!("its {} window is not open", clients[i].class)),
                None => Ok(Rebuild::Afterwards(ordered)),
            };
        }
        let ours = members
            .iter()
            .all(|i| clients[*i].launch.spawn && !self.open.contains_key(i));
        Ok(if ours {
            Rebuild::Launched(ordered)
        } else {
            Rebuild::Afterwards(ordered)
        })
    }

    // ── windows ──

    /// `--layout-only`: put what is open where it was, and leave the rest.
    fn place(&mut self) {
        for (index, client) in self.session.clients.iter().enumerate() {
            let Some(window) = self.open.get(&index) else {
                self.not_open += 1;
                continue;
            };
            let target = with_geometry(client, self.geometry.get(&index));
            let mut calls = Vec::new();
            if needs_placement(&target, window) {
                calls = placement(&target, &window.address);
            }
            if window.floating && !target.floating {
                calls.push(Action::Tile {
                    window: window.address.clone(),
                });
            }
            let (class, address) = (client.class.clone(), window.address.clone());
            self.steps.push(if calls.is_empty() {
                self.already_open += 1;
                Step::AlreadyOpen {
                    client: index,
                    class,
                    address,
                }
            } else {
                Step::Place {
                    client: index,
                    class,
                    address,
                    calls,
                }
            });
        }
    }

    /// Tiled windows first, in their old reading order, so the layout
    /// re-tiles roughly as it was; floating windows are positioned
    /// explicitly.
    fn reading_order(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.session.clients.len()).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&self.session.clients[a], &self.session.clients[b]);
            a.floating
                .cmp(&b.floating)
                .then(a.workspace.selector().cmp(&b.workspace.selector()))
                .then(a.at[1].cmp(&b.at[1]))
                .then(a.at[0].cmp(&b.at[0]))
        });
        order
    }

    fn launches(&mut self, groups: &BTreeMap<u32, Vec<usize>>) {
        let group_of: HashMap<usize, u32> = groups
            .iter()
            .flat_map(|(g, members)| members.iter().map(move |m| (*m, *g)))
            .collect();
        let mut groups_emitted: HashSet<u32> = HashSet::new();
        let mut previous_tiled: Option<String> = None;
        for index in self.reading_order() {
            let client = &self.session.clients[index];
            if self.rebuilt.contains(&index) {
                continue;
            }
            let workspace = client.workspace.selector();
            let tiled = !client.floating;
            if let Some(&group) = group_of.get(&index) {
                // The whole group goes where its first member falls in
                // reading order; the other members were launched with it.
                if groups_emitted.insert(group) {
                    self.launch_group(group, &groups[&group], &workspace);
                    if tiled {
                        previous_tiled = Some(workspace);
                    }
                }
                continue;
            }
            if let Some(window) = self.open.get(&index) {
                self.already_open += 1;
                self.steps.push(Step::AlreadyOpen {
                    client: index,
                    class: client.class.clone(),
                    address: window.address.clone(),
                });
                continue;
            }
            if !client.launch.spawn {
                continue;
            }
            let (command, call) = self.launch(index);
            self.steps.push(Step::Spawn {
                client: index,
                class: client.class.clone(),
                wait_for_previous: tiled
                    && self.config.restore.layout != LayoutMode::Off
                    && previous_tiled.as_deref() == Some(workspace.as_str()),
                call,
                command,
                workspace: workspace.clone(),
                tiled,
            });
            if tiled {
                previous_tiled = Some(workspace);
            }
        }
    }

    fn launch_group(&mut self, group: u32, members: &[usize], workspace: &str) {
        self.steps.push(Step::GroupBegin {
            group,
            workspace: workspace.to_string(),
            classes: self.classes(members),
        });
        for (n, &member) in members.iter().enumerate() {
            let (command, call) = self.launch(member);
            self.steps.push(Step::GroupSpawn {
                group,
                client: member,
                class: self.session.clients[member].class.clone(),
                workspace: workspace.to_string(),
                first: n == 0,
                call,
                command,
            });
        }
    }

    fn profiles(&mut self) {
        if self.session.browser_profiles.is_empty() {
            return;
        }
        let providers = ProviderSet::from_config(self.config);
        for profile in &self.session.browser_profiles {
            let Some(browser) = providers.browser_for(&profile.class) else {
                continue;
            };
            let command = launch_command(&profile_argv(&browser, profile), self.use_uwsm);
            let workspace = WorkspaceRef::new(
                profile.workspace.parse().unwrap_or(0),
                profile.workspace.clone(),
            );
            self.steps.push(Step::SpawnProfile {
                class: profile.class.clone(),
                name: profile.name.clone(),
                workspace: profile.workspace.clone(),
                call: Action::Launch {
                    command: command.clone(),
                    workspace: workspace.selector(),
                    float: None,
                    pinned: false,
                },
                command,
            });
        }
    }

    // ── monitors and focus ──

    /// After the windows exist: Hyprland has no workspace to move until
    /// something is on it. A session saved docked must still restore on the
    /// road, so a missing monitor is noted and skipped.
    fn workspaces(
        &mut self,
        wanted: &BTreeMap<String, String>,
        placements: &BTreeMap<&str, Placement<'_>>,
    ) {
        for (workspace, saved) in wanted {
            let placement = placements.get(saved.as_str());
            let step = match placement.and_then(|p| Some((p, p.live()?))) {
                Some((placement, live)) => Step::MoveWorkspace {
                    call: Action::WorkspaceToMonitor {
                        workspace: workspace.clone(),
                        monitor: live.name.clone(),
                    },
                    workspace: workspace.clone(),
                    monitor: live.name.clone(),
                    reason: placement.reason(saved),
                },
                None => Step::MonitorMissing {
                    workspace: workspace.clone(),
                    monitor: saved.clone(),
                },
            };
            self.steps.push(step);
        }
    }

    /// Last, after every window is in place; anything earlier would be
    /// undone by the placements that follow.
    ///
    /// By connector, as before 0.2.0 — unless monitors are being matched by
    /// identity (`placements`), in which case focus follows the monitor the
    /// workspaces went to, and a monitor that went nowhere is not focused.
    fn focus(&mut self, placements: Option<&BTreeMap<&str, Placement<'_>>>) {
        for monitor in &self.session.monitors {
            // A special workspace is an overlay, not a resting state.
            let Some(workspace) = monitor
                .active_workspace
                .as_ref()
                .filter(|w| !w.is_special())
            else {
                continue;
            };
            let name = match placements {
                Some(p) => match p.get(monitor.name.as_str()).and_then(|p| p.live()) {
                    Some(live) => live.name.clone(),
                    None => continue,
                },
                None => monitor.name.clone(),
            };
            self.steps.push(Step::Focus {
                call: Action::FocusMonitor(name),
            });
            self.steps.push(Step::Focus {
                call: Action::FocusWorkspace(workspace.selector()),
            });
        }
        // Focusing the window last also brings its monitor and workspace
        // forward.
        if let Some(client) = self.session.focused_client() {
            self.steps.push(Step::FocusWindow { client });
        }
    }
}

/// New geometry for floating windows whose workspace is going to a monitor
/// that is not where it was saved.
///
/// Only for snapshots that recorded where each monitor sat: a 0.1.x snapshot
/// has no monitor positions, and fitting from a guessed origin would move
/// windows *off* the screen it is meant to keep them on.
fn carried_geometry(
    session: &Session,
    wanted: &BTreeMap<String, String>,
    placements: &BTreeMap<&str, Placement<'_>>,
) -> BTreeMap<usize, Geometry> {
    let mut out = BTreeMap::new();
    if session.loaded_from.unwrap_or(session.schema_version) < 2 {
        return out;
    }
    for (index, client) in session.clients.iter().enumerate() {
        if !client.floating || client.workspace.is_special() {
            continue;
        }
        let Some(saved) = wanted.get(&client.workspace.selector()) else {
            continue;
        };
        let (Some(from), Some(to)) = (
            session.monitors.iter().find(|m| &m.name == saved),
            placements.get(saved.as_str()).and_then(|p| p.live()),
        ) else {
            continue;
        };
        let (at, size) = topology::fit(client.at, client.size, from, to);
        if at != client.at || size != client.size {
            out.insert(index, Geometry { at, size });
        }
    }
    out
}

/// `client` with its geometry replaced, when the plan moves it.
pub fn with_geometry(client: &SessionClient, geometry: Option<&Geometry>) -> SessionClient {
    let mut placed = client.clone();
    if let Some(g) = geometry {
        placed.at = g.at;
        placed.size = g.size;
    }
    placed
}

impl Step {
    /// Whether this starts a program.
    pub fn is_launch(&self) -> bool {
        matches!(
            self,
            Step::Spawn { .. }
                | Step::SpawnProfile { .. }
                | Step::LayoutSpawn { .. }
                | Step::GroupSpawn { .. }
        )
    }

    /// What the executor reports for a monitor it will not use.
    pub fn monitor_missing_note(workspace: &str, monitor: &str) -> String {
        format!("monitor {monitor} is not attached; leaving workspace {workspace}")
    }

    pub fn group_note(group: u32, classes: &[String], reason: &str) -> String {
        format!(
            "group {group} ({}) restored as separate windows: {reason}",
            classes.join(", ")
        )
    }
}

/// The dry run: what a live restore would dispatch, as text.
///
/// Nothing is sent and nothing is waited for, so the sweep and the window
/// focus that depends on it have nothing to show.
pub fn render(plan: &RestorePlan, opts: &RestoreOptions) -> RestoreReport {
    let mut report = RestoreReport {
        spawned: plan.launches,
        already_open: plan.already_open,
        not_open: plan.not_open,
        groups_unrestored: plan.groups_unrestored,
        ..Default::default()
    };
    let out = &mut report.details;
    for step in &plan.steps {
        match step {
            Step::LayoutBegin {
                workspace,
                kind,
                windows,
                confidence,
            } => out.push(format!(
                "[layout] workspace {workspace}: rebuilding a {kind} tree of {windows} windows \
                 (confidence {confidence:.2})"
            )),
            Step::LayoutSpawn {
                class,
                command,
                call,
                ..
            } => {
                out.push(format!("[dry-run] {class} → {command}"));
                out.push(format!("  hyprctl dispatch {call}"));
            }
            Step::LayoutMessage { class, call, .. } => {
                out.push(format!(
                    "  hyprctl dispatch {}",
                    focus_unknown(&format!("the {class} window"))
                ));
                out.push(format!("  hyprctl dispatch {call}"));
            }
            Step::LayoutSkipped { workspace, reason } => out.push(format!(
                "[layout] workspace {workspace}: not rebuilt, {reason}; launched in reading order"
            )),
            Step::ExternalRelaunch {
                class,
                provider,
                reply,
                rejected,
                ..
            } => {
                out.push(format!(
                    "[external] {provider} relaunch for {class}: {}",
                    reply.as_deref().map(str::trim).unwrap_or("(no reply)")
                ));
                if let Some(why) = rejected {
                    out.push(format!("  not used: {why}; the saved argv is launched"));
                }
            }
            Step::AlreadyOpen { class, .. } => {
                if opts.verbose {
                    out.push(format!("already open: {class}"));
                }
            }
            Step::Spawn {
                class,
                command,
                call,
                ..
            } => {
                out.push(format!("[dry-run] {class} → {command}"));
                out.push(format!("  hyprctl dispatch {call}"));
            }
            Step::SpawnProfile {
                class,
                name,
                workspace,
                call,
                ..
            } => {
                out.push(format!(
                    "[dry-run] {class} profile \"{name}\" → ws {workspace}"
                ));
                out.push(format!("  hyprctl dispatch {call}"));
            }
            Step::MoveWorkspace {
                workspace,
                monitor,
                call,
                reason,
            } => {
                if let Some(reason) = reason {
                    out.push(format!("workspace {workspace} → {monitor}: {reason}"));
                }
                out.push(format!("  hyprctl dispatch {call}"));
            }
            Step::Focus { call } => {
                out.push(format!("  hyprctl dispatch {call}"));
            }
            Step::MonitorMissing { workspace, monitor } => {
                if opts.verbose {
                    out.push(Step::monitor_missing_note(workspace, monitor));
                }
            }
            Step::GroupUnrestored {
                group,
                classes,
                reason,
            } => {
                out.push(Step::group_note(*group, classes, reason));
            }
            Step::GroupBegin {
                group,
                workspace,
                classes,
            } => out.push(format!(
                "[group] group {group} on workspace {workspace} rebuilt from {} windows: {}",
                classes.len(),
                classes.join(", ")
            )),
            Step::GroupSpawn {
                class,
                command,
                call,
                first,
                ..
            } => {
                if !*first {
                    out.push(format!("  hyprctl dispatch {}", focus_unknown("the group")));
                }
                out.push(format!("[dry-run] {class} → {command}"));
                out.push(format!("  hyprctl dispatch {call}"));
                if *first {
                    out.push(format!(
                        "  hyprctl dispatch {}",
                        toggle_group_unknown(&format!("the {class} window"))
                    ));
                }
            }
            Step::Place { class, calls, .. } => {
                out.push(format!("[place] {class}"));
                out.extend(calls.iter().map(|c| format!("  hyprctl dispatch {c}")));
            }
            Step::Arrange {
                workspace,
                kind,
                windows,
                confidence,
            } => out.push(format!(
                "[layout] workspace {workspace}: its {windows} windows moved back into a {kind} \
                 tree (confidence {confidence:.2}), unless they already are"
            )),
            Step::Regroup {
                group,
                workspace,
                classes,
                ..
            } => out.push(format!(
                "[group] group {group} on workspace {workspace} put together from open windows: {}",
                classes.join(", ")
            )),
            Step::Sweep { .. } | Step::FocusWindow { .. } => {}
        }
    }
    if !opts.verbose {
        // What is sent to the compositor is for debugging; what will happen
        // is for everybody.
        out.retain(|line| !line.starts_with("  hyprctl dispatch "));
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{BrowserProfile, LaunchInfo, Monitor};

    // No HyprctlClient anywhere in here: a plan is a function of the saved
    // session and a snapshot of the desktop, and is tested as one.

    fn saved(class: &str, ws: (i32, &str), x: i32) -> SessionClient {
        SessionClient {
            address: String::new(),
            class: class.to_string(),
            initial_class: class.to_string(),
            title: String::new(),
            workspace: WorkspaceRef::new(ws.0, ws.1),
            monitor: "eDP-1".to_string(),
            at: [x, 30],
            size: [800, 600],
            floating: false,
            pinned: false,
            fullscreen: 0,
            focus_history_id: -1,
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

    fn live(class: &str, ws: (i32, &str)) -> HyprClient {
        HyprClient {
            address: format!("0x{class}"),
            class: class.to_string(),
            initial_class: class.to_string(),
            title: String::new(),
            initial_title: String::new(),
            workspace: WorkspaceRef::new(ws.0, ws.1),
            monitor: 0,
            at: [0, 0],
            size: [0, 0],
            floating: false,
            pinned: false,
            fullscreen: 0,
            focus_history_id: 0,
            pid: 1,
            mapped: true,
            grouped: vec![],
        }
    }

    fn session(clients: Vec<SessionClient>) -> Session {
        Session {
            schema_version: crate::session::SCHEMA_VERSION,
            created_by: String::new(),
            instance: None,
            scope: vec![],
            project: None,
            loaded_from: None,
            name: "t".to_string(),
            created_at: chrono::Utc::now(),
            hyprland_version: String::new(),
            monitors: vec![],
            workspaces: vec![],
            clients,
            browser_profiles: vec![],
        }
    }

    fn config() -> Config {
        toml::from_str("").unwrap()
    }

    fn attached(names: &[&str]) -> Vec<HyprMonitor> {
        names
            .iter()
            .enumerate()
            .map(|(i, name)| HyprMonitor {
                id: i as i32,
                name: name.to_string(),
                width: 1920,
                height: 1080,
                transform: 0,
                active_workspace: None,
                focused: i == 0,
                make: String::new(),
                model: String::new(),
                serial: String::new(),
                scale: 1.0,
                x: 1920 * i as i32,
                y: 0,
            })
            .collect()
    }

    fn spawned(plan: &RestorePlan) -> Vec<(String, bool)> {
        plan.steps
            .iter()
            .filter_map(|s| match s {
                Step::Spawn {
                    class,
                    wait_for_previous,
                    ..
                } => Some((class.clone(), *wait_for_previous)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn tiled_windows_launch_left_to_right_and_wait_for_each_other() {
        let mut float = saved("obsidian", (1, "1"), 0);
        float.floating = true;
        let s = session(vec![
            saved("foot", (1, "1"), 771),
            float,
            saved("code", (1, "1"), 4),
            saved("kitty", (2, "2"), 4),
        ]);
        let p = plan(&s, &[], None, &config(), &RestoreOptions::default(), false);
        assert_eq!(
            spawned(&p),
            vec![
                ("code".into(), false),
                ("foot".into(), true),      // same workspace, after code
                ("kitty".into(), false),    // a new workspace does not wait
                ("obsidian".into(), false), // floating: placed exactly, never waits
            ]
        );
        assert_eq!(p.launches, 4);
    }

    #[test]
    fn a_window_its_process_reopens_is_expected_but_not_launched() {
        let mut second = saved("chrome", (1, "1"), 900);
        second.launch.spawn = false;
        let s = session(vec![saved("chrome", (1, "1"), 0), second]);
        let p = plan(&s, &[], None, &config(), &RestoreOptions::default(), false);
        assert_eq!(spawned(&p).len(), 1);
        assert!(p.steps.contains(&Step::Sweep { expect: vec![0, 1] }));
    }

    #[test]
    fn missing_only_skips_what_is_already_open_one_for_one() {
        let s = session(vec![
            saved("foot", (1, "1"), 0),
            saved("foot", (1, "1"), 500),
            saved("code", (2, "2"), 0),
        ]);
        let opts = RestoreOptions {
            missing_only: true,
            ..Default::default()
        };
        let p = plan(&s, &[live("foot", (3, "3"))], None, &config(), &opts, false);
        assert_eq!(p.already_open, 1, "one foot is open, so one is launched");
        assert_eq!(
            spawned(&p).iter().map(|s| s.0.as_str()).collect::<Vec<_>>(),
            vec!["foot", "code"]
        );
    }

    #[test]
    fn missing_only_treats_the_open_window_as_the_one_saved_where_it_is() {
        let s = session(vec![
            saved("foot", (1, "1"), 0),
            saved("foot", (2, "2"), 0),
            saved("code", (2, "2"), 500),
        ]);
        let opts = RestoreOptions {
            missing_only: true,
            ..Default::default()
        };
        let p = plan(&s, &[live("foot", (2, "2"))], None, &config(), &opts, false);
        assert!(p.steps.contains(&Step::AlreadyOpen {
            client: 1,
            class: "foot".into(),
            address: "0xfoot".into()
        }));
        let launched: Vec<&str> = p
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Spawn {
                    workspace, class, ..
                } if class == "foot" => Some(workspace.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            launched,
            vec!["1"],
            "the foot saved on 1 is the missing one"
        );
        assert!(
            p.steps.contains(&Step::Sweep { expect: vec![0, 2] }),
            "an open window is not waited for: {:?}",
            p.steps
        );
    }

    fn tree_session(spawn_second: bool) -> Session {
        use crate::layout::tests::{leaf, node};
        let mut second = saved("code", (2, "2"), 900);
        second.launch.spawn = spawn_second;
        let mut s = session(vec![saved("foot", (2, "2"), 0), second]);
        s.workspaces = vec![Workspace {
            workspace: WorkspaceRef::new(2, "2"),
            monitor: "eDP-1".into(),
            layout: Some(node(
                crate::session::Axis::Horizontal,
                0.5,
                leaf(0),
                leaf(1),
            )),
            layout_kind: Some("dwindle".into()),
            layout_confidence: Some(1.0),
        }];
        s
    }

    fn with_layout(mode: LayoutMode) -> Config {
        let mut c = config();
        c.restore.layout = mode;
        c
    }

    #[test]
    fn reading_order_ignores_a_recorded_tree() {
        let p = plan(
            &tree_session(true),
            &[],
            None,
            &with_layout(LayoutMode::ReadingOrder),
            &RestoreOptions::default(),
            false,
        );
        assert!(!p.steps.iter().any(|s| matches!(
            s,
            Step::LayoutBegin { .. } | Step::LayoutSkipped { .. } | Step::LayoutSpawn { .. }
        )));
        assert_eq!(spawned(&p).len(), 2);
    }

    #[test]
    fn best_effort_rebuilds_the_tree_instead_of_launching_in_reading_order() {
        let p = plan(
            &tree_session(true),
            &[],
            None,
            &with_layout(LayoutMode::BestEffort),
            &RestoreOptions::default(),
            false,
        );
        assert!(
            spawned(&p).is_empty(),
            "no reading-order launch for a rebuilt window"
        );
        let rebuilt: Vec<usize> = p
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::LayoutSpawn { client, .. } => Some(*client),
                _ => None,
            })
            .collect();
        assert_eq!(rebuilt, vec![0, 1]);
        assert_eq!(p.launches, 2);
        assert!(p.steps.contains(&Step::Sweep { expect: vec![0, 1] }));
    }

    #[test]
    fn a_tree_with_windows_hyprwake_does_not_launch_is_put_together_afterwards() {
        let p = plan(
            &tree_session(false),
            &[],
            None,
            &with_layout(LayoutMode::Strict),
            &RestoreOptions::default(),
            false,
        );
        let at = |want: fn(&Step) -> bool| p.steps.iter().position(want);
        let sweep = at(|s| matches!(s, Step::Sweep { .. })).unwrap();
        let arrange = at(|s| matches!(s, Step::Arrange { windows: 2, .. })).unwrap();
        assert!(sweep < arrange, "only once its windows have arrived");
        assert_eq!(spawned(&p).len(), 1);
        // but not on a workspace somebody else is using
        let busy = plan(
            &tree_session(true),
            &[live("mpv", (2, "2"))],
            None,
            &with_layout(LayoutMode::Strict),
            &RestoreOptions::default(),
            false,
        );
        assert!(busy.steps.iter().any(|s| matches!(s,
            Step::LayoutSkipped { reason, .. } if reason.contains("already has windows"))));
    }

    #[test]
    fn off_launches_without_waiting_for_tiles() {
        let s = session(vec![
            saved("foot", (1, "1"), 0),
            saved("code", (1, "1"), 900),
        ]);
        let p = plan(
            &s,
            &[],
            None,
            &with_layout(LayoutMode::Off),
            &RestoreOptions::default(),
            false,
        );
        assert_eq!(
            spawned(&p),
            vec![("foot".into(), false), ("code".into(), false)]
        );
    }

    #[test]
    fn workspaces_go_back_to_attached_monitors_only() {
        let mut far = saved("mpv", (10, "10"), 0);
        far.monitor = "HDMI-A-1".to_string();
        let s = session(vec![saved("foot", (1, "1"), 0), far]);
        let p = plan(
            &s,
            &[],
            Some(&attached(&["eDP-1"])),
            &config(),
            &RestoreOptions::default(),
            false,
        );
        assert!(p.steps.iter().any(|s| matches!(s,
            Step::MoveWorkspace { workspace, monitor, .. } if workspace == "1" && monitor == "eDP-1")));
        assert!(p.steps.contains(&Step::MonitorMissing {
            workspace: "10".into(),
            monitor: "HDMI-A-1".into()
        }));
        let unknown = plan(&s, &[], None, &config(), &RestoreOptions::default(), false);
        assert!(
            !unknown
                .steps
                .iter()
                .any(|s| matches!(s, Step::MoveWorkspace { .. } | Step::MonitorMissing { .. })),
            "unreadable monitors: leave workspaces where they land"
        );
    }

    #[test]
    fn focus_comes_last_and_skips_special_workspaces() {
        let mut focused = saved("code", (1, "1"), 0);
        focused.focus_history_id = 0;
        let mut s = session(vec![saved("foot", (1, "1"), 500), focused]);
        let monitor = |name: &str, ws: WorkspaceRef| Monitor {
            name: name.into(),
            width: 1,
            height: 1,
            transform: 0,
            active_workspace: Some(ws),
            focused: false,
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            scale: 1.0,
            position: [0, 0],
        };
        s.monitors = vec![
            monitor("eDP-1", WorkspaceRef::new(1, "1")),
            monitor("DP-2", WorkspaceRef::new(-99, "special:magic")),
        ];
        let p = plan(&s, &[], None, &config(), &RestoreOptions::default(), false);
        let tail: Vec<&Step> = p.steps.iter().rev().take(3).collect();
        assert_eq!(tail[0], &Step::FocusWindow { client: 1 });
        assert!(
            matches!(tail[1], Step::Focus { call } if call.to_string().contains("workspace = '1'"))
        );
        assert!(
            matches!(tail[2], Step::Focus { call } if call.to_string().contains("monitor = 'eDP-1'"))
        );
        assert!(!p
            .steps
            .iter()
            .any(|s| matches!(s, Step::Focus { call } if call.to_string().contains("DP-2"))));
    }

    #[test]
    fn a_profile_is_launched_only_when_a_browser_provider_claims_its_class() {
        let mut s = session(vec![]);
        s.browser_profiles = vec![BrowserProfile {
            class: "google-chrome".into(),
            directory: "Profile 1".into(),
            name: "Work".into(),
            workspace: "6".into(),
        }];
        let none = plan(&s, &[], None, &config(), &RestoreOptions::default(), false);
        assert_eq!(none.launches, 0);

        let with: Config = toml::from_str(
            "[providers.chrome]\nkind = \"chromium\"\nclasses = [\"google-chrome\"]\n\
             binary = \"google-chrome-stable\"\nlocal_state = \"google-chrome/Local State\"\n\
             restore_last_session = true\n",
        )
        .unwrap();
        let p = plan(&s, &[], None, &with, &RestoreOptions::default(), true);
        let Some(Step::SpawnProfile { command, call, .. }) = p.steps.first() else {
            panic!("{:?}", p.steps);
        };
        assert_eq!(
            command,
            "uwsm-app -- google-chrome-stable '--profile-directory=Profile 1' --restore-last-session"
        );
        assert!(call.to_string().contains("workspace = '6 silent'"));
    }

    #[test]
    fn the_dry_run_renders_the_plan_without_sweep_or_window_focus() {
        let mut focused = saved("foot", (1, "1"), 0);
        focused.focus_history_id = 0;
        let s = session(vec![focused]);
        let p = plan(&s, &[], None, &config(), &RestoreOptions::default(), false);
        let verbose = RestoreOptions {
            verbose: true,
            ..Default::default()
        };
        let report = render(&p, &verbose);
        assert_eq!(
            report.details,
            vec![
                "[dry-run] foot → foot",
                "  hyprctl dispatch hl.dsp.exec_cmd([[foot]], { workspace = '1 silent' })",
            ]
        );
        assert_eq!(report.spawned, 1);
        let brief = render(&p, &RestoreOptions::default());
        assert_eq!(brief.details, vec!["[dry-run] foot → foot"]);
    }

    // ── monitor topology, driven by recorded `hyprctl monitors -j` ──

    use crate::config::{MissingMonitor, MonitorConfig};
    use crate::topology::tests::{monitors, saved as saved_monitor};

    /// Saved docked: a terminal on the panel's workspace 1, and on the Dell's
    /// workspace 3 an editor and a floating notes window on its right half.
    fn docked_session() -> Session {
        let docked = monitors("docked");
        let mut notes = saved("obsidian", (3, "3"), 1536 + 1280);
        notes.monitor = "DP-1".into();
        notes.floating = true;
        notes.at = [1536 + 1280, 100];
        notes.size = [1200, 800];
        let mut code = saved("code", (3, "3"), 1536);
        code.monitor = "DP-1".into();
        code.focus_history_id = 0;
        let mut s = session(vec![saved("foot", (1, "1"), 0), code, notes]);
        s.monitors = docked.iter().map(saved_monitor).collect();
        s
    }

    fn with_missing(missing: MissingMonitor) -> Config {
        let mut c = config();
        c.monitors = MonitorConfig {
            missing,
            ..Default::default()
        };
        c
    }

    fn moves(p: &RestorePlan) -> Vec<(String, String, Option<String>)> {
        p.steps
            .iter()
            .filter_map(|s| match s {
                Step::MoveWorkspace {
                    workspace,
                    monitor,
                    reason,
                    ..
                } => Some((workspace.clone(), monitor.clone(), reason.clone())),
                _ => None,
            })
            .collect()
    }

    fn spawn_call(p: &RestorePlan, class: &str) -> String {
        p.steps
            .iter()
            .find_map(|s| match s {
                Step::Spawn { class: c, call, .. } if c == class => Some(call.to_string()),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn docked_to_undocked_by_default_is_what_0_1_did() {
        let laptop = monitors("laptop");
        let p = plan(
            &docked_session(),
            &[],
            Some(&laptop),
            &config(),
            &RestoreOptions::default(),
            false,
        );
        assert_eq!(moves(&p), vec![("1".into(), "eDP-1".into(), None)]);
        assert!(p.steps.contains(&Step::MonitorMissing {
            workspace: "3".into(),
            monitor: "DP-1".into()
        }));
        assert!(p.geometry.is_empty(), "no fitting unless asked for");
        assert!(spawn_call(&p, "obsidian").contains("move = {2816, 100}"));
    }

    #[test]
    fn docked_to_undocked_with_remap_moves_and_fits_the_lost_monitor() {
        let laptop = monitors("laptop");
        let p = plan(
            &docked_session(),
            &[],
            Some(&laptop),
            &with_missing(MissingMonitor::Remap),
            &RestoreOptions::default(),
            false,
        );
        let m = moves(&p);
        assert_eq!(m[1].0, "3");
        assert_eq!(m[1].1, "eDP-1");
        assert!(m[1].2.as_deref().unwrap().contains("nearest"), "{m:?}");
        // The notes window was on the Dell's right half; it lands on the
        // panel's right half, inside the panel.
        assert_eq!(
            p.geometry.get(&2),
            Some(&Geometry {
                at: [768, 60],
                size: [720, 480]
            })
        );
        assert!(spawn_call(&p, "obsidian").contains("move = {768, 60}, size = {720, 480}"));
        // Focus follows the workspaces: the Dell's focus goes to the panel.
        assert!(p.steps.iter().any(
            |s| matches!(s, Step::Focus { call } if call.to_string().contains("workspace = '3'"))
        ));
        assert!(!p
            .steps
            .iter()
            .any(|s| matches!(s, Step::Focus { call } if call.to_string().contains("'DP-1'"))));
    }

    #[test]
    fn docked_to_undocked_with_collapse_says_so() {
        let laptop = monitors("laptop");
        let p = plan(
            &docked_session(),
            &[],
            Some(&laptop),
            &with_missing(MissingMonitor::Collapse),
            &RestoreOptions::default(),
            false,
        );
        let m = moves(&p);
        assert_eq!(m[1].1, "eDP-1");
        assert!(m[1].2.as_deref().unwrap().contains("collapsed"), "{m:?}");
    }

    #[test]
    fn undocked_to_docked_keeps_everything_where_it_was() {
        let laptop = monitors("laptop");
        let docked = monitors("docked");
        let mut s = session(vec![saved("foot", (1, "1"), 0), saved("code", (2, "2"), 0)]);
        s.monitors = laptop.iter().map(saved_monitor).collect();
        for missing in [
            MissingMonitor::PreserveNumbers,
            MissingMonitor::Remap,
            MissingMonitor::Collapse,
        ] {
            let p = plan(
                &s,
                &[],
                Some(&docked),
                &with_missing(missing),
                &RestoreOptions::default(),
                false,
            );
            let m = moves(&p);
            assert!(
                m.iter().all(|(_, monitor, _)| monitor == "eDP-1"),
                "{missing:?}: {m:?}"
            );
            assert!(!p
                .steps
                .iter()
                .any(|s| matches!(s, Step::MonitorMissing { .. })));
        }
    }

    #[test]
    fn the_same_display_on_another_port_is_followed_and_its_windows_shifted() {
        let elsewhere = monitors("docked-elsewhere");
        let p = plan(
            &docked_session(),
            &[],
            Some(&elsewhere),
            &with_missing(MissingMonitor::Remap),
            &RestoreOptions::default(),
            false,
        );
        let m = moves(&p);
        let dell = m.iter().find(|(ws, _, _)| ws == "3").unwrap();
        assert_eq!(dell.1, "DP-2");
        assert!(dell.2.as_deref().unwrap().contains("serial"), "{m:?}");
        // The Dell is now left of the panel, at x=0: same place on it.
        assert_eq!(p.geometry.get(&2).unwrap().at, [1280, 100]);
    }

    #[test]
    fn a_0_1_snapshot_is_never_fitted() {
        let laptop = monitors("laptop");
        let mut s = docked_session();
        s.loaded_from = Some(1);
        let p = plan(
            &s,
            &[],
            Some(&laptop),
            &with_missing(MissingMonitor::Remap),
            &RestoreOptions::default(),
            false,
        );
        assert!(p.geometry.is_empty());
    }

    #[test]
    fn a_plan_serialises_as_tagged_actions() {
        let s = session(vec![saved("foot", (1, "1"), 0)]);
        let p = plan(&s, &[], None, &config(), &RestoreOptions::default(), false);
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["steps"][0]["action"], "spawn");
        assert_eq!(json["steps"][0]["class"], "foot");
        assert_eq!(json["steps"][1]["action"], "sweep");
        assert_eq!(json["launches"], 1);
    }

    // ── --layout-only ──

    fn layout_only() -> RestoreOptions {
        RestoreOptions {
            layout_only: true,
            ..Default::default()
        }
    }

    #[test]
    fn layout_only_launches_nothing_and_moves_only_what_is_out_of_place() {
        let mut notes = saved("obsidian", (3, "3"), 100);
        notes.floating = true;
        let s = session(vec![
            saved("foot", (1, "1"), 0),
            saved("code", (2, "2"), 0),
            notes,
            saved("mpv", (4, "4"), 0),
        ]);
        let mut tiled_notes = live("obsidian", (3, "3"));
        tiled_notes.at = [0, 0];
        let desktop = [
            live("foot", (1, "1")),
            live("code", (5, "5")),
            tiled_notes,
            live("stranger", (2, "2")),
        ];
        let p = plan(&s, &desktop, None, &config(), &layout_only(), false);
        assert_eq!((p.launches, p.already_open, p.not_open), (0, 1, 1));
        assert!(!p.steps.iter().any(|s| matches!(s, Step::Sweep { .. })));
        let placed: Vec<(&str, usize)> = p
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Place { class, calls, .. } => Some((class.as_str(), calls.len())),
                _ => None,
            })
            .collect();
        assert_eq!(placed, vec![("code", 1), ("obsidian", 4)]);
    }

    #[test]
    fn layout_only_tiles_a_window_that_was_tiled() {
        let s = session(vec![saved("foot", (1, "1"), 0)]);
        let mut floating = live("foot", (1, "1"));
        floating.floating = true;
        let p = plan(&s, &[floating], None, &config(), &layout_only(), false);
        assert!(p.steps.contains(&Step::Place {
            client: 0,
            class: "foot".into(),
            address: "0xfoot".into(),
            calls: vec![Action::Tile {
                window: "0xfoot".into()
            }],
        }));
    }

    /// Asked for by name, so the tree is rebuilt whatever a restore that
    /// launches would do, short of it being turned off.
    #[test]
    fn layout_only_rebuilds_trees_whose_windows_are_all_open() {
        let s = tree_session(true);
        let both = [live("foot", (2, "2")), live("code", (7, "7"))];
        let arranged = |mode, desktop: &[HyprClient]| {
            plan(&s, desktop, None, &with_layout(mode), &layout_only(), false)
                .steps
                .iter()
                .any(|s| matches!(s, Step::Arrange { .. }))
        };
        assert!(arranged(LayoutMode::ReadingOrder, &both));
        assert!(!arranged(LayoutMode::Off, &both));
        assert!(!arranged(LayoutMode::ReadingOrder, &both[..1]));
    }

    #[test]
    fn merging_rebuilds_a_tree_around_the_windows_already_there() {
        let s = tree_session(true);
        let opts = RestoreOptions {
            missing_only: true,
            ..Default::default()
        };
        let desktop = [live("foot", (2, "2"))];
        let p = plan(
            &s,
            &desktop,
            None,
            &with_layout(LayoutMode::BestEffort),
            &opts,
            false,
        );
        assert_eq!(spawned(&p).len(), 1, "only code is missing");
        assert!(p.steps.iter().any(|s| matches!(s, Step::Arrange { .. })));
    }

    fn group_session() -> Session {
        let mut a = saved("foot", (1, "1"), 0);
        let mut b = saved("code", (1, "1"), 0);
        (a.group, a.group_position) = (Some(0), Some(1));
        (b.group, b.group_position) = (Some(0), Some(0));
        session(vec![a, b])
    }

    #[test]
    fn a_group_with_a_window_hyprwake_does_not_launch_is_put_together_afterwards() {
        let mut s = group_session();
        s.clients[1].launch.spawn = false;
        let mut c = config();
        c.restore.groups = GroupMode::Regroup;
        let p = plan(&s, &[], None, &c, &RestoreOptions::default(), false);
        assert!(p.steps.contains(&Step::Regroup {
            group: 0,
            workspace: "1".into(),
            clients: vec![1, 0],
            classes: vec!["code".into(), "foot".into()],
        }));
        assert_eq!(p.groups_unrestored, 0);
    }

    #[test]
    fn layout_only_says_nothing_of_a_group_that_is_still_one() {
        let s = group_session();
        let grouped = |tabs: &[&str]| -> Vec<HyprClient> {
            ["foot", "code"]
                .iter()
                .map(|class| {
                    let mut w = live(class, (1, "1"));
                    w.grouped = tabs.iter().map(|t| t.to_string()).collect();
                    w
                })
                .collect()
        };
        let unrestored = |d: &[HyprClient]| {
            plan(&s, d, None, &config(), &layout_only(), false).groups_unrestored
        };
        assert_eq!(unrestored(&grouped(&["0xfoot", "0xcode"])), 0);
        assert_eq!(unrestored(&grouped(&[])), 1);
    }

    #[test]
    fn in_the_same_login_a_window_is_known_by_its_address() {
        let mut s = session(vec![saved("foot", (1, "1"), 0), saved("foot", (2, "2"), 0)]);
        s.clients[0].address = "0xa".into();
        s.clients[1].address = "0xb".into();
        // Swapped since: by workspace alone each would be taken for the other.
        let mut a = live("foot", (2, "2"));
        a.address = "0xa".into();
        let mut b = live("foot", (1, "1"));
        b.address = "0xb".into();
        let p = plan(&s, &[a, b], None, &config(), &layout_only(), false);
        assert!(p.steps.iter().any(|s| matches!(s,
            Step::Place { client: 0, address, .. } if address == "0xa")));
        assert_eq!(p.already_open, 0);
    }
}
