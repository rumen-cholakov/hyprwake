//! What hyprwake asks of a compositor, in terms no one compositor owns.
//!
//! The planner and the executor decide in these terms; how an [`Action`] is
//! spelled for Hyprland is `hyprctl.rs`'s business alone. That is what lets a
//! second backend be added without touching either (docs/ROADMAP.md, "Keep
//! the core compositor-neutral").

use crate::session::Axis;
use serde::Serialize;

/// A position and size, in layout pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Geometry {
    pub at: [i32; 2],
    pub size: [i32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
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
                    .map(|c| Column {
                        share: c.share,
                        tiles: c.tiles.iter().filter_map(&mut f).collect(),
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
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| a.tiles == b.tiles && close(a.share, b.share))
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
        float: Option<Geometry>,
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
