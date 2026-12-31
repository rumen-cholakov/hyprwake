//! Tiling a workspace's windows from inside Hyprland.
//!
//! Hyprland has no call that takes a layout, but it runs Lua, and everything
//! that decides where a window opens is a setting. So each arrangement
//! becomes one script (`arrange.lua` plus the steps written here): take the
//! windows out of the tiling and let them back in one by one, each with the
//! settings its place needs. Measured on 0.56.2, five windows take 6 ms, and
//! as it is one request nothing is drawn and no key is read in between.
//!
//! On a workspace that is not in front, a window goes in without anything
//! being focused:
//!
//! - **dwindle** splits the box of the *oldest* window there. That reaches
//!   every tree in which no split has two splits for children, by keeping the
//!   innermost window and letting the others in from the outside inward.
//! - **master** makes each new window the master from the third on, so the
//!   stack goes in first and the master last.
//! - **scrolling** adds a column at the end.
//!
//! Anything else (two splits side by side, two masters, a column of several
//! windows, the workspace in front) is done by focusing the window to open
//! beside. The focus comes back before the script ends, so it is never seen,
//! but Hyprland's focus history remembers it: hence only where needed.

use crate::compositor::{Arrangement, Column, Direction, Split};
use crate::lua::lua_str;
use crate::session::Axis;

const LIBRARY: &str = include_str!("arrange.lua");

/// Put the settings back after a script that was cut short before it could.
pub const RECOVER: &str = "if hyprwake_kept then hl.config(hyprwake_kept) hyprwake_kept = nil end";

fn script(body: &str) -> String {
    // Comments and indentation are for readers of the file.
    let library: Vec<&str> = LIBRARY
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("--"))
        .collect();
    format!("{}\n{body}", library.join("\n"))
}

pub fn group(tabs: &[String], shown: usize) -> String {
    let tabs: Vec<String> = tabs.iter().map(|t| lua_str(t)).collect();
    script(&format!("group({{ {} }}, {})", tabs.join(", "), shown + 1))
}

/// The script that tiles `workspace` this way.
pub fn workspace(workspace: &str, windows: &Arrangement<String>, carefully: bool) -> String {
    let name = lua_str(workspace.strip_prefix("name:").unwrap_or(workspace));
    let careful = careful(windows).join("\n");
    let body = match quiet(windows).filter(|_| !carefully) {
        None => format!("arrange(function() aside(function()\n{careful}\nend) end)"),
        Some(quiet) => format!(
            "arrange(function()\nif in_front({name}) then aside(function()\n{careful}\nend) else\n\
             {}\nend end)",
            quiet.join("\n")
        ),
    };
    script(&body)
}

// ── without touching the focus ──

fn quiet(windows: &Arrangement<String>) -> Option<Vec<String>> {
    match windows {
        Arrangement::Tree(tree) => quiet_tree(tree),
        Arrangement::Master {
            share,
            masters,
            stack,
            ..
        } => (masters.len() == 1).then(|| {
            let order = master_order(masters, stack);
            let mut out = untile(&order);
            out.push(master_settings(*share));
            out.extend(order.iter().map(|w| tile(w)));
            out
        }),
        Arrangement::Columns(columns) => columns.iter().all(|c| c.tiles.len() == 1).then(|| {
            let mut out = untile(&windows.tiles());
            for column in columns {
                out.push(width(column));
                out.push(tile(&column.tiles[0]));
            }
            out
        }),
    }
}

/// Keep the innermost window, and let the rest in from the outermost split
/// inward: each takes its side of what the innermost one has left.
fn quiet_tree(tree: &Split<String>) -> Option<Vec<String>> {
    let mut steps = Vec::new();
    // It has the first box there is, so it is the one that gets split.
    let innermost = innermost(tree)?;
    let mut at = tree;
    while let Split::Pair { axis, ratio, a, b } = at {
        let (new, new_first, rest) = outside(a, b)?;
        steps.push(split(Beside::Oldest(innermost), new_first, *axis, *ratio));
        steps.push(tile(new));
        at = rest;
    }
    let others: Vec<&String> = tree
        .tiles()
        .into_iter()
        .filter(|w| *w != innermost)
        .collect();
    let mut out = untile(&others);
    out.push(tile(innermost));
    out.extend(steps);
    Some(out)
}

/// Of two sides of a split, the one that is a single window, whether it is
/// the first, and the other side.
fn outside<'a>(
    a: &'a Split<String>,
    b: &'a Split<String>,
) -> Option<(&'a String, bool, &'a Split<String>)> {
    match (a, b) {
        (_, Split::Tile(new)) => Some((new, false, a)),
        (Split::Tile(new), _) => Some((new, true, b)),
        _ => None,
    }
}

/// The window left when every split has given up its single one.
fn innermost(tree: &Split<String>) -> Option<&String> {
    match tree {
        Split::Tile(window) => Some(window),
        Split::Pair { a, b, .. } => innermost(outside(a, b)?.2),
    }
}

// ── by focusing the window to open beside ──

fn careful(windows: &Arrangement<String>) -> Vec<String> {
    match windows {
        Arrangement::Tree(tree) => {
            let first = tree.first();
            let others: Vec<&String> = tree.tiles().into_iter().filter(|w| *w != first).collect();
            let mut out = untile(&others);
            out.push(tile(first));
            careful_tree(tree, &mut out);
            out
        }
        Arrangement::Master {
            side,
            share,
            masters,
            stack,
        } => {
            let order = master_order(masters, stack);
            let mut out = untile(&order);
            out.push(master_settings(*share));
            for (n, window) in order.iter().enumerate() {
                // Beside the master of the moment, which is what makes the
                // new one the master in its place.
                match n {
                    0 => {}
                    1 | 2 => out.push(focus(order[0])),
                    n => out.push(focus(order[n - 1])),
                }
                out.push(tile(window));
            }
            // The last one in is a master already.
            for extra in &masters[..masters.len() - 1] {
                if stack.is_empty() && masters.len() == 2 {
                    break;
                }
                out.push(focus(extra));
                out.push(message("addmaster"));
            }
            out.push(focus(&masters[0]));
            out.push(message(match side {
                Direction::Left => "orientationleft",
                Direction::Right => "orientationright",
                Direction::Up => "orientationtop",
                Direction::Down => "orientationbottom",
            }));
            out
        }
        Arrangement::Columns(columns) => {
            let mut out = untile(&windows.tiles());
            let mut previous: Option<&String> = None;
            for column in columns {
                out.push(width(column));
                for (n, window) in column.tiles.iter().enumerate() {
                    out.extend(previous.map(|p| focus(p)));
                    out.push(tile(window));
                    if n > 0 {
                        out.push(focus(&column.tiles[0]));
                        out.push(message("consume"));
                    }
                    previous = Some(window);
                }
            }
            out
        }
    }
}

/// Each split while both its sides are still single windows, so that every
/// split in the tree can be reached.
fn careful_tree(tree: &Split<String>, out: &mut Vec<String>) {
    let Split::Pair { axis, ratio, a, b } = tree else {
        return;
    };
    out.push(split(Beside::Focused(a.first()), false, *axis, *ratio));
    out.push(tile(b.first()));
    careful_tree(a, out);
    careful_tree(b, out);
}

// ── steps ──

/// The order in which windows go into an empty master workspace. Up to the
/// second, the first one stays the master; from the third on, each new one
/// takes over.
fn master_order<'a>(masters: &'a [String], stack: &'a [String]) -> Vec<&'a String> {
    if masters.len() + stack.len() < 3 {
        masters.iter().chain(stack).collect()
    } else {
        stack.iter().chain(masters).collect()
    }
}

fn master_settings(share: f32) -> String {
    format!(
        "hl.config({{ master = {{ new_status = \"slave\", new_on_top = false, \
         new_on_active = \"none\", mfact = {:.4} }} }})",
        share.clamp(0.05, 0.95)
    )
}

fn width(column: &Column<String>) -> String {
    format!(
        "hl.config({{ scrolling = {{ column_width = {:.4} }} }})",
        column.share.clamp(0.1, 1.0)
    )
}

/// The window whose box the next one splits.
enum Beside<'a> {
    /// This one, by giving it the focus.
    Focused(&'a String),
    /// The one that has been there longest, which is this one.
    Oldest(&'a String),
}

fn split(beside: Beside<'_>, new_first: bool, axis: Axis, ratio: f32) -> String {
    let (focused, oldest) = match beside {
        Beside::Focused(w) => (lua_str(w), "nil".to_string()),
        Beside::Oldest(w) => ("nil".to_string(), lua_str(w)),
    };
    format!(
        "split({focused}, {new_first}, {}, {:.4}, {oldest})",
        axis == Axis::Horizontal,
        ratio.clamp(0.05, 0.95)
    )
}

fn untile(windows: &[&String]) -> Vec<String> {
    windows
        .iter()
        .map(|w| format!("untile({})", lua_str(w)))
        .collect()
}

fn tile(window: &str) -> String {
    format!("tile({})", lua_str(window))
}

fn focus(window: &str) -> String {
    format!("focus({})", lua_str(window))
}

fn message(text: &str) -> String {
    format!("message({})", lua_str(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(w: &str) -> Split<String> {
        Split::Tile(w.into())
    }

    fn pair(axis: Axis, ratio: f32, a: Split<String>, b: Split<String>) -> Split<String> {
        Split::Pair {
            axis,
            ratio,
            a: Box::new(a),
            b: Box::new(b),
        }
    }

    use Axis::{Horizontal as H, Vertical as V};

    #[test]
    fn a_spiral_is_built_from_the_outside_in_without_focus() {
        // a | (b / (c | d))
        let tree = pair(
            H,
            0.3,
            t("a"),
            pair(V, 0.6, t("b"), pair(H, 0.5, t("c"), t("d"))),
        );
        assert_eq!(
            quiet_tree(&tree).unwrap(),
            [
                "untile('a')",
                "untile('b')",
                "untile('d')",
                "tile('c')",
                "split(nil, true, true, 0.3000, 'c')",
                "tile('a')",
                "split(nil, true, false, 0.6000, 'c')",
                "tile('b')",
                "split(nil, false, true, 0.5000, 'c')",
                "tile('d')",
            ]
        );
    }

    #[test]
    fn four_quarters_need_the_focus() {
        let tree = Arrangement::Tree(pair(
            H,
            0.6,
            pair(V, 0.3, t("a"), t("c")),
            pair(V, 0.7, t("b"), t("d")),
        ));
        assert_eq!(quiet(&tree), None);
        assert_eq!(
            careful(&tree)[3..],
            [
                "tile('a')",
                "split('a', false, true, 0.6000, nil)",
                "tile('b')",
                "split('a', false, false, 0.3000, nil)",
                "tile('c')",
                "split('b', false, false, 0.7000, nil)",
                "tile('d')",
            ]
        );
        assert!(!workspace("3", &tree, false).contains("if in_front('3')"));
    }

    fn master(masters: &[&str], stack: &[&str]) -> Arrangement<String> {
        let owned = |w: &[&str]| w.iter().map(|w| w.to_string()).collect();
        Arrangement::Master {
            side: Direction::Left,
            share: 0.65,
            masters: owned(masters),
            stack: owned(stack),
        }
    }

    #[test]
    fn the_master_goes_in_last() {
        let steps = quiet(&master(&["m"], &["x", "y"])).unwrap();
        assert_eq!(steps[4..], ["tile('x')", "tile('y')", "tile('m')"]);
        let steps = quiet(&master(&["m"], &["x"])).unwrap();
        assert_eq!(
            steps[3..],
            ["tile('m')", "tile('x')"],
            "but one of two first"
        );
        assert_eq!(quiet(&master(&["m", "n"], &["x"])), None);
    }

    #[test]
    fn a_second_master_is_promoted() {
        let steps = careful(&master(&["m", "n"], &["x"]));
        let at = |s: &str| steps.iter().position(|x| x == s).unwrap();
        assert!(at("tile('n')") < at("message('addmaster')"));
        assert_eq!(steps[at("message('addmaster')") - 1], "focus('m')");
        assert_eq!(steps.last().unwrap(), "message('orientationleft')");
    }

    #[test]
    fn columns_of_several_windows_are_put_together() {
        let column = |share, tiles: &[&str]| Column {
            share,
            heights: vec![],
            tiles: tiles.iter().map(|w| w.to_string()).collect(),
        };
        let single = Arrangement::Columns(vec![column(0.3, &["a"]), column(0.7, &["b"])]);
        assert!(quiet(&single).is_some());
        let stacked = Arrangement::Columns(vec![column(0.3, &["a", "b"]), column(0.7, &["c"])]);
        assert_eq!(quiet(&stacked), None);
        assert_eq!(
            careful(&stacked)[3..],
            [
                "hl.config({ scrolling = { column_width = 0.3000 } })",
                "tile('a')",
                "focus('a')",
                "tile('b')",
                "focus('a')",
                "message('consume')",
                "hl.config({ scrolling = { column_width = 0.7000 } })",
                "focus('b')",
                "tile('c')",
            ]
        );
    }

    #[test]
    fn a_script_carries_no_comments_and_names_the_workspace() {
        let one = workspace("name:mail", &Arrangement::Tree(t("0xa")), false);
        assert!(!one.contains("--"), "{one}");
        assert!(one.contains("if in_front('mail') then"), "{one}");
        assert!(!workspace("3", &Arrangement::Tree(t("0xa")), true).contains("if in_front('3')"));
    }
}
