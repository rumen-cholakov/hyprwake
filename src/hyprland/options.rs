//! The settings that decide where Hyprland puts tiled windows.

use super::{HyprWorkspace, Wire};
use crate::layout::LayoutOptions;
use crate::workspace::WorkspaceRef;

/// What the running Hyprland is configured with, its defaults where a value
/// cannot be read.
pub fn read(wire: &dyn Wire) -> LayoutOptions {
    let d = LayoutOptions::default();
    let mut values = wire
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
    out.elsewhere = wire
        .workspaces()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hyprland::mock::MockHyprland;

    #[test]
    fn options_are_read_from_getoption_replies() {
        let mut hypr = MockHyprland::default();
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
        let o = read(&hypr);
        assert_eq!(o.gap, 20);
        assert!(o.preserve_split);
        assert_eq!(o.kind().as_deref(), Some("master-right"));
        assert_eq!((o.outer, o.group_bar), ([1, 2, 3, 4], 27));
        assert_eq!(
            read(&MockHyprland::default()),
            LayoutOptions::default(),
            "unreadable options are Hyprland's defaults"
        );
    }
}
