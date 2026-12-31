//! What hyprwake asks of a compositor, in terms no one compositor owns.
//!
//! The planner and the executor decide in these terms. How an [`Action`] is
//! spelled, how windows are asked for and what the events look like is the
//! business of one module per compositor, each a [`Compositor`]
//! (docs/ROADMAP.md, "Keep the core compositor-neutral").

use crate::config::Config;
use crate::doctor::Check;
use crate::layout::Tiling;
use crate::session::Axis;
use crate::workspace::WorkspaceRef;
use serde::{Deserialize, Serialize};
use std::time::Duration;

// ── What there is ──────────────────────────────────────────────────────────

/// A window. The field names are those of Hyprland's JSON, which the other
/// backends translate into.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Window {
    pub address: String,
    pub class: String,
    #[serde(default, rename = "initialClass")]
    pub initial_class: String,
    #[serde(default)]
    pub title: String,
    /// The title the window had when it first mapped.
    #[serde(default, rename = "initialTitle")]
    pub initial_title: String,
    pub workspace: WorkspaceRef,
    #[serde(default)]
    pub monitor: i32,
    pub at: [i32; 2],
    pub size: [i32; 2],
    #[serde(default)]
    pub floating: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub fullscreen: u8,
    #[serde(default, rename = "focusHistoryID")]
    pub focus_history_id: i32,
    #[serde(default)]
    pub pid: i32,
    #[serde(default = "default_true")]
    pub mapped: bool,
    /// Addresses of every window in this window's group, empty when it is
    /// not grouped.
    #[serde(default)]
    pub grouped: Vec<String>,
    /// Whether it is the one its group shows; so is any window in no group.
    #[serde(default = "default_true")]
    pub visible: bool,
    /// Its tags. One given by a rule, as at launch, ends in `*`.
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Window {
    /// A window worth saving: actually on screen, owned by a live process,
    /// and identifiable by class. Unmapped or class-less surfaces are helper
    /// windows (tray bridges, tooltips) that reappear on their own.
    pub fn is_restorable(&self) -> bool {
        self.mapped && self.pid > 0 && !self.class.is_empty()
    }
}

/// A monitor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Output {
    pub id: i32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub transform: u32,
    #[serde(default, rename = "activeWorkspace")]
    pub active_workspace: Option<WorkspaceRef>,
    /// The special workspace shown over it: one without a name for none, and
    /// `None` where the compositor does not say.
    #[serde(default, rename = "specialWorkspace")]
    pub special: Option<WorkspaceRef>,
    #[serde(default)]
    pub focused: bool,
    /// Panel identity, for recognising the same display on a different port.
    ///
    /// `name` is a connector — `DP-1` is where a display is plugged in, not
    /// which display it is. A laptop that docks somewhere else gets a
    /// different name for the same panel, so these are captured too.
    #[serde(default)]
    pub make: String,
    #[serde(default)]
    pub model: String,
    /// Frequently empty: built-in panels often report no serial.
    #[serde(default)]
    pub serial: String,
    #[serde(default = "default_scale")]
    pub scale: f32,
    /// Position in the layout, in logical pixels.
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    /// What bars keep of it: left, top, right, bottom.
    #[serde(default)]
    pub reserved: [i32; 4],
}

impl Output {
    /// Width and height as laid out: turned and scaled.
    pub fn extent(&self) -> [i32; 2] {
        let size = [self.width, self.height].map(|n| (n as f32 / self.scale.max(0.1)) as i32);
        if self.transform % 2 == 1 {
            [size[1], size[0]]
        } else {
            size
        }
    }

    pub fn contains(&self, at: [i32; 2]) -> bool {
        let [w, h] = self.extent();
        (self.x..self.x + w).contains(&at[0]) && (self.y..self.y + h).contains(&at[1])
    }
}

fn default_scale() -> f32 {
    1.0
}

/// A position and size, in layout pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Geometry {
    pub at: [i32; 2],
    pub size: [i32; 2],
}

/// Where a floating window goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Float {
    pub geometry: Geometry,
    /// The same position from the corner of its monitor, which is what counts
    /// while its workspace is still on another one.
    pub on_monitor: [i32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

// ── The backends ───────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum CompositorError {
    #[error("{0}")]
    NotRunning(&'static str),
    #[error("{name} is not answering on {path}: {source}")]
    Unreachable {
        name: &'static str,
        path: String,
        source: std::io::Error,
    },
    #[error("dispatch rejected: {0}")]
    DispatchRejected(String),
    #[error("{0}")]
    Failed(String),
    #[error("JSON parse error: {0}")]
    ParseError(#[from] serde_json::Error),
    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),
}

type Asked<T> = Result<T, CompositorError>;

pub trait Compositor {
    /// Its name, as people write it.
    fn name(&self) -> &'static str;
    fn version(&self) -> Asked<String>;
    /// Which run of the compositor this is: the same string for as long as
    /// it lives, another after a restart.
    fn instance(&self) -> Option<String> {
        None
    }
    /// Whether it was started because the one before it crashed.
    fn after_a_crash(&self) -> bool {
        false
    }
    fn windows(&self) -> Asked<Vec<Window>>;
    fn outputs(&self) -> Asked<Vec<Output>>;
    /// How its workspaces are tiled, or what is needed to work that out.
    fn tiling(&self) -> Tiling {
        Tiling::default()
    }
    /// What someone who types `text` for a workspace means by it.
    fn workspace(&self, text: &str) -> String {
        text.to_string()
    }
    /// Told before anything is launched which workspaces are coming, in their
    /// order, and the monitor each belongs on if that is attached.
    fn expect(&self, _homes: &[(String, Option<String>)]) {}
    fn perform(&self, action: &Action) -> Asked<()>;
    /// An action as the compositor's own command line takes it, for
    /// `--dry-run`.
    fn spell(&self, action: &Action) -> String;
    /// What goes before that on a command line.
    fn command(&self) -> &'static str;
    /// Follow what happens from now on.
    fn events(&self) -> std::io::Result<Box<dyn Events>> {
        Err(std::io::Error::other(format!(
            "{} has no event stream",
            self.name()
        )))
    }
    /// What there is to say about an error that is not one window's fault.
    fn explain(&self, _error: &CompositorError) -> Option<&'static str> {
        None
    }
    /// What to add to its configuration to have the session restored at
    /// login.
    fn startup(&self, binary: &str, max_age: &str) -> String {
        crate::omarchy::autostart_snippet(binary, max_age)
    }
    /// What `doctor` should know about this compositor and its settings.
    fn checks(&self, _config: &Config) -> Vec<Check> {
        vec![]
    }
}

/// What the watcher needs to know about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Happening {
    /// Something that changes what a restore rebuilds.
    Layout,
    /// A monitor came or went.
    Outputs,
    /// The compositor is about to end, and windows will go one by one.
    Ending,
    /// Anything else, or nothing in the time given.
    Nothing,
    /// The compositor is gone.
    Gone,
}

pub trait Events {
    /// Wait for the next event, for so long at most.
    fn next(&mut self, wait: Option<Duration>) -> std::io::Result<Happening>;
}

/// Whether an error is only that nothing came in time.
pub fn timed_out(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// The compositor this process runs under. Hyprland where there is none, so
/// that what is missing has a name.
///
/// More than one can seem to be running: variables of an earlier login stay
/// in the systemd user manager. Then the desktop's own name decides.
pub fn current() -> &'static (dyn Compositor + Sync) {
    let hyprland = crate::hyprland::instance().is_some();
    let backends: [(bool, &'static (dyn Compositor + Sync)); 3] = [
        (crate::sway::is_running(), &crate::sway::Sway),
        (crate::niri::is_running(), &crate::niri::Niri),
        (hyprland, &crate::hyprland::Hyprland),
    ];
    let named = |variable: &str| {
        let value = std::env::var(variable).unwrap_or_default().to_lowercase();
        let here = |(_, c): &&(bool, &'static (dyn Compositor + Sync))| {
            value.split(':').any(|n| n == c.name().to_lowercase())
        };
        backends.iter().find(here).map(|(_, c)| *c)
    };
    if let Some(chosen) = named("HYPRWAKE_COMPOSITOR") {
        return chosen;
    }
    let running: Vec<_> = backends.iter().filter(|(is, _)| *is).collect();
    if running.len() > 1 {
        if let Some(desktop) = named("XDG_CURRENT_DESKTOP") {
            return desktop;
        }
    }
    running
        .first()
        .map_or(&crate::hyprland::Hyprland, |(_, c)| *c)
}

/// Names one run of a compositor by its socket: the file names the process,
/// and its age tells one process with that number from another.
pub fn socket_age(path: &std::path::Path) -> Option<String> {
    let made = std::fs::metadata(path).ok()?.modified().ok()?;
    let made = made.duration_since(std::time::UNIX_EPOCH).ok()?;
    let name = path.file_name()?.to_string_lossy();
    Some(format!("{name}-{}", made.as_secs()))
}

// ── Arrangements ───────────────────────────────────────────────────────────

/// How the tiles of one workspace share it. `T` is what stands on a tile: a
/// saved window's index while planning, a live window's address when asking.
#[derive(Debug, Clone, PartialEq)]
pub enum Arrangement<T> {
    /// Splits within splits: dwindle, and any tree of containers.
    Tree(Split<T>),
    /// Masters on one side, in order, and the rest stacked beside them.
    Master {
        side: Direction,
        /// The part of the workspace the masters take, 0.0–1.0.
        share: f32,
        masters: Vec<T>,
        stack: Vec<T>,
    },
    /// Columns side by side on a strip that may be wider than the screen.
    Columns(Vec<Column<T>>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Split<T> {
    Tile(T),
    Pair {
        axis: Axis,
        /// The part of the box `a` takes, 0.0–1.0.
        ratio: f32,
        a: Box<Split<T>>,
        b: Box<Split<T>>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column<T> {
    /// Its width as a part of the screen's, 0.0–1.0.
    pub share: f32,
    /// Top to bottom.
    pub tiles: Vec<T>,
    /// What part of the column each of them takes, or nothing where that is
    /// not known.
    pub heights: Vec<f32>,
}

impl<T> Split<T> {
    pub fn tiles(&self) -> Vec<&T> {
        match self {
            Split::Tile(t) => vec![t],
            Split::Pair { a, b, .. } => {
                let mut out = a.tiles();
                out.extend(b.tiles());
                out
            }
        }
    }

    /// The tile a new neighbour of this whole box is split from.
    pub fn first(&self) -> &T {
        match self {
            Split::Tile(t) => t,
            Split::Pair { a, .. } => a.first(),
        }
    }

    fn keep<U>(&self, f: &mut impl FnMut(&T) -> Option<U>) -> Option<Split<U>> {
        match self {
            Split::Tile(t) => f(t).map(Split::Tile),
            Split::Pair { axis, ratio, a, b } => match (a.keep(f), b.keep(f)) {
                (Some(a), Some(b)) => Some(Split::Pair {
                    axis: *axis,
                    ratio: *ratio,
                    a: Box::new(a),
                    b: Box::new(b),
                }),
                // What is left of a pair takes its whole box.
                (one, other) => one.or(other),
            },
        }
    }
}

impl<T> Arrangement<T> {
    /// Every tile, in order.
    pub fn tiles(&self) -> Vec<&T> {
        match self {
            Arrangement::Tree(split) => split.tiles(),
            Arrangement::Master { masters, stack, .. } => masters.iter().chain(stack).collect(),
            Arrangement::Columns(columns) => columns.iter().flat_map(|c| &c.tiles).collect(),
        }
    }

    /// The same arrangement of what `f` makes of each tile, closed up where
    /// it makes nothing. `None` when nothing is left.
    pub fn keep<U>(&self, mut f: impl FnMut(&T) -> Option<U>) -> Option<Arrangement<U>> {
        match self {
            Arrangement::Tree(split) => split.keep(&mut f).map(Arrangement::Tree),
            Arrangement::Master {
                side,
                share,
                masters,
                stack,
            } => {
                let mut masters: Vec<U> = masters.iter().filter_map(&mut f).collect();
                let mut stack: Vec<U> = stack.iter().filter_map(&mut f).collect();
                if masters.is_empty() && !stack.is_empty() {
                    masters.push(stack.remove(0));
                }
                (!masters.is_empty()).then_some(Arrangement::Master {
                    side: *side,
                    share: *share,
                    masters,
                    stack,
                })
            }
            Arrangement::Columns(columns) => {
                let kept: Vec<Column<U>> = columns
                    .iter()
                    .map(|c| {
                        let tiles: Vec<U> = c.tiles.iter().filter_map(&mut f).collect();
                        Column {
                            share: c.share,
                            // Without one, the others share the room anew.
                            heights: if tiles.len() == c.tiles.len() {
                                c.heights.clone()
                            } else {
                                vec![]
                            },
                            tiles,
                        }
                    })
                    .filter(|c| !c.tiles.is_empty())
                    .collect();
                (!kept.is_empty()).then_some(Arrangement::Columns(kept))
            }
        }
    }
}

/// Whether two arrangements are the same: the same tiles in the same places,
/// their shares within `tolerance`.
pub fn alike<T: PartialEq>(a: &Arrangement<T>, b: &Arrangement<T>, tolerance: f32) -> bool {
    let close = |x: f32, y: f32| (x - y).abs() <= tolerance;
    match (a, b) {
        (Arrangement::Tree(a), Arrangement::Tree(b)) => alike_splits(a, b, tolerance),
        (
            Arrangement::Master {
                side,
                share,
                masters,
                stack,
            },
            Arrangement::Master {
                side: side_b,
                share: share_b,
                masters: masters_b,
                stack: stack_b,
            },
        ) => {
            masters == masters_b
                && stack == stack_b
                // With nothing beside them, masters are on no side.
                && (stack.is_empty() || side == side_b && close(*share, *share_b))
        }
        (Arrangement::Columns(a), Arrangement::Columns(b)) => {
            a.len() == b.len()
                && a.iter().zip(b).all(|(a, b)| {
                    let told = !a.heights.is_empty() && !b.heights.is_empty();
                    let mut heights = a.heights.iter().zip(&b.heights);
                    a.tiles == b.tiles
                        && close(a.share, b.share)
                        && (!told || heights.all(|(a, b)| close(*a, *b)))
                })
        }
        _ => false,
    }
}

fn alike_splits<T: PartialEq>(a: &Split<T>, b: &Split<T>, tolerance: f32) -> bool {
    match (a, b) {
        (Split::Tile(x), Split::Tile(y)) => x == y,
        (
            Split::Pair {
                axis: ax,
                ratio: ra,
                a: a1,
                b: b1,
            },
            Split::Pair {
                axis: bx,
                ratio: rb,
                a: a2,
                b: b2,
            },
        ) => {
            ax == bx
                && (ra - rb).abs() <= tolerance
                && alike_splits(a1, a2, tolerance)
                && alike_splits(b1, b2, tolerance)
        }
        _ => false,
    }
}

// ── Actions ────────────────────────────────────────────────────────────────

/// One thing to ask for. Windows are named by the address the compositor
/// reported, workspaces by [`selector`](crate::workspace::WorkspaceRef::selector).
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Start `command`, with the window it maps placed as it maps: on
    /// `workspace`, without taking focus, floating at a geometry if given.
    Launch {
        command: String,
        workspace: String,
        float: Option<Float>,
        pinned: bool,
        /// A mark for the window to carry, so that it is known when it comes.
        mark: Option<String>,
    },
    /// Take a mark given at launch off again.
    Unmark {
        window: String,
        mark: String,
    },
    /// Move a window to a workspace without following it there.
    SendToWorkspace {
        window: String,
        workspace: String,
    },
    Float {
        window: String,
    },
    /// The opposite of [`Float`](Self::Float).
    Tile {
        window: String,
    },
    Resize {
        window: String,
        size: [i32; 2],
    },
    MoveTo {
        window: String,
        at: [i32; 2],
    },
    Pin {
        window: String,
    },
    Fullscreen {
        window: String,
        /// Maximized — gaps and bar kept — rather than real fullscreen.
        maximized: bool,
    },
    /// Ask a window to close, as its close button would.
    Close {
        window: String,
    },
    WorkspaceToMonitor {
        workspace: String,
        monitor: String,
    },
    FocusMonitor(String),
    FocusWorkspace(String),
    FocusWindow(String),
    /// Put windows that are open into one group of tabs, in this order, and
    /// bring one of them to the front.
    Group {
        tabs: Vec<String>,
        shown: usize,
    },
    /// Tile a workspace's windows this way, all in one go. A group is named
    /// by any one of its windows.
    Arrange {
        workspace: String,
        windows: Arrangement<String>,
        /// Take the slower way, which always works but moves the focus along
        /// (and back) while it does.
        carefully: bool,
    },
}

/// An action reads as the call it becomes on this desktop. That is also the
/// `call` field of `--dry-run --json`.
impl std::fmt::Display for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&current().spell(self))
    }
}

impl Serialize for Action {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}
