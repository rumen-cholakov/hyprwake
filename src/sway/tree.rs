//! Sway's tree of containers, and what it says about windows and tiling.

use crate::compositor::{Arrangement, Split, Window};
use crate::layout::{Tiling, Told};
use crate::session::Axis;
use crate::workspace::WorkspaceRef;
use serde::Deserialize;

/// The kind of layout recorded for a sway workspace.
pub const KIND: &str = "tree";

/// Where hidden scratchpad windows are.
const SCRATCHPAD: &str = "__i3_scratch";

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Node {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub name: Option<String>,
    #[serde(default)]
    pub layout: String,
    #[serde(default)]
    pub rect: Rect,
    /// Children by when they last had the focus, the latest first.
    #[serde(default)]
    pub focus: Vec<i64>,
    #[serde(default)]
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub floating_nodes: Vec<Node>,
    #[serde(default)]
    pub focused: bool,
    pub num: Option<i32>,
    // Windows only.
    pub pid: Option<i32>,
    pub app_id: Option<String>,
    pub window_properties: Option<X11>,
    #[serde(default)]
    pub marks: Vec<String>,
    #[serde(default)]
    pub sticky: bool,
    #[serde(default)]
    pub fullscreen_mode: u8,
    pub scratchpad_state: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct X11 {
    #[serde(default)]
    pub class: Option<String>,
}

impl Node {
    pub fn is_window(&self) -> bool {
        self.pid.is_some() && self.nodes.is_empty()
    }

    fn is_workspace(&self) -> bool {
        self.kind == "workspace"
    }

    /// Whether it shows one child at a time. Stacked is tabbed with the tabs
    /// on top of each other.
    fn is_tabbed(&self) -> bool {
        self.layout == "tabbed" || self.layout == "stacked"
    }

    /// The windows it shows one at a time, if that is all there is in it.
    pub fn tabs(&self) -> Option<Vec<&Node>> {
        (self.is_tabbed() && self.nodes.len() > 1 && self.nodes.iter().all(Node::is_window))
            .then(|| self.nodes.iter().collect())
    }

    pub fn workspace(&self) -> WorkspaceRef {
        let name = self.name.as_deref().unwrap_or_default();
        if name == SCRATCHPAD {
            return WorkspaceRef::new(-99, "special");
        }
        WorkspaceRef::new(self.num.filter(|n| *n >= 0).unwrap_or(0), name)
    }

    pub fn workspaces(&self) -> Vec<&Node> {
        self.nodes
            .iter()
            .flat_map(|output| &output.nodes)
            .filter(|n| n.is_workspace())
            .collect()
    }

    /// The path from here down to a node, both included.
    pub fn path(&self, wanted: &dyn Fn(&Node) -> bool) -> Option<Vec<&Node>> {
        if wanted(self) {
            return Some(vec![self]);
        }
        let mut below = self.nodes.iter().chain(&self.floating_nodes);
        let mut path = below.find_map(|n| n.path(wanted))?;
        path.insert(0, self);
        Some(path)
    }

    pub fn path_to(&self, address: &str) -> Option<Vec<&Node>> {
        self.path(&|n| n.is_window() && n.id.to_string() == address)
    }

    /// Every window below, the most recently focused first.
    fn by_focus<'a>(&'a self, out: &mut Vec<&'a Node>) {
        if self.is_window() {
            return out.push(self);
        }
        let children = || self.nodes.iter().chain(&self.floating_nodes);
        for id in &self.focus {
            if let Some(child) = children().find(|c| c.id == *id) {
                child.by_focus(out);
            }
        }
        for child in children().filter(|c| !self.focus.contains(&c.id)) {
            child.by_focus(out);
        }
    }
}

/// Every window there is, in the terms of [`Window`].
pub fn windows(root: &Node) -> Vec<Window> {
    let mut by_focus = Vec::new();
    root.by_focus(&mut by_focus);
    let order: Vec<i64> = by_focus.iter().map(|n| n.id).collect();
    let mut out = Vec::new();
    for output in &root.nodes {
        for ws in output.nodes.iter().filter(|n| n.is_workspace()) {
            let place = Place {
                monitor: output.id as i32,
                workspace: ws.workspace(),
                floating: false,
                tabs: &[],
                front: None,
            };
            collect(ws, &place, &order, &mut out);
        }
    }
    out
}

struct Place<'a> {
    monitor: i32,
    workspace: WorkspaceRef,
    floating: bool,
    tabs: &'a [String],
    /// Which tab is in front.
    front: Option<i64>,
}

fn collect(node: &Node, place: &Place<'_>, order: &[i64], out: &mut Vec<Window>) {
    if node.is_window() {
        return out.push(window(node, place, order));
    }
    let tabs: Vec<String> = node
        .tabs()
        .map(|tabs| tabs.iter().map(|n| n.id.to_string()).collect())
        .unwrap_or_default();
    for (children, floating) in [(&node.nodes, place.floating), (&node.floating_nodes, true)] {
        let here = Place {
            workspace: place.workspace.clone(),
            floating,
            tabs: if floating == place.floating {
                &tabs
            } else {
                &[]
            },
            front: node.focus.first().copied(),
            ..*place
        };
        for child in children {
            collect(child, &here, order, out);
        }
    }
}

fn window(node: &Node, place: &Place<'_>, order: &[i64]) -> Window {
    let class = node
        .app_id
        .clone()
        .or_else(|| node.window_properties.as_ref()?.class.clone())
        .unwrap_or_default();
    let title = node.name.clone().unwrap_or_default();
    // A scratchpad window that is out on a workspace is there for a moment.
    let stashed = node.scratchpad_state.as_deref().unwrap_or("none") != "none";
    let Rect {
        x,
        y,
        width,
        height,
    } = node.rect;
    Window {
        address: node.id.to_string(),
        initial_class: class.clone(),
        class,
        initial_title: title.clone(),
        title,
        workspace: if stashed {
            WorkspaceRef::new(-99, "special")
        } else {
            place.workspace.clone()
        },
        monitor: place.monitor,
        at: [x, y],
        size: [width, height],
        floating: place.floating,
        pinned: node.sticky,
        fullscreen: if node.fullscreen_mode > 0 { 2 } else { 0 },
        focus_history_id: order
            .iter()
            .position(|id| *id == node.id)
            .map_or(-1, |at| at as i32),
        pid: node.pid.unwrap_or(0),
        mapped: true,
        visible: place.tabs.is_empty() || place.front == Some(node.id),
        grouped: place.tabs.to_vec(),
        tags: node.marks.clone(),
    }
}

pub fn tiling(root: &Node) -> Tiling {
    let told = root.workspaces().into_iter().map(|ws| {
        let (windows, notes) = match split(ws) {
            Ok(windows) => (windows.map(Arrangement::Tree), vec![]),
            Err(why) => (None, vec![why.to_string()]),
        };
        Told {
            workspace: ws.workspace().selector(),
            windows,
            notes,
        }
    });
    Tiling::Told {
        kind: KIND,
        workspaces: told.collect(),
    }
}

/// The tiles below a container. `None` when there are none.
fn split(node: &Node) -> Result<Option<Split<String>>, &'static str> {
    if node.is_window() {
        return Ok(Some(Split::Tile(node.id.to_string())));
    }
    if node.is_tabbed() && !node.nodes.iter().all(Node::is_window) {
        return Err("tabs that hold more than one window each");
    }
    if node.is_tabbed() {
        return Ok(node.nodes.first().map(|n| Split::Tile(n.id.to_string())));
    }
    let axis = axis(node);
    let mut row = Vec::new();
    boxes(node, axis, &mut row)?;
    let mut out: Option<(Split<String>, i32)> = None;
    for (tile, length) in row.into_iter().rev() {
        out = Some(match out {
            None => (tile, length),
            Some((rest, after)) => (
                Split::Pair {
                    axis,
                    ratio: length as f32 / (length + after).max(1) as f32,
                    a: Box::new(tile),
                    b: Box::new(rest),
                },
                length + after,
            ),
        });
    }
    Ok(out.map(|(tree, _)| tree))
}

/// What is side by side in a container, with how much of it each takes. A
/// row within a row looks like one row, and is taken for one.
fn boxes(
    node: &Node,
    along: Axis,
    out: &mut Vec<(Split<String>, i32)>,
) -> Result<(), &'static str> {
    for (child, length) in node.nodes.iter().zip(lengths(node, along)) {
        if !child.is_window() && !child.is_tabbed() && axis(child) == along {
            boxes(child, along, out)?;
        } else if let Some(tile) = split(child)? {
            out.push((tile, length));
        }
    }
    Ok(())
}

fn axis(node: &Node) -> Axis {
    if node.layout == "splitv" {
        Axis::Vertical
    } else {
        Axis::Horizontal
    }
}

/// How much of a container each of its children takes along `axis`, in
/// pixels.
pub fn lengths(node: &Node, axis: Axis) -> Vec<i32> {
    let of = |r: &Rect| match axis {
        Axis::Horizontal => r.width,
        Axis::Vertical => r.height,
    };
    let mut out: Vec<i32> = node.nodes.iter().map(|n| of(&n.rect)).collect();
    // A fullscreen window reports the screen. Its place is what the others
    // leave.
    if let Some(at) = node.nodes.iter().position(|n| n.fullscreen_mode > 0) {
        let whole = of(&node.rect);
        let others: i32 = out.iter().sum::<i32>() - out[at];
        out[at] = (whole - others).max(whole / 20);
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::session::Axis;

    /// `GET_TREE` of sway 1.12 with two headless outputs: `e`, and a tabbed
    /// container of `b`, `c` (in front) and `d` on workspace 3, a floating
    /// window on 4, one in the scratchpad, and `one` focused on 1.
    pub fn recorded() -> Node {
        serde_json::from_str(include_str!("../../tests/fixtures/sway-tree.json")).unwrap()
    }

    fn named<'a>(all: &'a [Window], class: &str) -> &'a Window {
        all.iter().find(|w| w.class == class).unwrap()
    }

    #[test]
    fn windows_are_where_the_tree_has_them() {
        let all = windows(&recorded());
        assert_eq!(all.len(), 8);
        let one = named(&all, "one");
        assert_eq!((one.focus_history_id, one.workspace.id), (0, 1));
        let f = named(&all, "f");
        assert!(f.floating && f.workspace.id == 4);
        assert_eq!((f.at, f.size), ([100, 80], [700, 499]));
        assert_eq!(f.tags, ["hw-3"]);
        let a = named(&all, "a");
        assert_eq!(a.workspace.selector(), "special:special");
        assert!(a.floating && a.grouped.is_empty());
        let tabs: Vec<&Window> = ["b", "c", "d"].map(|c| named(&all, c)).to_vec();
        let addresses: Vec<String> = tabs.iter().map(|w| w.address.clone()).collect();
        assert!(tabs.iter().all(|w| w.grouped == addresses && !w.floating));
        assert_eq!([false, true, false], [0, 1, 2].map(|i| tabs[i].visible));
        assert_eq!(
            tabs.iter().map(|w| w.focus_history_id).min(),
            Some(tabs[1].focus_history_id),
            "the tab in front had the focus last"
        );
    }

    #[test]
    fn a_workspace_is_read_with_a_group_as_one_tile() {
        let root = recorded();
        let all = windows(&root);
        let Tiling::Told { workspaces, .. } = tiling(&root) else {
            panic!()
        };
        let three = workspaces.iter().find(|w| w.workspace == "3").unwrap();
        let Some(Arrangement::Tree(Split::Pair { axis, ratio, a, b })) = &three.windows else {
            panic!("{three:?}")
        };
        assert_eq!(*axis, Axis::Horizontal);
        assert!((ratio - 359.0 / (359.0 + 897.0)).abs() < 0.001, "{ratio}");
        assert_eq!(**a, Split::Tile(named(&all, "e").address.clone()));
        assert_eq!(**b, Split::Tile(named(&all, "b").address.clone()));
    }

    fn node(json: serde_json::Value) -> Node {
        serde_json::from_value(json).unwrap()
    }

    fn leaf(id: i64, width: i32) -> serde_json::Value {
        serde_json::json!({"id": id, "type": "con", "name": "t", "pid": 1, "app_id": "x",
            "rect": {"x": 0, "y": 0, "width": width, "height": 100}})
    }

    #[test]
    fn three_in_a_row_are_pairs_within_pairs() {
        let mut middle = leaf(2, 1280);
        middle["fullscreen_mode"] = 1.into();
        let row = node(serde_json::json!({
            "id": 9, "type": "workspace", "name": "1", "num": 1, "layout": "splith",
            "rect": {"x": 0, "y": 0, "width": 1000, "height": 100},
            "nodes": [leaf(1, 200), middle, leaf(3, 500)],
        }));
        let Some(Split::Pair { ratio, b, .. }) = split(&row).unwrap() else {
            panic!()
        };
        assert_eq!(ratio, 0.2);
        let Split::Pair { ratio, .. } = *b else {
            panic!()
        };
        assert_eq!(ratio, 0.375, "the fullscreen one has what is left");
    }

    #[test]
    fn tabs_of_several_windows_are_not_a_tree() {
        let ws = node(serde_json::json!({
            "id": 9, "type": "workspace", "name": "1", "num": 1, "layout": "tabbed",
            "nodes": [leaf(1, 200),
                {"id": 5, "type": "con", "name": null, "layout": "splitv", "nodes": [leaf(2, 9)]}],
        }));
        assert!(split(&ws).is_err());
        assert!(ws.tabs().is_none());
    }
}
