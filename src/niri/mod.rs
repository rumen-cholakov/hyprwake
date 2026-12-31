//! niri: its socket, its rows of columns, its actions.
//!
//! niri says where its windows are and moves them by number, without going
//! there. What it lacks is a way to say beforehand where the window of a
//! command goes: it opens in front of you, and is sent to its place from
//! there. Nor does it say whether a column shows its windows as tabs.
//!
//! Tested with niri 26.04.

mod desk;
mod ipc;

use crate::compositor::{
    alike, Action, Arrangement, Column, Compositor, CompositorError, Events, Output, Window,
};
use crate::config::Config;
use crate::doctor::{Check, Status};
use crate::launcher;
use crate::layout::Tiling;
use desk::{Desk, Space, Win};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

type Asked<T> = Result<T, CompositorError>;

pub struct Niri;

/// Whether this process was started inside niri.
pub fn is_running() -> bool {
    ipc::socket().is_some()
}

/// What this process has done that niri cannot tell.
struct Memory {
    /// The processes it started, with the marks their windows are known by.
    started: Vec<(i32, String)>,
    /// The saved workspaces in their order, with the monitor each belongs on.
    homes: Vec<(String, Option<String>)>,
    /// Which workspace stands for a saved one, by its number. A row has no
    /// gaps and is renumbered all the time.
    known: BTreeMap<String, u64>,
}

static MEMORY: Mutex<Memory> = Mutex::new(Memory {
    started: Vec::new(),
    homes: Vec::new(),
    known: BTreeMap::new(),
});

fn memory() -> MutexGuard<'static, Memory> {
    MEMORY.lock().unwrap_or_else(|e| e.into_inner())
}

fn failed(why: impl Into<String>) -> CompositorError {
    CompositorError::Failed(why.into())
}

/// How long niri gets to carry something out and windows to follow.
const SETTLE: Duration = Duration::from_millis(600);

/// Look until `done` or out of patience.
fn wait(mut done: impl FnMut(&Desk) -> bool) -> Asked<Desk> {
    let deadline = Instant::now() + SETTLE;
    loop {
        let desk = Desk::look()?;
        if done(&desk) || Instant::now() >= deadline {
            return Ok(desk);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

// ── Workspaces ─────────────────────────────────────────────────────────────

/// What a saved workspace is called here: a name, or a place in a row.
#[derive(Debug, PartialEq)]
enum Called<'a> {
    Name(&'a str),
    Place(Option<&'a str>, usize),
}

fn called(selector: &str) -> Called<'_> {
    let name = selector.strip_prefix("name:").unwrap_or(selector);
    if let Ok(place) = name.parse() {
        return Called::Place(None, place);
    }
    match name.rsplit_once(':') {
        Some((output, place)) if !output.is_empty() => match place.parse() {
            Ok(place) => Called::Place(Some(output), place),
            Err(_) => Called::Name(name),
        },
        _ => Called::Name(name),
    }
}

/// The workspace a selector stands for, if there is one already.
fn existing<'a>(desk: &'a Desk, memory: &Memory, selector: &str) -> Option<&'a Space> {
    if let Some(space) = memory.known.get(selector).and_then(|id| desk.space(*id)) {
        return Some(space);
    }
    let taken = |s: &&Space| memory.known.values().any(|id| *id == s.id);
    match called(selector) {
        Called::Name(name) => desk.spaces.iter().find(|s| s.name.as_deref() == Some(name)),
        Called::Place(output, place) => {
            let home = home(desk, memory, selector, output)?;
            desk.spaces
                .iter()
                .filter(|s| s.output.as_deref() == Some(home) && s.idx == place)
                .filter(|s| s.name.is_none())
                .find(|s| !taken(s))
        }
    }
}

/// The monitor a saved workspace goes to: the one the restore gave it, the
/// one it is called after, or the one in front.
fn home<'a>(
    desk: &'a Desk,
    memory: &Memory,
    selector: &str,
    output: Option<&str>,
) -> Option<&'a str> {
    let given = memory.homes.iter().find(|(w, _)| w == selector);
    let wanted = given.and_then(|(_, home)| home.as_deref()).or(output);
    let here = |name: &str| {
        let mut spaces = desk.spaces.iter();
        spaces.find_map(|s| s.output.as_deref().filter(|o| *o == name))
    };
    wanted.and_then(here).or_else(|| desk.focused_output())
}

/// The workspace a selector stands for, or the empty one that every row ends
/// with, which becomes it.
fn space_for(selector: &str) -> Asked<u64> {
    let desk = Desk::look()?;
    let mut memory = memory();
    if let Some(space) = existing(&desk, &memory, selector) {
        let id = space.id;
        memory.known.insert(selector.to_string(), id);
        return Ok(id);
    }
    let output = match called(selector) {
        Called::Place(output, _) => output,
        Called::Name(_) => None,
    };
    let last = home(&desk, &memory, selector, output)
        .and_then(|home| {
            let row = desk.spaces.iter();
            row.filter(|s| s.output.as_deref() == Some(home))
                .max_by_key(|s| s.idx)
        })
        .ok_or_else(|| failed("no monitor to put a workspace on"))?;
    memory.known.insert(selector.to_string(), last.id);
    if let Called::Name(name) = called(selector) {
        let workspace = json!({ "Id": last.id });
        ipc::act(
            "SetWorkspaceName",
            json!({ "name": name, "workspace": workspace }),
        )?;
    }
    Ok(last.id)
}

/// The place a workspace has to move to so that the saved ones of its row
/// are in their order.
fn earlier(desk: &Desk, memory: &Memory, selector: &str) -> Option<(u64, usize)> {
    let space = desk.space(*memory.known.get(selector)?)?;
    let mine = memory.homes.iter().position(|(w, _)| w == selector)?;
    // One with a name is there even with nothing on it.
    let there = |other: &str| match (memory.known.get(other), called(other)) {
        (Some(id), _) => desk.space(*id),
        (None, Called::Name(_)) => existing(desk, memory, other),
        (None, Called::Place(..)) => None,
    };
    let after = memory.homes[mine + 1..]
        .iter()
        .filter_map(|(other, _)| there(other))
        .filter(|s| s.output == space.output)
        .map(|s| s.idx)
        .min()?;
    (after < space.idx).then_some((space.id, after))
}

fn send(window: u64, selector: &str) -> Asked<()> {
    if selector.starts_with("special") {
        // There is no scratchpad; it stays where it is.
        return Ok(());
    }
    let space = space_for(selector)?;
    let to = |id: u64| {
        let reference = json!({ "Id": id });
        json!({ "window_id": window, "reference": reference, "focus": false })
    };
    ipc::act("MoveWindowToWorkspace", to(space))?;
    let desk = Desk::look()?;
    if let Some((id, index)) = earlier(&desk, &memory(), selector) {
        let reference = json!({ "Id": id });
        ipc::act(
            "MoveWorkspaceToIndex",
            json!({ "index": index, "reference": reference }),
        )?;
    }
    Ok(())
}

// ── Windows ────────────────────────────────────────────────────────────────

fn id(window: &str) -> Asked<u64> {
    window
        .parse()
        .map_err(|_| failed(format!("{window} is no window of niri's")))
}

/// A floating window is moved by a distance: a position would be counted
/// from the edge of a panel, and niri does not say where that is.
fn move_to(window: &str, at: [i32; 2]) -> Asked<()> {
    let desk = wait(|desk| {
        desk.window(window)
            .is_none_or(|w| w.layout.tile_pos_in_workspace_view.is_some())
    })?;
    let now = desk.windows(&BTreeMap::new());
    let now = now
        .iter()
        .find(|w| w.address == window && w.floating)
        .ok_or_else(|| failed("it does not float"))?;
    let by = [0, 1].map(|i| json!({ "AdjustFixed": f64::from(at[i] - now.at[i]) }));
    let [x, y] = by;
    ipc::act(
        "MoveFloatingWindow",
        json!({ "id": id(window)?, "x": x, "y": y }),
    )
}

fn set_size(window: u64, action: &str, size: i32) -> Asked<()> {
    ipc::act(
        action,
        json!({ "id": window, "change": { "SetFixed": size.max(1) } }),
    )
}

fn fill_screen(window: &str, action: &str) -> Asked<()> {
    // It is a switch, and does not say which way it is.
    let desk = Desk::look()?;
    let covers = desk.window(window).is_some_and(|w| {
        let space = w.workspace_id.and_then(|id| desk.space(id));
        let screen = space.and_then(|s| desk.screen_of(s));
        screen.is_some_and(|s| desk::covers(w, s))
    });
    if covers {
        return Ok(());
    }
    ipc::act(action, json!({ "id": id(window)? }))
}

// ── Arranging ──────────────────────────────────────────────────────────────

/// Build a row of columns. The first window stays, which keeps the workspace
/// from vanishing. The others leave it and come back, the last one first, as
/// a window always arrives right of the column that is in front. Then those
/// that share a column join the one to their left.
fn arrange(columns: &[Column<String>]) -> Asked<()> {
    let desk = Desk::look()?;
    let first = columns
        .first()
        .and_then(|c| desk.window(&c.tiles[0]))
        .ok_or_else(|| failed("its windows are gone"))?;
    let space = first
        .workspace_id
        .and_then(|id| desk.space(id))
        .ok_or_else(|| failed("its workspace is gone"))?;
    let here = desk.columns(space.id);
    let names = |c: &Vec<&Win>| -> Vec<String> { c.iter().map(|w| w.id.to_string()).collect() };
    let in_order = here
        .iter()
        .map(names)
        .eq(columns.iter().map(|c| c.tiles.clone()));
    if !in_order {
        shuffle(&desk, space, columns)?;
    }
    resize(&desk, space, columns)?;
    let wanted = Arrangement::Columns(columns.to_vec());
    wait(|desk| {
        let now = desk
            .space(space.id)
            .and_then(|space| desk.arrangement(space));
        now.is_some_and(|now| alike(&wanted, &now, 0.01))
    })?;
    Ok(())
}

fn shuffle(desk: &Desk, space: &Space, columns: &[Column<String>]) -> Asked<()> {
    let tiles = columns.iter().flat_map(|c| &c.tiles);
    let others = tiles.skip(1).map(|w| id(w)).collect::<Asked<Vec<u64>>>()?;
    let row = desk.spaces.iter().filter(|s| s.output == space.output);
    let aside = row
        .max_by_key(|s| s.idx)
        .filter(|s| s.id != space.id)
        .ok_or_else(|| failed("no empty workspace to rearrange its windows on"))?;
    let send = |window: u64, id: u64| {
        let reference = json!({ "Id": id });
        ipc::act(
            "MoveWindowToWorkspace",
            json!({ "window_id": window, "reference": reference, "focus": false }),
        )
    };
    for window in &others {
        send(*window, aside.id)?;
    }
    for window in others.iter().rev() {
        send(*window, space.id)?;
    }
    for column in columns {
        for window in &column.tiles[1..] {
            ipc::act("ConsumeOrExpelWindowLeft", json!({ "id": id(window)? }))?;
        }
    }
    // It lost the focus on its way.
    match desk.windows.iter().find(|w| w.is_focused) {
        Some(focused) if others.contains(&focused.id) => {
            ipc::act("FocusWindow", json!({ "id": focused.id }))
        }
        _ => Ok(()),
    }
}

fn resize(desk: &Desk, space: &Space, columns: &[Column<String>]) -> Asked<()> {
    let screen = desk
        .screen_of(space)
        .ok_or_else(|| failed("its monitor is off"))?;
    for column in columns {
        let Some(window) = desk.window(&column.tiles[0]) else {
            continue;
        };
        let tile = f64::from(column.share) * f64::from(screen.width);
        let width = tile - frame(window).0;
        set_size(window.id, "SetWindowWidth", width.round() as i32)?;
    }
    if columns.iter().all(|c| c.heights.is_empty()) {
        return Ok(());
    }
    // How much there is to share is known once windows share it.
    let limit = f64::from(screen.height);
    let desk = wait(|desk| desk.columns(space.id).iter().all(|c| tall(c) <= limit))?;
    for (column, now) in columns.iter().zip(desk.columns(space.id)) {
        let all = tall(&now);
        // The last one takes what the others leave.
        for (window, share) in now.iter().zip(&column.heights).take(now.len() - 1) {
            let height = f64::from(*share) * all - frame(window).1;
            set_size(window.id, "SetWindowHeight", height.round() as i32)?;
        }
    }
    Ok(())
}

fn tall(column: &[&Win]) -> f64 {
    column.iter().map(|w| w.layout.tile_size.1).sum()
}

/// What a border adds to a window.
fn frame(window: &Win) -> (f64, f64) {
    let layout = &window.layout;
    (
        layout.tile_size.0 - f64::from(layout.window_size.0),
        layout.tile_size.1 - f64::from(layout.window_size.1),
    )
}

// ── The backend ────────────────────────────────────────────────────────────

impl Compositor for Niri {
    fn name(&self) -> &'static str {
        "niri"
    }

    fn version(&self) -> Asked<String> {
        ipc::ask("Version")
    }

    fn instance(&self) -> Option<String> {
        crate::compositor::socket_age(&ipc::socket()?)
    }

    fn windows(&self) -> Asked<Vec<Window>> {
        let desk = Desk::look()?;
        let memory = memory();
        let mut windows = desk.windows(&memory.known);
        for window in &mut windows {
            let mark = memory
                .started
                .iter()
                .find(|(pid, _)| crate::process::descends(window.pid, *pid));
            window.tags.extend(mark.map(|(_, mark)| mark.clone()));
        }
        Ok(windows)
    }

    fn outputs(&self) -> Asked<Vec<Output>> {
        Ok(Desk::look()?.outputs(&memory().known))
    }

    fn tiling(&self) -> Tiling {
        Desk::look().map_or_else(
            |_| Tiling::Told {
                kind: desk::KIND,
                workspaces: vec![],
            },
            |desk| desk.tiling(&memory().known),
        )
    }

    fn workspace(&self, text: &str) -> String {
        let output = || Some(Desk::look().ok()?.focused_output()?.to_string());
        match text.parse::<usize>().ok().and_then(|_| output()) {
            Some(output) => format!("{output}:{text}"),
            None => text.to_string(),
        }
    }

    fn expect(&self, homes: &[(String, Option<String>)]) {
        memory().homes = homes.to_vec();
    }

    fn perform(&self, action: &Action) -> Asked<()> {
        match action {
            Action::Launch { command, mark, .. } => launcher::start(
                command,
                |argv| ipc::act("Spawn", json!({ "command": argv })),
                |pid| {
                    if let Some(mark) = mark {
                        memory().started.push((pid, mark.clone()));
                    }
                    Ok(())
                },
            ),
            Action::Unmark { mark, .. } => {
                memory().started.retain(|(_, m)| m != mark);
                Ok(())
            }
            Action::SendToWorkspace { window, workspace } => send(id(window)?, workspace),
            Action::Float { window } => {
                ipc::act("MoveWindowToFloating", json!({ "id": id(window)? }))
            }
            Action::Tile { window } => ipc::act("MoveWindowToTiling", json!({ "id": id(window)? })),
            Action::Resize { window, size } => {
                set_size(id(window)?, "SetWindowWidth", size[0])?;
                set_size(id(window)?, "SetWindowHeight", size[1])
            }
            Action::MoveTo { window, at } => move_to(window, *at),
            // Nothing stays in view across workspaces here.
            Action::Pin { .. } => Ok(()),
            Action::Fullscreen {
                window,
                maximized: false,
            } => fill_screen(window, "FullscreenWindow"),
            Action::Fullscreen { window, .. } => fill_screen(window, "MaximizeWindowToEdges"),
            Action::Close { window } => ipc::act("CloseWindow", json!({ "id": id(window)? })),
            Action::WorkspaceToMonitor { workspace, monitor } => {
                let desk = Desk::look()?;
                let mut memory = memory();
                let Some(space) = existing(&desk, &memory, workspace) else {
                    return Ok(());
                };
                if space.output.as_deref() == Some(monitor) {
                    return Ok(());
                }
                // Its place in another row says nothing.
                memory.known.insert(workspace.clone(), space.id);
                let reference = json!({ "Id": space.id });
                ipc::act(
                    "MoveWorkspaceToMonitor",
                    json!({ "output": monitor, "reference": reference }),
                )
            }
            Action::FocusMonitor(name) => ipc::act("FocusMonitor", json!({ "output": name })),
            Action::FocusWorkspace(selector) => {
                let desk = Desk::look()?;
                match existing(&desk, &memory(), selector) {
                    // Going where one is can mean going back.
                    Some(space) if space.is_focused => Ok(()),
                    Some(space) if space.is_active => {
                        ipc::act("FocusMonitor", json!({ "output": space.output }))
                    }
                    Some(space) => {
                        let reference = json!({ "Id": space.id });
                        ipc::act("FocusWorkspace", json!({ "reference": reference }))
                    }
                    None => Ok(()),
                }
            }
            Action::FocusWindow(window) => ipc::act("FocusWindow", json!({ "id": id(window)? })),
            Action::Group { .. } => Err(failed("niri has no window groups")),
            Action::Arrange { windows, .. } => match windows {
                Arrangement::Columns(columns) => arrange(columns),
                _ => Err(failed("niri tiles in columns only")),
            },
        }
    }

    fn spell(&self, action: &Action) -> String {
        let named = |selector: &str| {
            let name = selector.strip_prefix("name:").unwrap_or(selector);
            crate::lua::shell_join(&[name.to_string()])
        };
        match action {
            Action::Launch {
                command, workspace, ..
            } => format!("spawn-sh -- {command}  # then to {}", named(workspace)),
            Action::Unmark { .. } | Action::Pin { .. } => "# nothing".into(),
            Action::SendToWorkspace { window, workspace } => format!(
                "move-window-to-workspace --window-id {window} --focus false {}",
                named(workspace)
            ),
            Action::Float { window } => format!("move-window-to-floating --id {window}"),
            Action::Tile { window } => format!("move-window-to-tiling --id {window}"),
            Action::Resize { window, size } => format!(
                "set-window-width --id {window} {}; set-window-height --id {window} {}",
                size[0], size[1]
            ),
            Action::MoveTo { window, at } => {
                format!(
                    "move-floating-window --id {window}  # to {},{}",
                    at[0], at[1]
                )
            }
            Action::Fullscreen { window, .. } => format!("fullscreen-window --id {window}"),
            Action::Close { window } => format!("close-window --id {window}"),
            Action::WorkspaceToMonitor { workspace, monitor } => format!(
                "move-workspace-to-monitor --reference {} {monitor}",
                named(workspace)
            ),
            Action::FocusMonitor(name) => format!("focus-monitor {name}"),
            Action::FocusWorkspace(selector) => format!("focus-workspace {}", named(selector)),
            Action::FocusWindow(window) => format!("focus-window --id {window}"),
            Action::Group { tabs, .. } => format!("# {} as a group", tabs.join(", ")),
            Action::Arrange { workspace, .. } => format!("# columns of {}", named(workspace)),
        }
    }

    fn command(&self) -> &'static str {
        "niri msg action"
    }

    fn events(&self) -> std::io::Result<Box<dyn Events>> {
        ipc::follow()
    }

    fn checks(&self, _config: &Config) -> Vec<Check> {
        match self.version() {
            Err(e) => vec![Check::new("niri", Status::Fail, e.to_string())],
            Ok(version) => vec![
                Check::new("niri", Status::Ok, version),
                Check::new(
                    "layout",
                    Status::Ok,
                    "columns are put back with their widths and heights; niri does not say \
                     which of them show tabs",
                ),
            ],
        }
    }

    fn startup(&self, binary: &str, max_age: &str) -> String {
        format!(
            "// in ~/.config/niri/config.kdl\n\
             spawn-at-startup \"{binary}\" \"restore\" \"--max-age\" \"{max_age}\"\n\
             spawn-at-startup \"{binary}\" \"watch\"\n"
        )
    }
}

#[cfg(test)]
mod tests;
