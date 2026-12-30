//! Layout inference: the split tree a workspace was in, read back from where
//! its tiled windows sit, and the steps that rebuild it.
//!
//! Capture records each window's rectangle. A dwindle workspace is a binary
//! tree of splits, so the rectangles can be cut apart again: find a straight
//! line no window crosses, split the windows on either side of it, recurse.
//! Each cut gives a split's axis and ratio.
//!
//! Inference has to be able to say "I do not know", because a wrong tree
//! replayed looks worse than no tree at all. Every anomaly lowers a
//! confidence number instead of producing a guess: a gap that is not the
//! configured one, a hole no tiling would leave (a window smaller than its
//! tile, as a pseudotiled one is), a split the compositor would not keep.
//! Restore replays a tree only above a threshold, per workspace, and falls
//! back to launching in reading order otherwise.
//!
//! What the tree becomes when it is rebuilt is an
//! [`Arrangement`](crate::compositor::Arrangement), which every layout has
//! one kind of; how the compositor is brought to it is the backend's affair.

use crate::compositor::{Arrangement, Column, Direction, Split};
use crate::hyprctl::{HyprClient, HyprMonitor, HyprWorkspace, HyprctlClient};
use crate::session::{Axis, LayoutColumn, LayoutNode, Workspace};
use crate::workspace::WorkspaceRef;

/// A window's rectangle, in layout pixels: `at` and `size` as hyprctl reports
/// them, which exclude the border.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(at: [i32; 2], size: [i32; 2]) -> Self {
        Rect {
            x: at[0],
            y: at[1],
            w: size[0],
            h: size[1],
        }
    }

    fn start(&self, axis: Axis) -> i32 {
        match axis {
            Axis::Horizontal => self.x,
            Axis::Vertical => self.y,
        }
    }

    fn len(&self, axis: Axis) -> i32 {
        match axis {
            Axis::Horizontal => self.w,
            Axis::Vertical => self.h,
        }
    }

    fn end(&self, axis: Axis) -> i32 {
        self.start(axis) + self.len(axis)
    }

    fn bbox(rects: impl Iterator<Item = Rect>) -> Option<Rect> {
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        let mut any = false;
        for r in rects {
            any = true;
            x0 = x0.min(r.x);
            y0 = y0.min(r.y);
            x1 = x1.max(r.x + r.w);
            y1 = y1.max(r.y + r.h);
        }
        any.then(|| Rect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        })
    }

    /// Split at `at` along `axis`, the two halves sharing the line.
    fn cut(&self, axis: Axis, at: i32) -> (Rect, Rect) {
        match axis {
            Axis::Horizontal => (
                Rect {
                    w: at - self.x,
                    ..*self
                },
                Rect {
                    x: at,
                    w: self.x + self.w - at,
                    ..*self
                },
            ),
            Axis::Vertical => (
                Rect {
                    h: at - self.y,
                    ..*self
                },
                Rect {
                    y: at,
                    h: self.y + self.h - at,
                    ..*self
                },
            ),
        }
    }
}

fn other(axis: Axis) -> Axis {
    match axis {
        Axis::Horizontal => Axis::Vertical,
        Axis::Vertical => Axis::Horizontal,
    }
}

/// The compositor settings inference needs, read once per capture.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutOptions {
    /// `general:layout`: `dwindle`, `master`, or something not inferred.
    pub layout: String,
    /// Space between two tiled windows: an inner gap and a border on each.
    pub gap: i32,
    pub preserve_split: bool,
    /// `dwindle:split_width_multiplier`: a box splits side by side when its
    /// width exceeds its height times this.
    pub split_width_multiplier: f32,
    pub master_orientation: String,
    /// Which way a scrolling workspace runs.
    pub scrolling_direction: String,
    /// Space between the tiled windows and the edge of the usable screen:
    /// top, right, bottom, left.
    pub outer: [i32; 4],
    pub border: i32,
    /// What the tab bar takes off the top of a group.
    pub group_bar: i32,
    /// The layouts that are another than `layout`, by workspace selector.
    pub elsewhere: Vec<(String, String)>,
}

impl Default for LayoutOptions {
    /// Hyprland's own defaults.
    fn default() -> Self {
        LayoutOptions {
            layout: "dwindle".to_string(),
            gap: 2 * 5 + 2,
            preserve_split: false,
            split_width_multiplier: 1.0,
            master_orientation: "left".to_string(),
            scrolling_direction: "right".to_string(),
            outer: [20; 4],
            border: 1,
            group_bar: 21,
            elsewhere: vec![],
        }
    }
}

impl LayoutOptions {
    /// What the running compositor is configured with, defaults where a
    /// value cannot be read.
    pub fn read(hyprctl: &dyn HyprctlClient) -> Self {
        let d = LayoutOptions::default();
        let mut values = hyprctl
            .get_options(&[
                "general.gaps_in",
                "general.border_size",
                "general.layout",
                "dwindle.preserve_split",
                "dwindle.split_width_multiplier",
                "master.orientation",
                "scrolling.direction",
                "general.gaps_out",
                "group.groupbar.enabled",
                "group.groupbar.gaps_out",
                "group.groupbar.keep_upper_gap",
                "group.groupbar.indicator_height",
                "group.groupbar.indicator_gap",
                "group.groupbar.height",
                "group.groupbar.gradients",
                "group.groupbar.render_titles",
            ])
            .into_iter();
        let mut next = || values.next().flatten();
        let text = |v: Option<serde_json::Value>, default: String| {
            v.and_then(|v| v.get("str").and_then(|s| s.as_str()).map(String::from))
                .unwrap_or(default)
        };
        let flag = |v: Option<serde_json::Value>, default: bool| {
            v.as_ref().and_then(option_flag).unwrap_or(default)
        };
        // Struct fields are evaluated in the order written, which is the
        // order asked for above.
        let gaps_in = next().as_ref().and_then(option_number).unwrap_or(5.0);
        let border = next().as_ref().and_then(option_number).unwrap_or(1.0);
        let mut out = LayoutOptions {
            layout: text(next(), d.layout),
            gap: (2.0 * gaps_in + 2.0 * border).round() as i32,
            preserve_split: flag(next(), d.preserve_split),
            split_width_multiplier: next()
                .as_ref()
                .and_then(option_number)
                .map(|v| v as f32)
                .unwrap_or(d.split_width_multiplier),
            master_orientation: text(next(), d.master_orientation),
            scrolling_direction: text(next(), d.scrolling_direction),
            outer: next().as_ref().and_then(option_sides).unwrap_or(d.outer),
            border: border.round() as i32,
            group_bar: 0,
            elsewhere: vec![],
        };
        if flag(next(), true) {
            let mut number = |default: f64| {
                let v = next();
                v.as_ref().and_then(option_number).unwrap_or(default) as i32
            };
            let (gap, keeps_upper) = (number(2.0), number(1.0));
            let (line, line_gap, height) = (number(3.0), number(0.0), number(14.0));
            let written = number(0.0) + number(1.0) > 0;
            out.group_bar =
                gap * (1 + keeps_upper) + line + line_gap + if written { height } else { 0 };
        }
        out.elsewhere = hyprctl
            .get_workspaces()
            .into_iter()
            .filter(|w| !w.tiled_layout.is_empty() && w.tiled_layout != out.layout)
            .map(
                |HyprWorkspace {
                     id,
                     name,
                     tiled_layout,
                     ..
                 }| { (WorkspaceRef::new(id, name).selector(), tiled_layout) },
            )
            .collect();
        out
    }

    /// These settings as they apply on one workspace.
    pub fn on(&self, workspace: &WorkspaceRef) -> LayoutOptions {
        let mut out = self.clone();
        let selector = workspace.selector();
        if let Some((_, layout)) = self.elsewhere.iter().find(|(w, _)| *w == selector) {
            out.layout = layout.clone();
        }
        out
    }

    /// The layout kind recorded in a snapshot, or `None` for a layout that
    /// is not inferred (center-master, a plugin's).
    pub fn kind(&self) -> Option<String> {
        match self.layout.as_str() {
            "dwindle" => Some("dwindle".to_string()),
            "master" if MASTER_SIDES.contains(&self.master_orientation.as_str()) => {
                Some(format!("master-{}", self.master_orientation))
            }
            "scrolling" if self.scrolling_direction == "right" => Some("scrolling".to_string()),
            _ => None,
        }
    }

    /// Whether a workspace saved as `kind` is tiled the same way here. The
    /// side of a master is a detail that rebuilding takes care of.
    pub fn suits(&self, kind: &str) -> bool {
        let family = |k: &str| k.split('-').next().unwrap_or(k).to_string();
        self.kind().is_some_and(|k| family(&k) == family(kind))
    }

    /// The orientation dwindle gives a box of this shape when nothing
    /// overrides it.
    fn natural(&self, r: Rect) -> Axis {
        if r.w as f32 > r.h as f32 * self.split_width_multiplier {
            Axis::Horizontal
        } else {
            Axis::Vertical
        }
    }
}

/// A yes or no from a `getoption` reply, which older versions report as a
/// number.
pub fn option_flag(v: &serde_json::Value) -> Option<bool> {
    v.get("bool")
        .and_then(|b| b.as_bool())
        .or_else(|| v.get("int").and_then(|i| i.as_i64()).map(|i| i != 0))
}

/// A number from a `getoption` reply: `int`, `float`, or the first value of
/// a `css` quadruple such as `"5 5 5 5"`.
fn option_number(v: &serde_json::Value) -> Option<f64> {
    v.get("int")
        .and_then(|i| i.as_f64())
        .or_else(|| v.get("float").and_then(|f| f.as_f64()))
        .or_else(|| {
            v.get("css")
                .and_then(|c| c.as_str())
                .and_then(|c| c.split_whitespace().next())
                .and_then(|n| n.parse().ok())
        })
}

/// The four sides of a `css` value: top, right, bottom, left.
fn option_sides(v: &serde_json::Value) -> Option<[i32; 4]> {
    let Some(css) = v.get("css").and_then(|c| c.as_str()) else {
        return option_number(v).map(|n| [n.round() as i32; 4]);
    };
    let sides: Vec<i32> = css
        .split_whitespace()
        .filter_map(|n| n.parse::<f64>().ok())
        .map(|n| n.round() as i32)
        .collect();
    sides.try_into().ok()
}

const MASTER_SIDES: [&str; 4] = ["left", "right", "top", "bottom"];

/// Pixels of slack in every comparison: rounding in the compositor, and
/// windows that size themselves in character cells.
const SLACK: i32 = 4;

/// Below this a split is not one dwindle can make (`splitratio` is clamped
/// to 0.1–1.9, a first child of 5–95%).
const MIN_FRACTION: f32 = 0.05;

/// A tree read back from geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct Inferred {
    pub tree: LayoutNode,
    pub kind: String,
    /// 1.0 for a clean tiling; each anomaly multiplies it down.
    pub confidence: f32,
    /// What lowered the confidence, for the log and `--verbose`.
    pub notes: Vec<String>,
}

/// Infer the tree over one workspace's tiled windows: `(client index,
/// rectangle)` pairs, the index being the window's place in the snapshot.
///
/// `None` when the layout kind is not one inference understands, or when no
/// straight line separates the windows somewhere — an arrangement no split
/// tree produces.
pub fn infer(windows: &[(usize, Rect)], opts: &LayoutOptions) -> Option<Inferred> {
    let kind = opts.kind().filter(|k| k != "scrolling")?;
    let root = Rect::bbox(windows.iter().map(|(_, r)| *r))?;
    let mut notes = Vec::new();
    let (tree, confidence) = split(windows, root, opts, &mut notes)?;
    let Some(configured) = kind.strip_prefix("master-") else {
        return Some(Inferred {
            tree,
            kind,
            confidence,
            notes,
        });
    };
    // A workspace can have its masters on another side than the settings
    // say: a rule of its own, or a key pressed. The configured one is right
    // unless another fits better.
    let mut best: Option<Inferred> = None;
    for side in [configured].into_iter().chain(MASTER_SIDES) {
        let mut notes = notes.clone();
        let confidence = confidence * master_shape(&tree, side, &mut notes);
        if best.as_ref().is_none_or(|b| confidence > b.confidence) {
            best = Some(Inferred {
                tree: tree.clone(),
                kind: format!("master-{side}"),
                confidence,
                notes,
            });
        }
    }
    best
}

/// The columns of a scrolling workspace, from its tiled windows, on a screen
/// that offers `width` pixels. `None` where windows are not in columns.
pub fn infer_columns(
    windows: &[(usize, Rect)],
    width: i32,
    opts: &LayoutOptions,
) -> Option<Vec<LayoutColumn>> {
    let mut sorted = windows.to_vec();
    sorted.sort_by_key(|(i, r)| (r.x, r.y, *i));
    let mut columns: Vec<Vec<(usize, Rect)>> = Vec::new();
    for (i, r) in sorted {
        match columns.last_mut() {
            Some(c) if (c[0].1.x - r.x).abs() <= SLACK => c.push((i, r)),
            _ => columns.push(vec![(i, r)]),
        }
    }
    for pair in columns.windows(2) {
        if pair[0][0].1.end(Axis::Horizontal) > pair[1][0].1.x + SLACK {
            return None;
        }
    }
    let last = columns.len().checked_sub(1)?;
    let inner = opts.gap / 2 - opts.border;
    Some(
        columns
            .into_iter()
            .enumerate()
            .map(|(n, mut column)| {
                column.sort_by_key(|(_, r)| r.y);
                let neighbours = i32::from(n > 0) + i32::from(n < last);
                let box_width = column[0].1.w + 2 * opts.border + inner * neighbours;
                let share = box_width as f32 / width.max(1) as f32;
                LayoutColumn {
                    width: (share.clamp(0.1, 1.0) * 1000.0).round() / 1000.0,
                    clients: column.into_iter().map(|(i, _)| i).collect(),
                }
            })
            .collect(),
    )
}

/// How the tiled windows of one workspace share it, as far as it can be
/// told: what [`capture`](crate::capture) records.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    pub kind: Option<String>,
    pub tree: Option<LayoutNode>,
    pub columns: Vec<LayoutColumn>,
    pub confidence: f32,
    pub notes: Vec<String>,
}

/// Read a workspace from its windows, `(index, window)`, tiled ones and
/// others, on the monitor it is on.
pub fn read(
    workspace: &WorkspaceRef,
    windows: &[(usize, &HyprClient)],
    monitor: Option<&HyprMonitor>,
    opts: &LayoutOptions,
) -> Option<Reading> {
    let opts = opts.on(workspace);
    let area = monitor.map(|m| tiled_area(m, &opts));
    let tiles = tiles(windows, area, &opts);
    let (tiles, mut notes) = match tiles {
        Ok(tiles) if tiles.is_empty() => return None,
        Ok(tiles) => (tiles, vec![]),
        Err(why) => (vec![], vec![why]),
    };
    let mut out = Reading {
        kind: opts.kind(),
        ..Default::default()
    };
    if out.kind.as_deref() == Some("scrolling") {
        if let Some(columns) = area
            .filter(|_| !tiles.is_empty())
            .and_then(|a| infer_columns(&tiles, a.w + 2 * opts.border, &opts))
        {
            out.columns = columns;
            out.confidence = 1.0;
        }
    } else if let Some(inferred) = (!tiles.is_empty()).then(|| infer(&tiles, &opts)).flatten() {
        out.kind = Some(inferred.kind);
        out.tree = Some(inferred.tree);
        out.confidence = inferred.confidence;
        notes.extend(inferred.notes);
    }
    out.notes = notes;
    Some(out)
}

/// Where windows can be tiled on a monitor, as the rectangle a single one
/// would have.
fn tiled_area(m: &HyprMonitor, opts: &LayoutOptions) -> Rect {
    let turned = m.transform % 2 == 1;
    let (w, h) = if turned {
        (m.height, m.width)
    } else {
        (m.width, m.height)
    };
    let logical = |px: u32| (px as f32 / m.scale.max(0.1)).round() as i32;
    let [left, top, right, bottom] = m.reserved;
    let [out_top, out_right, out_bottom, out_left] = opts.outer;
    let b = opts.border;
    Rect {
        x: m.x + left + out_left + b,
        y: m.y + top + out_top + b,
        w: logical(w) - left - right - out_left - out_right - 2 * b,
        h: logical(h) - top - bottom - out_top - out_bottom - 2 * b,
    }
}

/// The tiles of a workspace, each named by the window that stands for it: a
/// group by its first tab, with its tab bar counted in, and a window that is
/// fullscreen by the space the others leave free.
pub fn tiles(
    windows: &[(usize, &HyprClient)],
    area: Option<Rect>,
    opts: &LayoutOptions,
) -> Result<Vec<(usize, Rect)>, String> {
    let mut out: Vec<(usize, Rect)> = Vec::new();
    let mut covered: Option<usize> = None;
    for (index, w) in windows.iter().filter(|(_, w)| !w.floating) {
        let first = w
            .grouped
            .iter()
            .find(|a| windows.iter().any(|(_, o)| o.address == **a));
        if first.is_some_and(|a| *a != w.address) {
            continue;
        }
        let member = |o: &&(usize, &HyprClient)| w.grouped.contains(&o.1.address);
        let fullscreen =
            w.fullscreen > 0 || windows.iter().filter(member).any(|(_, o)| o.fullscreen > 0);
        if fullscreen {
            if covered.replace(*index).is_some() {
                return Err("two windows were fullscreen".into());
            }
            continue;
        }
        let mut rect = Rect::new(w.at, w.size);
        if !w.grouped.is_empty() {
            rect.y -= opts.group_bar;
            rect.h += opts.group_bar;
        }
        out.push((*index, rect));
    }
    if let Some(index) = covered {
        let others: Vec<Rect> = out.iter().map(|(_, r)| *r).collect();
        let left = area
            .and_then(|a| hole(a, &others, opts.gap))
            .ok_or("a window was fullscreen, and where it is tiled could not be told")?;
        out.push((index, left));
    }
    Ok(out)
}

/// The one rectangle that `others` leave free of `area`.
fn hole(area: Rect, others: &[Rect], gap: i32) -> Option<Rect> {
    // With half a gap around every window they touch, and what is left is
    // the missing one's.
    let half = gap / 2;
    let grown = |r: &Rect| (r.x - half, r.y - half, r.x + r.w + half, r.y + r.h + half);
    let (x0, y0, x1, y1) = grown(&area);
    let boxes: Vec<_> = others.iter().map(grown).collect();
    let mut xs: Vec<i32> = vec![x0, x1];
    let mut ys: Vec<i32> = vec![y0, y1];
    for b in &boxes {
        xs.extend([b.0.clamp(x0, x1), b.2.clamp(x0, x1)]);
        ys.extend([b.1.clamp(y0, y1), b.3.clamp(y0, y1)]);
    }
    for line in [&mut xs, &mut ys] {
        line.sort_unstable();
        line.dedup();
    }
    let mut free = Vec::new();
    for x in xs.windows(2).filter(|x| x[1] - x[0] > SLACK) {
        for y in ys.windows(2).filter(|y| y[1] - y[0] > SLACK) {
            let (cx, cy) = ((x[0] + x[1]) / 2, (y[0] + y[1]) / 2);
            if !boxes
                .iter()
                .any(|b| b.0 <= cx && cx < b.2 && b.1 <= cy && cy < b.3)
            {
                free.push(Rect {
                    x: x[0],
                    y: y[0],
                    w: x[1] - x[0],
                    h: y[1] - y[0],
                });
            }
        }
    }
    let all = Rect::bbox(free.iter().copied())?;
    let covered: i64 = free.iter().map(|r| i64::from(r.w) * i64::from(r.h)).sum();
    let whole = i64::from(all.w) * i64::from(all.h);
    // Rounding leaves slivers; anything more is not one window's place.
    (covered * 100 >= whole * 95).then_some(Rect {
        x: all.x + half,
        y: all.y + half,
        w: all.w - 2 * half,
        h: all.h - 2 * half,
    })
}

fn split(
    windows: &[(usize, Rect)],
    tile: Rect,
    opts: &LayoutOptions,
    notes: &mut Vec<String>,
) -> Option<(LayoutNode, f32)> {
    if let [(client, rect)] = windows {
        // A window fills its tile but for half a gap on each inner side.
        let fits = (tile.w - rect.w).abs() <= opts.gap + SLACK
            && (tile.h - rect.h).abs() <= opts.gap + SLACK;
        let quality = if fits {
            1.0
        } else {
            notes.push(format!(
                "a window is {}x{} in a {}x{} tile, which no tiling leaves",
                rect.w, rect.h, tile.w, tile.h
            ));
            0.5
        };
        return Some((LayoutNode::Leaf { client: *client }, quality));
    }

    // Every clean line is a candidate, dwindle's own orientation for this
    // shape first. Where several would do — three columns are A|(B|C) or
    // (A|B)|C — the most plausible tree wins, ties going to the earlier
    // line: dwindle nests new windows inward, so the outermost split is
    // usually the oldest.
    let natural = opts.natural(tile);
    let mut best: Option<(LayoutNode, f32, Vec<String>)> = None;
    for axis in [natural, other(natural)] {
        for (first, second) in cuts(windows, axis) {
            let mut local = Vec::new();
            let Some((tree, quality)) =
                split_at(axis, &first, &second, tile, natural, opts, &mut local)
            else {
                continue;
            };
            if best.as_ref().is_none_or(|(_, q, _)| quality > *q) {
                let perfect = quality >= 1.0;
                best = Some((tree, quality, local));
                if perfect {
                    break;
                }
            }
        }
        if best.as_ref().is_some_and(|(_, q, _)| *q >= 1.0) {
            break;
        }
    }
    let (tree, quality, local) = best?;
    notes.extend(local);
    Some((tree, quality))
}

/// The split made by one candidate line, scored, with its two sides
/// inferred in turn.
fn split_at(
    axis: Axis,
    first: &[(usize, Rect)],
    second: &[(usize, Rect)],
    tile: Rect,
    natural: Axis,
    opts: &LayoutOptions,
    notes: &mut Vec<String>,
) -> Option<(LayoutNode, f32)> {
    let first_end = first.iter().map(|(_, r)| r.end(axis)).max()?;
    let second_start = second.iter().map(|(_, r)| r.start(axis)).min()?;
    let line = (first_end + second_start) / 2;
    let fraction = (line - tile.start(axis)) as f32 / tile.len(axis).max(1) as f32;
    let (a_tile, b_tile) = tile.cut(axis, line);

    let mut quality = 1.0;
    let gap = second_start - first_end;
    if (gap - opts.gap).abs() > SLACK {
        notes.push(format!(
            "a {gap}px gap between windows where {}px was configured",
            opts.gap
        ));
        quality *= 0.6;
    }
    let across = other(axis);
    for (group, half) in [(first, a_tile), (second, b_tile)] {
        let Some(span) = Rect::bbox(group.iter().map(|(_, r)| *r)) else {
            continue;
        };
        if (half.len(across) - span.len(across)).abs() > opts.gap + SLACK {
            notes.push("windows that do not fill the space beside them".to_string());
            quality *= 0.5;
        }
    }
    if !(MIN_FRACTION..=1.0 - MIN_FRACTION).contains(&fraction) {
        notes.push(format!(
            "a {:.0}% split, beyond what dwindle makes",
            fraction * 100.0
        ));
        quality *= 0.5;
    }
    if !opts.preserve_split && opts.layout == "dwindle" && axis != natural {
        notes.push(
            "a split across its box's shape, which Hyprland re-derives while \
             dwindle:preserve_split is off"
                .to_string(),
        );
        quality *= 0.3;
    }

    let (a, qa) = split(first, a_tile, opts, notes)?;
    let (b, qb) = split(second, b_tile, opts, notes)?;
    Some((
        LayoutNode::Split {
            axis,
            ratio: fraction,
            a: Box::new(a),
            b: Box::new(b),
        },
        quality * qa * qb,
    ))
}

type Group = Vec<(usize, Rect)>;

/// Past this many windows only the first clean line on each axis is
/// considered, so a crowded workspace cannot make inference explode.
const SEARCH_LIMIT: usize = 10;

/// Every line along `axis` that no window crosses, as the windows before it
/// and the windows after, nearest the start first.
fn cuts(windows: &[(usize, Rect)], axis: Axis) -> Vec<(Group, Group)> {
    let mut sorted: Vec<(usize, Rect)> = windows.to_vec();
    sorted.sort_by_key(|(i, r)| (r.start(axis), *i));
    let mut out = Vec::new();
    let mut reach = i32::MIN;
    for k in 1..sorted.len() {
        reach = reach.max(sorted[k - 1].1.end(axis));
        if reach <= sorted[k].1.start(axis) + SLACK {
            let (a, b) = sorted.split_at(k);
            out.push((a.to_vec(), b.to_vec()));
            if windows.len() > SEARCH_LIMIT {
                break;
            }
        }
    }
    out
}

/// How well a tree fits the master layout: masters on the configured side,
/// and each side one row or column.
fn master_shape(tree: &LayoutNode, side: &str, notes: &mut Vec<String>) -> f32 {
    let mut quality = 1.0;
    let LayoutNode::Split { axis, a, b, .. } = tree else {
        return quality;
    };
    let want = match side {
        "left" | "right" => Axis::Horizontal,
        _ => Axis::Vertical,
    };
    if *axis != want {
        notes.push(format!("masters are not on the {side}"));
        return quality * 0.3;
    }
    for half in [a, b] {
        if !is_line(half, other(want)) {
            notes.push("a master or stack side that is not one row or column".to_string());
            quality *= 0.5;
        }
    }
    quality
}

fn is_line(node: &LayoutNode, axis: Axis) -> bool {
    match node {
        LayoutNode::Leaf { .. } => true,
        LayoutNode::Split {
            axis: a,
            a: x,
            b: y,
            ..
        } => *a == axis && is_line(x, axis) && is_line(y, axis),
    }
}

/// Every window in the tree, in order.
pub fn leaves(node: &LayoutNode) -> Vec<usize> {
    match node {
        LayoutNode::Leaf { client } => vec![*client],
        LayoutNode::Split { a, b, .. } => {
            let mut out = leaves(a);
            out.extend(leaves(b));
            out
        }
    }
}

/// What a saved workspace is rebuilt into: its tiles, each named by a saved
/// window's index. `None` when nothing was read.
pub fn saved(ws: &Workspace) -> Option<Arrangement<usize>> {
    if !ws.columns.is_empty() {
        return Some(Arrangement::Columns(
            ws.columns
                .iter()
                .map(|c| Column {
                    share: c.width,
                    tiles: c.clients.clone(),
                })
                .collect(),
        ));
    }
    arrangement(ws.layout.as_ref()?, ws.layout_kind.as_deref()?)
}

impl Reading {
    pub fn arrangement(&self) -> Option<Arrangement<usize>> {
        saved(&Workspace {
            workspace: WorkspaceRef::new(0, ""),
            monitor: String::new(),
            layout: self.tree.clone(),
            columns: self.columns.clone(),
            layout_kind: self.kind.clone(),
            layout_confidence: None,
        })
    }
}

fn arrangement(tree: &LayoutNode, kind: &str) -> Option<Arrangement<usize>> {
    let side = match kind.strip_prefix("master-") {
        None => return Some(Arrangement::Tree(splits(tree))),
        Some("left") => Direction::Left,
        Some("right") => Direction::Right,
        Some("top") => Direction::Up,
        Some("bottom") => Direction::Down,
        Some(_) => return None,
    };
    let (masters, stack, share) = match tree {
        LayoutNode::Leaf { client } => (vec![*client], vec![], 0.5),
        LayoutNode::Split { ratio, a, b, .. } => match side {
            Direction::Left | Direction::Up => (leaves(a), leaves(b), *ratio),
            _ => (leaves(b), leaves(a), 1.0 - *ratio),
        },
    };
    Some(Arrangement::Master {
        side,
        share,
        masters,
        stack,
    })
}

fn splits(node: &LayoutNode) -> Split<usize> {
    match node {
        LayoutNode::Leaf { client } => Split::Tile(*client),
        LayoutNode::Split { axis, ratio, a, b } => Split::Pair {
            axis: *axis,
            ratio: *ratio,
            a: Box::new(splits(a)),
            b: Box::new(splits(b)),
        },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The rectangles a tree tiles `tile` into: each window inset by half a
    /// gap on every side that faces another window, flush on the outside.
    pub(crate) fn render(
        node: &LayoutNode,
        tile: Rect,
        outer: Rect,
        gap: i32,
    ) -> Vec<(usize, Rect)> {
        match node {
            LayoutNode::Leaf { client } => {
                let half = gap / 2;
                let inset = |at_outer: bool| if at_outer { 0 } else { half };
                let left = inset(tile.x == outer.x);
                let top = inset(tile.y == outer.y);
                let right = inset(tile.x + tile.w == outer.x + outer.w);
                let bottom = inset(tile.y + tile.h == outer.y + outer.h);
                vec![(
                    *client,
                    Rect {
                        x: tile.x + left,
                        y: tile.y + top,
                        w: tile.w - left - right,
                        h: tile.h - top - bottom,
                    },
                )]
            }
            LayoutNode::Split { axis, ratio, a, b } => {
                let line = tile.start(*axis) + (tile.len(*axis) as f32 * ratio).round() as i32;
                let (ta, tb) = tile.cut(*axis, line);
                let mut out = render(a, ta, outer, gap);
                out.extend(render(b, tb, outer, gap));
                out
            }
        }
    }

    pub(crate) fn leaf(client: usize) -> LayoutNode {
        LayoutNode::Leaf { client }
    }

    pub(crate) fn node(axis: Axis, ratio: f32, a: LayoutNode, b: LayoutNode) -> LayoutNode {
        LayoutNode::Split {
            axis,
            ratio,
            a: Box::new(a),
            b: Box::new(b),
        }
    }

    const SCREEN: Rect = Rect {
        x: 21,
        y: 21,
        w: 1878,
        h: 1038,
    };

    fn opts() -> LayoutOptions {
        LayoutOptions::default()
    }

    #[test]
    fn real_geometry_from_a_nested_compositor_is_read_back() {
        // Recorded in a nested Hyprland 0.56.2 with default gaps: A over
        // C|D on the left at splitratio 0.5 and 1.4, B alone on the right.
        let windows = vec![
            (0, Rect::new([21, 21], [933, 253])),
            (1, Rect::new([966, 21], [933, 1038])),
            (2, Rect::new([21, 286], [651, 773])),
            (3, Rect::new([684, 286], [270, 773])),
        ];
        let got = infer(&windows, &opts()).unwrap();
        assert!(got.confidence > 0.99, "{got:?}");
        let LayoutNode::Split { axis, ratio, a, b } = &got.tree else {
            panic!("{got:?}")
        };
        assert_eq!(*axis, Axis::Horizontal);
        assert!((ratio - 0.5).abs() < 0.01);
        assert_eq!(**b, leaf(1));
        let LayoutNode::Split {
            axis,
            ratio,
            a: top,
            b: bottom,
        } = &**a
        else {
            panic!()
        };
        assert_eq!(*axis, Axis::Vertical);
        assert!((ratio - 0.25).abs() < 0.02, "{ratio}");
        assert_eq!(**top, leaf(0));
        let LayoutNode::Split { ratio, .. } = &**bottom else {
            panic!()
        };
        assert!((ratio - 0.70).abs() < 0.02, "{ratio}");
    }

    /// This machine's settings: Omarchy's 1px inner gaps and 2px borders,
    /// with preserve_split on.
    fn this_machine() -> LayoutOptions {
        LayoutOptions {
            gap: 6, // two 1px inner gaps, two 2px borders
            preserve_split: true,
            ..opts()
        }
    }

    #[test]
    fn this_machines_real_workspaces_are_read_back() {
        // Recorded from the development machine (eDP-1, 1920x1080 at 1.25):
        // one terminal on the left, two stacked on the right.
        let ws3 = vec![
            (1, Rect::new([771, 30], [761, 412])),
            (2, Rect::new([771, 448], [761, 412])),
            (7, Rect::new([4, 30], [761, 830])),
        ];
        let got = infer(&ws3, &this_machine()).unwrap();
        assert!(got.confidence > 0.99, "{got:?}");
        assert_eq!(
            got.tree,
            node(
                Axis::Horizontal,
                0.5,
                leaf(7),
                node(Axis::Vertical, 0.5, leaf(1), leaf(2))
            ),
            "both splits even, to the pixel"
        );
    }

    #[test]
    fn a_tile_held_by_an_ignored_window_is_a_hole() {
        // The same machine with a nested compositor's window — an ignored
        // class, so not saved — tiled under the left terminal. The saved
        // windows no longer fill the workspace, and the tree cannot be
        // rebuilt without the window that is missing from it.
        let ws1 = vec![
            (4, Rect::new([771, 30], [761, 830])),
            (6, Rect::new([4, 30], [761, 412])),
        ];
        let got = infer(&ws1, &this_machine()).unwrap();
        assert!(got.confidence < 0.7, "{got:?}");
    }

    #[test]
    fn a_window_smaller_than_its_tile_lowers_confidence_below_the_default_bar() {
        // B is pseudotiled: it keeps its own size inside its tile.
        let windows = vec![
            (0, Rect::new([21, 21], [933, 1038])),
            (1, Rect::new([1200, 300], [400, 300])),
        ];
        let got = infer(&windows, &opts()).unwrap();
        assert!(got.confidence < 0.7, "{got:?}");
        assert!(
            got.notes.iter().any(|n| n.contains("tile")),
            "{:?}",
            got.notes
        );
    }

    #[test]
    fn overlapping_windows_have_no_tree() {
        let windows = vec![
            (0, Rect::new([21, 21], [1000, 1038])),
            (1, Rect::new([900, 21], [999, 1038])),
        ];
        assert_eq!(infer(&windows, &opts()), None);
    }

    #[test]
    fn a_split_against_its_shape_is_unreachable_without_preserve_split() {
        // Two windows stacked in a wide box: dwindle would put them side by
        // side the moment it recalculated.
        let tree = node(Axis::Vertical, 0.5, leaf(0), leaf(1));
        let windows = render(&tree, SCREEN, SCREEN, 12);
        let off = infer(&windows, &opts()).unwrap();
        assert!(off.confidence < 0.7, "{off:?}");
        let on = infer(
            &windows,
            &LayoutOptions {
                preserve_split: true,
                ..opts()
            },
        )
        .unwrap();
        assert!(on.confidence > 0.99, "{on:?}");
    }

    #[test]
    fn a_layout_kind_inference_does_not_understand_is_left_alone() {
        let o = LayoutOptions {
            layout: "somebody's plugin".into(),
            ..opts()
        };
        assert_eq!(infer(&[(0, SCREEN)], &o), None);
        let center = LayoutOptions {
            layout: "master".into(),
            master_orientation: "center".into(),
            ..opts()
        };
        assert_eq!(center.kind(), None);
    }

    #[test]
    fn options_are_read_from_getoption_replies() {
        let mut hypr = crate::hyprctl::mock::MockHyprctl::default();
        for (k, v) in [
            ("general.gaps_in", serde_json::json!({"css": "8 8 8 8"})),
            ("general.border_size", serde_json::json!({"int": 2})),
            ("dwindle.preserve_split", serde_json::json!({"bool": true})),
            ("general.layout", serde_json::json!({"str": "master"})),
            ("master.orientation", serde_json::json!({"str": "right"})),
            ("general.gaps_out", serde_json::json!({"css": "1 2 3 4"})),
            ("group.groupbar.height", serde_json::json!({"int": 20})),
        ] {
            hypr.options.insert(k.to_string(), v);
        }
        let o = LayoutOptions::read(&hypr);
        assert_eq!(o.gap, 20);
        assert!(o.preserve_split);
        assert_eq!(o.kind().as_deref(), Some("master-right"));
        assert_eq!((o.outer, o.group_bar), ([1, 2, 3, 4], 27));
        assert_eq!(
            LayoutOptions::read(&crate::hyprctl::mock::MockHyprctl::default()),
            LayoutOptions::default(),
            "unreadable options are Hyprland's defaults"
        );
    }

    /// xorshift: deterministic, so a failure reproduces.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// A random tree of `n` windows whose splits each go the way dwindle
    /// would take a box of that shape, so it is reachable either way.
    fn random_tree(
        rng: &mut Rng,
        clients: &mut std::ops::Range<usize>,
        n: usize,
        tile: Rect,
    ) -> LayoutNode {
        if n == 1 {
            return leaf(clients.next().unwrap());
        }
        let axis = opts().natural(tile);
        let ratio = 0.25 + rng.below(51) as f32 / 100.0; // 0.25..0.75
        let left = 1 + rng.below(n as u64 - 1) as usize;
        let line = tile.start(axis) + (tile.len(axis) as f32 * ratio).round() as i32;
        let (ta, tb) = tile.cut(axis, line);
        let a = random_tree(rng, clients, left, ta);
        let b = random_tree(rng, clients, n - left, tb);
        node(axis, ratio, a, b)
    }

    #[test]
    fn random_trees_round_trip_through_their_geometry() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for case in 0..300 {
            let n = 1 + rng.below(6) as usize;
            let tree = random_tree(&mut rng, &mut (0..n), n, SCREEN);
            let windows = render(&tree, SCREEN, SCREEN, 12);
            let got = infer(&windows, &opts())
                .unwrap_or_else(|| panic!("case {case}: no tree for {tree:?}"));
            // Equivalent trees may differ in shape where the geometry cannot
            // tell (three columns); what must hold is that the inferred one
            // tiles the screen into the same rectangles.
            let mut again = render(&got.tree, SCREEN, SCREEN, 12);
            let mut want = windows.clone();
            again.sort_by_key(|(i, _)| *i);
            want.sort_by_key(|(i, _)| *i);
            for ((i, r1), (_, r2)) in want.iter().zip(&again) {
                let off = (r1.x - r2.x).abs()
                    + (r1.y - r2.y).abs()
                    + (r1.w - r2.w).abs()
                    + (r1.h - r2.h).abs();
                assert!(
                    off <= 4,
                    "case {case}: window {i} moved {off}px\n{tree:?}\n{:?}",
                    got.tree
                );
            }
            assert!(got.confidence > 0.99, "case {case}: {got:?}");
            assert_eq!(leaves(&got.tree).len(), n);
        }
    }

    #[test]
    fn a_master_layout_is_read_with_its_side_and_masters() {
        let o = LayoutOptions {
            layout: "master".into(),
            ..opts()
        };
        // Recorded: one master at mfact 0.55 on the left, two in the stack.
        let mut windows = vec![
            (0, Rect::new([21, 21], [1027, 1038])),
            (1, Rect::new([1060, 21], [839, 513])),
            (2, Rect::new([1060, 546], [839, 513])),
        ];
        let got = infer(&windows, &o).unwrap();
        assert_eq!(got.kind, "master-left");
        assert!(got.confidence > 0.99, "{got:?}");
        let Some(Arrangement::Master {
            side: Direction::Left,
            share,
            masters,
            stack,
        }) = arrangement(&got.tree, &got.kind)
        else {
            panic!("{got:?}")
        };
        assert_eq!((masters, stack), (vec![0], vec![1, 2]));
        assert!((share - 0.55).abs() < 0.01, "{share}");

        // The master on the right, whatever the settings say.
        for (_, r) in &mut windows {
            r.x = 21 + 1899 - (r.x + r.w);
        }
        let got = infer(&windows, &o).unwrap();
        assert_eq!(got.kind, "master-left", "either may be the master: {got:?}");
        windows.push((3, Rect::new([1060, 546], [839, 513])));
        let on_top = vec![
            (0, Rect::new([21, 21], [1878, 600])),
            (1, Rect::new([21, 633], [933, 426])),
            (2, Rect::new([966, 633], [933, 426])),
        ];
        assert_eq!(infer(&on_top, &o).unwrap().kind, "master-top");
    }

    #[test]
    fn a_tree_becomes_masters_and_stack() {
        // Masters 0 and 1 on the right, stack 2 and 3 on the left.
        let tree = node(
            Axis::Horizontal,
            0.4,
            node(Axis::Vertical, 0.5, leaf(2), leaf(3)),
            node(Axis::Vertical, 0.5, leaf(0), leaf(1)),
        );
        assert_eq!(
            arrangement(&tree, "master-right"),
            Some(Arrangement::Master {
                side: Direction::Right,
                share: 0.6,
                masters: vec![0, 1],
                stack: vec![2, 3],
            })
        );
    }

    #[test]
    fn arrangements_compare_by_shape_windows_and_ratio() {
        use crate::compositor::alike;
        let of = |axis, ratio, a, b| {
            arrangement(&node(axis, ratio, leaf(a), leaf(b)), "dwindle").unwrap()
        };
        let a = of(Axis::Horizontal, 0.5, 0, 1);
        assert!(alike(&a, &of(Axis::Horizontal, 0.52, 0, 1), 0.05));
        assert!(!alike(&a, &of(Axis::Horizontal, 0.6, 0, 1), 0.05));
        assert!(!alike(&a, &of(Axis::Vertical, 0.5, 0, 1), 0.05));
        assert!(!alike(&a, &of(Axis::Horizontal, 0.5, 1, 0), 0.05));
    }

    #[test]
    fn what_is_left_of_an_arrangement_closes_up() {
        let tree = node(
            Axis::Horizontal,
            0.6,
            leaf(0),
            node(Axis::Vertical, 0.3, leaf(1), leaf(2)),
        );
        let all = arrangement(&tree, "dwindle").unwrap();
        let left = all.keep(|i| (*i != 1).then_some(*i)).unwrap();
        assert_eq!(
            left,
            arrangement(&node(Axis::Horizontal, 0.6, leaf(0), leaf(2)), "dwindle").unwrap()
        );
        assert_eq!(all.keep(|_| None::<usize>), None);
        let master = arrangement(&tree, "master-left").unwrap();
        let Arrangement::Master { masters, stack, .. } =
            master.keep(|i| (*i != 0).then_some(*i)).unwrap()
        else {
            panic!()
        };
        assert_eq!((masters, stack), (vec![1], vec![2]), "somebody leads");
    }

    fn window(address: &str, at: [i32; 2], size: [i32; 2]) -> HyprClient {
        serde_json::from_value(serde_json::json!({
            "address": address, "class": address, "at": at, "size": size,
            "workspace": {"id": 3, "name": "3"}, "pid": 1,
        }))
        .unwrap()
    }

    fn screen() -> HyprMonitor {
        serde_json::from_value(serde_json::json!({
            "id": 0, "name": "MAIN", "width": 1920, "height": 1080,
        }))
        .unwrap()
    }

    fn read_all(windows: &[HyprClient], opts: &LayoutOptions) -> Reading {
        let windows: Vec<(usize, &HyprClient)> = windows.iter().enumerate().collect();
        read(&WorkspaceRef::new(3, "3"), &windows, Some(&screen()), opts).unwrap()
    }

    #[test]
    fn a_group_is_one_tile_with_its_tab_bar() {
        // Recorded in 0.56.2: b and d in a group beside a over c.
        let mut windows = vec![
            window("a", [21, 21], [933, 513]),
            window("b", [966, 42], [933, 1017]),
            window("c", [21, 546], [933, 513]),
            window("d", [966, 42], [933, 1017]),
        ];
        for i in [1, 3] {
            windows[i].grouped = vec!["d".into(), "b".into()];
        }
        let got = read_all(&windows, &opts());
        assert_eq!(leaves(got.tree.as_ref().unwrap()), vec![0, 2, 3]);
        assert!(got.confidence > 0.99, "{got:?}");
    }

    #[test]
    fn a_window_behind_a_fullscreen_one_is_where_the_others_leave_room() {
        let mut windows = vec![
            window("a", [21, 21], [933, 253]),
            window("b", [0, 0], [1920, 1080]),
            window("c", [21, 286], [651, 773]),
            window("d", [684, 286], [270, 773]),
        ];
        windows[1].fullscreen = 2;
        let got = read_all(&windows, &opts());
        assert!(got.confidence > 0.99, "{got:?}");
        assert_eq!(leaves(got.tree.as_ref().unwrap()), vec![0, 2, 3, 1]);
        // One window's place cannot be two windows'.
        windows[2].fullscreen = 2;
        let got = read_all(&windows, &opts());
        assert_eq!((got.tree, got.confidence), (None, 0.0));
        // Nor an L.
        windows[2].fullscreen = 0;
        windows.remove(0);
        assert_eq!(read_all(&windows, &opts()).tree, None);
    }

    #[test]
    fn columns_are_read_with_their_widths() {
        // Recorded in 0.56.2 at 0.3, 0.7, 0.5, 1.0 and 0.4, scrolled to the end.
        let windows = [
            window("f", [1154, 21], [745, 1038]),
            window("i", [-3551, 21], [557, 1038]),
            window("g", [-2982, 21], [1304, 1038]),
            window("e", [-1666, 21], [928, 513]),
            window("h", [-726, 21], [1868, 1038]),
            window("k", [-1666, 546], [928, 513]),
        ];
        let mut o = opts();
        o.elsewhere = vec![("3".into(), "scrolling".into())];
        let got = read_all(&windows, &o);
        assert_eq!(got.kind.as_deref(), Some("scrolling"));
        let columns: Vec<(f32, Vec<usize>)> = got
            .columns
            .into_iter()
            .map(|c| (c.width, c.clients))
            .collect();
        assert_eq!(
            columns,
            vec![
                (0.3, vec![1]),
                (0.7, vec![2]),
                (0.5, vec![3, 5]),
                (1.0, vec![4]),
                (0.4, vec![0]),
            ]
        );
    }
}
