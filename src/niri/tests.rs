use super::*;
use crate::workspace::WorkspaceRef;

/// Recorded in niri 26.04: a | (b over c) | d with f floating, and m alone on
/// a workspace called "mail". A second monitor is made up.
fn recorded() -> Desk {
    let text = include_str!("../../tests/fixtures/niri-desk.json");
    let mut all: serde_json::Value = serde_json::from_str(text).unwrap();
    let mut other = all["outputs"]["winit"].clone();
    other["name"] = json!("DP-1");
    other["logical"]["x"] = json!(1272);
    other["logical"]["transform"] = json!("90");
    all["outputs"]["DP-1"] = other;
    let mut read = |key: &str| all[key].take();
    let mut spaces: Vec<Space> = serde_json::from_value(read("workspaces")).unwrap();
    spaces.push(Space {
        id: 9,
        idx: 1,
        name: None,
        output: Some("DP-1".into()),
        is_active: true,
        is_focused: false,
    });
    spaces.sort_by(|a, b| (&a.output, a.idx).cmp(&(&b.output, b.idx)));
    Desk {
        spaces,
        windows: serde_json::from_value(read("windows")).unwrap(),
        screens: serde_json::from_value(read("outputs")).unwrap(),
    }
}

fn knowing(known: &[(&str, u64)], homes: &[(&str, Option<&str>)]) -> Memory {
    Memory {
        started: vec![],
        homes: homes
            .iter()
            .map(|(w, m)| (w.to_string(), m.map(String::from)))
            .collect(),
        known: known.iter().map(|(w, id)| (w.to_string(), *id)).collect(),
    }
}

#[test]
fn windows_are_where_niri_has_them() {
    let windows = recorded().windows(&BTreeMap::new());
    let by = |class: &str| windows.iter().find(|w| w.class == class).unwrap();
    assert_eq!(by("a").workspace.selector(), "name:winit:1");
    assert_eq!(by("m").workspace.selector(), "name:mail");
    assert_eq!((by("f").floating, by("f").at), (true, [648, 17]));
    // Tiled ones read left to right, top to bottom.
    assert!(by("a").at[0] < by("b").at[0] && by("b").at[1] < by("c").at[1]);
    assert_eq!(by("d").focus_history_id, 0, "{:?}", by("d"));
    assert!(windows.iter().all(|w| w.fullscreen == 0 && w.monitor == 1));
}

#[test]
fn columns_have_widths_and_heights() {
    let desk = recorded();
    let Tiling::Told { workspaces, .. } = desk.tiling(&BTreeMap::new()) else {
        panic!("niri says how it tiles");
    };
    let first = workspaces
        .iter()
        .find(|t| t.workspace == "name:winit:1")
        .unwrap();
    let Some(Arrangement::Columns(columns)) = &first.windows else {
        panic!("{first:?}");
    };
    let tiles: Vec<Vec<&str>> = columns
        .iter()
        .map(|c| c.tiles.iter().map(String::as_str).collect())
        .collect();
    assert_eq!(tiles, [vec!["2"], vec!["3", "4"], vec!["5"]]);
    assert_eq!(columns[0].share, 0.3113);
    let heights: Vec<f32> = columns[1].heights.iter().map(|h| h * 652.0).collect();
    assert!((heights[0] - 191.0).abs() < 0.1 && (heights[1] - 461.0).abs() < 0.1);
    assert!(columns[0].heights.is_empty());
}

#[test]
fn outputs_are_turned_and_show_a_workspace() {
    let outputs = recorded().outputs(&BTreeMap::from([("3".to_string(), 1)]));
    assert_eq!(outputs[0].name, "DP-1");
    assert_eq!((outputs[0].x, outputs[0].transform), (1272, 1));
    assert_eq!((outputs[1].focused, outputs[1].transform), (true, 6));
    let shown = outputs[1].active_workspace.as_ref().unwrap();
    assert_eq!(*shown, WorkspaceRef::new(3, "3"), "it stands for another");
}

#[test]
fn a_workspace_is_a_name_or_a_place() {
    assert_eq!(called("name:DP-1:2"), Called::Place(Some("DP-1"), 2));
    assert_eq!(called("3"), Called::Place(None, 3));
    assert_eq!(called("name:mail"), Called::Name("mail"));
    assert_eq!(called("name:3:web"), Called::Name("3:web"));
}

#[test]
fn a_saved_workspace_is_found_by_place_unless_that_is_taken() {
    let desk = recorded();
    let found = |memory: &Memory, selector: &str| existing(&desk, memory, selector).map(|s| s.id);
    let nothing = knowing(&[], &[]);
    assert_eq!(found(&nothing, "name:winit:1"), Some(1));
    assert_eq!(found(&nothing, "name:mail"), Some(2));
    assert_eq!(found(&nothing, "name:winit:2"), None, "it has a name");
    assert_eq!(found(&nothing, "name:winit:7"), None);
    assert_eq!(
        found(&nothing, "name:HDMI-1:1"),
        Some(1),
        "the one in front"
    );
    let moved = knowing(
        &[("name:winit:3", 1)],
        &[("name:winit:1", None), ("name:HDMI-1:1", Some("DP-1"))],
    );
    assert_eq!(found(&moved, "name:winit:1"), None, "stands for another");
    assert_eq!(found(&moved, "name:winit:3"), Some(1));
    assert_eq!(found(&moved, "name:HDMI-1:1"), Some(9));
}

#[test]
fn workspaces_that_come_late_go_before_the_ones_after_them() {
    let desk = recorded();
    let order = [
        ("name:winit:1", None),
        ("name:winit:2", None),
        ("name:mail", None),
    ];
    let memory = knowing(&[("name:winit:2", 3)], &order);
    assert_eq!(earlier(&desk, &memory, "name:winit:2"), Some((3, 2)));
    let memory = knowing(&[("name:mail", 2), ("name:winit:2", 3)], &order);
    assert_eq!(earlier(&desk, &memory, "name:mail"), None);
}
