//! What hyprwake asks of a compositor, in terms no one compositor owns.
//!
//! The planner and the executor decide in these terms; how an [`Action`] is
//! spelled for Hyprland is `hyprctl.rs`'s business alone. That is what lets a
//! second backend be added without touching either (docs/ROADMAP.md, "Keep
//! the core compositor-neutral").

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

impl Direction {
    pub const ALL: [Direction; 4] = [
        Direction::Left,
        Direction::Right,
        Direction::Up,
        Direction::Down,
    ];
}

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
    /// A message to the active tiling layout.
    Layout(String),
    /// Make a window a tabbed group of one, or take a group apart.
    ToggleGroup {
        window: String,
    },
    /// Put a window into the group next to it on one side.
    JoinGroup {
        window: String,
        side: Direction,
    },
}
