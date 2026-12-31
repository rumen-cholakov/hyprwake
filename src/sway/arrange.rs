//! Tiling a workspace's windows in sway.
//!
//! A new container is made by splitting a window, and `move container to
//! mark` puts another one right after it. So a tree is built from the first
//! window of every branch, which stands for the branch until the rest of it
//! is let in. All of that is one message, carried out before anything is
//! drawn. Sizes follow, from the outside inward, once there is something to
//! size.

use super::tree::{lengths, Node};
use super::{address, back, quote};
use crate::compositor::{Arrangement, Split};
use crate::session::Axis;

/// Where windows wait while the others are put in place.
const ASIDE: &str = "hyprwake-aside";

/// A row of boxes side by side or on top of each other, or one window.
/// Splits within splits along the same axis are one row in sway.
#[derive(Debug, PartialEq)]
enum Row {
    One(i64),
    Many {
        axis: Axis,
        /// Each with the part of the row it takes.
        boxes: Vec<(Row, f32)>,
    },
}

impl Row {
    fn first(&self) -> i64 {
        match self {
            Row::One(id) => *id,
            Row::Many { boxes, .. } => boxes[0].0.first(),
        }
    }
}

fn row(split: &Split<i64>) -> Row {
    let Split::Pair { axis, ratio, a, b } = split else {
        return Row::One(*split.first());
    };
    let mut boxes = Vec::new();
    for (side, share) in [(a, *ratio), (b, 1.0 - *ratio)] {
        match row(side) {
            Row::Many {
                axis: inner,
                boxes: within,
            } if inner == *axis => boxes.extend(within.into_iter().map(|(r, s)| (r, s * share))),
            other => boxes.push((other, share)),
        }
    }
    Row::Many { axis: *axis, boxes }
}

fn mark(id: i64) -> String {
    quote(&format!("hyprwake-at-{id}"))
}

/// The commands that build a row around the one window of it that is already
/// in place.
fn build(row: &Row, out: &mut Vec<String>) {
    let Row::Many { axis, boxes } = row else {
        return;
    };
    let first = row.first();
    let how = match axis {
        Axis::Horizontal => "splith",
        Axis::Vertical => "splitv",
    };
    out.push(format!("[con_id={first}] mark --add {}", mark(first)));
    out.push(format!("[con_id={first}] {how}"));
    // Each goes right after the first, so the last one goes first.
    for (other, _) in boxes[1..].iter().rev() {
        out.push(format!(
            "[con_id={}] move container to mark {}",
            other.first(),
            mark(first)
        ));
    }
    out.push(format!("[con_id={first}] unmark {}", mark(first)));
    for (inner, _) in boxes {
        build(inner, out);
    }
}

/// The tabs a window is one of, in order, and which of them is in front.
/// `None` when it is in none, or in the same ones as another tile.
fn tabs_of(path: &[&Node], others: &[&String]) -> Option<(Vec<i64>, i64)> {
    let [.., parent, own] = path else {
        return None;
    };
    let tabs = parent.tabs()?;
    let other = |t: &&Node| t.id != own.id && others.contains(&&address(t));
    if tabs.iter().any(other) {
        return None;
    }
    let front = parent.focus.first().copied().unwrap_or(own.id);
    Some((tabs.iter().map(|t| t.id).collect(), front))
}

/// The commands that gather tabs around the first of them, which is where
/// they belong.
fn gather(tabs: &[i64], front: i64) -> Vec<String> {
    let first = tabs[0];
    let mut out = vec![
        format!("[con_id={first}] mark --add {}", mark(first)),
        format!("[con_id={first}] splith"),
    ];
    for id in tabs[1..].iter().rev() {
        out.push(format!(
            "[con_id={id}] move container to mark {}",
            mark(first)
        ));
    }
    out.push(format!("[con_id={first}] layout tabbed"));
    out.push(format!("[con_id={first}] unmark {}", mark(first)));
    // The tab in front is the one that had the focus last.
    out.push(format!("[con_id={front}] focus"));
    out
}

/// The commands that give a workspace this shape, and how to size it.
pub struct Plan {
    row: Row,
    pub commands: String,
}

pub fn plan(root: &Node, windows: &Arrangement<String>) -> Result<Plan, String> {
    let Arrangement::Tree(tree) = windows else {
        return Err("sway has no such layout".into());
    };
    let tiles = tree.tiles();
    let mut groups = Vec::new();
    let found = windows.keep(|w| {
        let path = root.path_to(w)?;
        let group = tabs_of(&path, &tiles);
        let first = group.as_ref().map_or(path.last()?.id, |(tabs, _)| tabs[0]);
        groups.extend(group);
        Some(first)
    });
    let tree = match found {
        Some(Arrangement::Tree(found)) if found.tiles().len() == tiles.len() => found,
        _ => return Err("a window is gone".into()),
    };
    let row = row(&tree);
    let first = row.first();
    let single = tree.tiles().into_iter().copied();
    let mut out: Vec<String> = single
        .chain(
            groups
                .iter()
                .flat_map(|(tabs, _)| tabs[1..].iter().copied()),
        )
        .filter(|id| *id != first)
        .map(|id| {
            format!("[con_id={id}] move --no-auto-back-and-forth container to workspace {ASIDE}")
        })
        .collect();
    // Out of whatever containers it was in, without leaving the workspace,
    // which would be gone with its last window.
    out.push(format!("[con_id={first}] floating enable"));
    out.push(format!("[con_id={first}] floating disable"));
    build(&row, &mut out);
    // Only a window can have another one put beside it: next to a container
    // means inside it. So tabs are gathered once the tree stands.
    for (tabs, front) in &groups {
        out.extend(gather(tabs, *front));
    }
    out.extend(back(root));
    Ok(Plan {
        row,
        commands: out.join("; "),
    })
}

impl Plan {
    /// The commands that size the boxes `depth` levels in, or `None` when
    /// there are none that deep. What is inside a box scales with it, so the
    /// outer ones go first, and each level starts from what is there.
    pub fn sizes(&self, root: &Node, depth: usize) -> Option<Vec<String>> {
        let mut rows = vec![&self.row];
        for _ in 0..depth {
            rows = rows
                .into_iter()
                .flat_map(|r| match r {
                    Row::One(_) => vec![],
                    Row::Many { boxes, .. } => boxes.iter().map(|(r, _)| r).collect(),
                })
                .collect();
        }
        if rows.is_empty() {
            return None;
        }
        Some(rows.into_iter().flat_map(|r| size(r, root)).collect())
    }
}

fn size(row: &Row, root: &Node) -> Vec<String> {
    let Row::Many { axis, boxes } = row else {
        return vec![];
    };
    // The container whose children are the boxes.
    let path = root.path(&|n| n.id == row.first()).unwrap_or_default();
    let is_row = |n: &&&Node| {
        n.nodes.len() == boxes.len()
            && boxes.iter().zip(&n.nodes).all(|((b, _), child)| {
                let first = b.first();
                child.path(&|n| n.id == first).is_some()
            })
    };
    let Some(container) = path.iter().find(is_row) else {
        return vec![];
    };
    let now = lengths(container, *axis);
    let whole: i32 = now.iter().sum();
    let (grow, shrink) = match axis {
        Axis::Horizontal => ("grow right", "shrink right"),
        Axis::Vertical => ("grow down", "shrink down"),
    };
    // Moving the far edge of each box in turn, all but the last, whose far
    // edge is the container's own. Each has already moved by what the boxes
    // before it were short of.
    let mut moved = 0.0;
    let mut out = Vec::new();
    let inner = boxes.len() - 1;
    for (((_, share), now), child) in boxes.iter().zip(&now).zip(&container.nodes).take(inner) {
        moved += share * whole as f32 - *now as f32;
        let px = moved.round() as i32;
        if px != 0 {
            out.push(format!(
                "[con_id={}] resize {} {} px",
                child.id,
                if px > 0 { grow } else { shrink },
                px.abs()
            ));
        }
    }
    out
}

/// Put windows into one container of tabs.
pub fn group(root: &Node, tabs: &[String], shown: usize) -> Result<String, String> {
    let ids: Vec<i64> = tabs
        .iter()
        .map(|t| Some(root.path_to(t)?.last()?.id))
        .collect::<Option<_>>()
        .ok_or("a window is gone")?;
    let front = *ids.get(shown).or(ids.first()).ok_or("no windows")?;
    let mut out = gather(&ids, front);
    out.extend(back(root));
    Ok(out.join("; "))
}

#[cfg(test)]
mod tests {
    use super::super::tree::tests::recorded;
    use super::*;

    fn pair(axis: Axis, ratio: f32, a: Split<i64>, b: Split<i64>) -> Split<i64> {
        Split::Pair {
            axis,
            ratio,
            a: Box::new(a),
            b: Box::new(b),
        }
    }

    #[test]
    fn splits_along_one_axis_are_one_row() {
        use Axis::{Horizontal, Vertical};
        let t = Split::Tile;
        let tree = pair(
            Horizontal,
            0.2,
            t(1),
            pair(Horizontal, 0.375, pair(Vertical, 0.5, t(2), t(3)), t(4)),
        );
        let Row::Many { boxes, .. } = row(&tree) else {
            panic!()
        };
        let shares: Vec<f32> = boxes.iter().map(|(_, s)| (s * 100.0).round()).collect();
        assert_eq!(shares, [20.0, 30.0, 50.0]);
        let mut out = vec![];
        build(&row(&tree), &mut out);
        let moves: Vec<&String> = out.iter().filter(|c| c.contains("move")).collect();
        assert_eq!(
            moves,
            [
                "[con_id=4] move container to mark \"hyprwake-at-1\"",
                "[con_id=2] move container to mark \"hyprwake-at-1\"",
                "[con_id=3] move container to mark \"hyprwake-at-2\"",
            ]
        );
    }

    #[test]
    fn a_group_is_gathered_in_place_and_sizes_go_by_edges() {
        let root = recorded();
        let id = |class: &str| {
            let is = |n: &Node| n.app_id.as_deref() == Some(class);
            address(root.path(&is).unwrap().last().unwrap())
        };
        // e | [b c d], as they are but with e at 40%.
        let tree = Split::Pair {
            axis: Axis::Horizontal,
            ratio: 0.4,
            a: Box::new(Split::Tile(id("e"))),
            b: Box::new(Split::Tile(id("b"))),
        };
        let plan = plan(&root, &Arrangement::Tree(tree)).unwrap();
        let steps: Vec<&str> = plan.commands.split("; ").collect();
        let [b, c, d] = ["b", "c", "d"].map(id);
        for tab in [&b, &c, &d] {
            assert!(steps[..3]
                .iter()
                .any(|s| s.starts_with(&format!("[con_id={tab}] move"))));
        }
        assert_eq!(
            steps[steps.len() - 7..steps.len() - 1],
            [
                format!("[con_id={b}] splith"),
                format!("[con_id={d}] move container to mark \"hyprwake-at-{b}\""),
                format!("[con_id={c}] move container to mark \"hyprwake-at-{b}\""),
                format!("[con_id={b}] layout tabbed"),
                format!("[con_id={b}] unmark \"hyprwake-at-{b}\""),
                format!("[con_id={c}] focus"),
            ]
        );
        // 40% of 359 + 897 is 502.
        assert_eq!(
            plan.sizes(&root, 0).unwrap(),
            [format!("[con_id={}] resize grow right 143 px", id("e"))]
        );
        assert_eq!(plan.sizes(&root, 1), Some(vec![]));
        assert_eq!(plan.sizes(&root, 2), None);
    }
}
