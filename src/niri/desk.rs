//! What niri says about its windows, workspaces and monitors, in the terms
//! the rest of hyprwake has for them.
//!
//! A workspace of niri has no name unless you give it one, only a place in
//! its monitor's row, and rows are renumbered as workspaces come and go. So
//! one without a name is called by its monitor and its place, `DP-1:2`.

use crate::compositor::{Arrangement, Column, CompositorError, Output, Window};
use crate::layout::{Tiling, Told};
use crate::workspace::WorkspaceRef;
use serde::Deserialize;
use std::cmp::Reverse;
use std::collections::BTreeMap;

/// Hyprland's name for the same thing.
pub const KIND: &str = "scrolling";

#[derive(Debug, Clone, Deserialize)]
pub struct Win {
    pub id: u64,
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub pid: Option<i32>,
    pub workspace_id: Option<u64>,
    #[serde(default)]
    pub is_focused: bool,
    #[serde(default)]
    pub is_floating: bool,
    pub layout: Place,
    #[serde(default)]
    pub focus_timestamp: Option<Moment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct Moment {
    secs: u64,
    nanos: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Place {
    /// Which column and which tile of it, from 1.
    pub pos_in_scrolling_layout: Option<(usize, usize)>,
    pub tile_size: (f64, f64),
    pub window_size: (i32, i32),
    /// For floating windows.
    pub tile_pos_in_workspace_view: Option<(f64, f64)>,
    pub window_offset_in_tile: (f64, f64),
}

#[derive(Debug, Clone, Deserialize)]
pub struct Space {
    pub id: u64,
    pub idx: usize,
    pub name: Option<String>,
    pub output: Option<String>,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub is_focused: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Screen {
    pub name: String,
    #[serde(default)]
    pub make: String,
    #[serde(default)]
    pub model: String,
    pub serial: Option<String>,
    #[serde(default)]
    pub modes: Vec<Mode>,
    pub current_mode: Option<usize>,
    /// `None` while it is off.
    pub logical: Option<Logical>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Mode {
    width: u32,
    height: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Logical {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    #[serde(default)]
    pub transform: String,
}

/// Everything there is, asked for at once.
pub struct Desk {
    pub windows: Vec<Win>,
    pub spaces: Vec<Space>,
    pub screens: BTreeMap<String, Screen>,
}

impl Desk {
    pub fn look() -> Result<Self, CompositorError> {
        let mut spaces: Vec<Space> = super::ipc::ask("Workspaces")?;
        spaces.sort_by(|a, b| (&a.output, a.idx).cmp(&(&b.output, b.idx)));
        Ok(Desk {
            windows: super::ipc::ask("Windows")?,
            screens: super::ipc::ask("Outputs")?,
            spaces,
        })
    }

    pub fn space(&self, id: u64) -> Option<&Space> {
        self.spaces.iter().find(|s| s.id == id)
    }

    pub fn window(&self, address: &str) -> Option<&Win> {
        self.windows.iter().find(|w| w.id.to_string() == address)
    }

    /// The monitors that are on.
    fn lit(&self) -> impl Iterator<Item = (&Screen, &Logical)> {
        self.screens
            .values()
            .filter_map(|s| Some((s, s.logical.as_ref()?)))
    }

    pub fn screen_of(&self, space: &Space) -> Option<&Logical> {
        let name = space.output.as_ref()?;
        self.screens.get(name)?.logical.as_ref()
    }

    pub fn focused_output(&self) -> Option<&str> {
        self.spaces.iter().find(|s| s.is_focused)?.output.as_deref()
    }

    /// The tiled windows of a workspace, column by column.
    pub fn columns(&self, space: u64) -> Vec<Vec<&Win>> {
        let mut out: BTreeMap<usize, Vec<(usize, &Win)>> = BTreeMap::new();
        for window in &self.windows {
            let here = window.workspace_id == Some(space);
            if let Some((column, tile)) = window.layout.pos_in_scrolling_layout.filter(|_| here) {
                out.entry(column).or_default().push((tile, window));
            }
        }
        out.into_values()
            .map(|mut column| {
                column.sort_by_key(|(tile, _)| *tile);
                column.into_iter().map(|(_, w)| w).collect()
            })
            .collect()
    }

    /// `known` has the workspaces that stand for one of another name.
    pub fn called(&self, space: &Space, known: &BTreeMap<String, u64>) -> WorkspaceRef {
        if let Some(name) = &space.name {
            return WorkspaceRef::new(0, name);
        }
        if let Some((selector, _)) = known.iter().find(|(_, id)| **id == space.id) {
            return by_selector(selector);
        }
        let output = space.output.as_deref().unwrap_or_default();
        WorkspaceRef::new(0, format!("{output}:{}", space.idx))
    }

    pub fn windows(&self, known: &BTreeMap<String, u64>) -> Vec<Window> {
        let mut by_focus: Vec<&Win> = self.windows.iter().collect();
        by_focus.sort_by_key(|w| Reverse((w.is_focused, w.focus_timestamp)));
        let mut out = Vec::new();
        for space in &self.spaces {
            let monitor = self
                .lit()
                .position(|(s, _)| Some(&s.name) == space.output.as_ref());
            let Some((monitor, screen)) = monitor.zip(self.screen_of(space)) else {
                continue;
            };
            let columns = self.columns(space.id);
            for window in &self.windows {
                if window.workspace_id != Some(space.id) {
                    continue;
                }
                let class = window.app_id.clone().unwrap_or_default();
                let title = window.title.clone().unwrap_or_default();
                let at = place(window, &columns);
                let (width, height) = window.layout.window_size;
                out.push(Window {
                    address: window.id.to_string(),
                    initial_class: class.clone(),
                    class,
                    initial_title: title.clone(),
                    title,
                    workspace: self.called(space, known),
                    monitor: monitor as i32,
                    at: [screen.x + at[0], screen.y + at[1]],
                    size: [width, height],
                    floating: window.is_floating,
                    pinned: false,
                    fullscreen: if covers(window, screen) { 2 } else { 0 },
                    focus_history_id: by_focus
                        .iter()
                        .position(|w| w.id == window.id)
                        .map_or(-1, |n| n as i32),
                    pid: window.pid.unwrap_or(0),
                    mapped: true,
                    grouped: vec![],
                    visible: true,
                    tags: vec![],
                });
            }
        }
        out
    }

    pub fn outputs(&self, known: &BTreeMap<String, u64>) -> Vec<Output> {
        self.lit()
            .enumerate()
            .map(|(id, (screen, at))| {
                let mode = screen.current_mode.and_then(|n| screen.modes.get(n));
                let turned = turned(&at.transform);
                let pixels = |n: u32| (f64::from(n) * at.scale).round() as u32;
                let (width, height) = match mode {
                    Some(mode) => (mode.width, mode.height),
                    None if turned % 2 == 1 => (pixels(at.height), pixels(at.width)),
                    None => (pixels(at.width), pixels(at.height)),
                };
                let mut here = self
                    .spaces
                    .iter()
                    .filter(|s| s.output.as_deref() == Some(screen.name.as_str()) && s.is_active);
                let active = here.next();
                // What a monitor that says nothing about itself is called.
                let said = |s: &str| if s == "Unknown" { "" } else { s }.to_string();
                Output {
                    id: id as i32,
                    name: screen.name.clone(),
                    width,
                    height,
                    transform: turned,
                    active_workspace: active.map(|s| self.called(s, known)),
                    special: None,
                    focused: active.is_some_and(|s| s.is_focused),
                    make: said(&screen.make),
                    model: said(&screen.model),
                    serial: said(screen.serial.as_deref().unwrap_or_default()),
                    scale: at.scale as f32,
                    x: at.x,
                    y: at.y,
                    reserved: [0; 4],
                }
            })
            .collect()
    }

    pub fn tiling(&self, known: &BTreeMap<String, u64>) -> Tiling {
        let told = self.spaces.iter().map(|space| Told {
            workspace: self.called(space, known).selector(),
            windows: self.arrangement(space),
            notes: vec![],
        });
        Tiling::Told {
            kind: KIND,
            workspaces: told.collect(),
        }
    }

    pub fn arrangement(&self, space: &Space) -> Option<Arrangement<String>> {
        let width = f64::from(self.screen_of(space)?.width.max(1));
        let columns = self.columns(space.id);
        let read = |column: &Vec<&Win>| {
            let all: f64 = column.iter().map(|w| w.layout.tile_size.1).sum();
            let part = |w: &&Win| rounded(w.layout.tile_size.1 / all.max(1.0));
            Column {
                share: rounded(column[0].layout.tile_size.0 / width).min(1.0),
                tiles: column.iter().map(|w| w.id.to_string()).collect(),
                heights: if column.len() > 1 {
                    column.iter().map(part).collect()
                } else {
                    vec![]
                },
            }
        };
        (!columns.is_empty()).then(|| Arrangement::Columns(columns.iter().map(read).collect()))
    }
}

fn rounded(share: f64) -> f32 {
    ((share * 10_000.0).round() / 10_000.0) as f32
}

pub fn by_selector(selector: &str) -> WorkspaceRef {
    WorkspaceRef::from_selector(selector)
        .unwrap_or_else(|| WorkspaceRef::new(0, selector.strip_prefix("name:").unwrap_or(selector)))
}

/// Where a window is on its monitor. For a tiled one niri does not say, as
/// that depends on how far the row is scrolled; this is where it would be if
/// the row began at the edge.
fn place(window: &Win, columns: &[Vec<&Win>]) -> [i32; 2] {
    let layout = &window.layout;
    if let Some((x, y)) = layout.tile_pos_in_workspace_view {
        let (dx, dy) = layout.window_offset_in_tile;
        return [(x + dx).round() as i32, (y + dy).round() as i32];
    }
    let mut x = 0.0;
    for column in columns {
        let mut y = 0.0;
        for tile in column {
            if tile.id == window.id {
                return [x as i32, y as i32];
            }
            y += tile.layout.tile_size.1;
        }
        x += column[0].layout.tile_size.0;
    }
    [0, 0]
}

/// Whether a window has its whole monitor to itself. niri does not say what
/// is fullscreen; a tiled window is never this large.
pub fn covers(window: &Win, screen: &Logical) -> bool {
    let (width, height) = window.layout.tile_size;
    width >= f64::from(screen.width) && height >= f64::from(screen.height)
}

/// `Normal`, `90`, `Flipped270`, as the numbers Wayland has for them.
fn turned(transform: &str) -> u32 {
    let (flipped, angle) = match transform.strip_prefix("Flipped") {
        Some(rest) => (4, rest),
        None => (0, transform),
    };
    flipped + angle.parse::<u32>().unwrap_or(0) / 90
}
