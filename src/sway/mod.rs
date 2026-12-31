//! Sway: its socket, its tree, its commands.
//!
//! Sway says how windows are tiled, so nothing has to be read from their
//! geometry. What it lacks is a way to say where the window of a command
//! goes. A rule for the process that will open it does that (see
//! [`launcher`]), and the window is placed before it is ever shown.
//!
//! Tested with sway 1.12.

mod arrange;
mod ipc;
mod tree;

use crate::compositor::{Action, Compositor, CompositorError, Events, Geometry, Output, Window};
use crate::config::Config;
use crate::doctor::{Check, Status};
use crate::launcher;
use crate::layout::Tiling;
use crate::workspace::WorkspaceRef;
use serde::Deserialize;
use tree::Node;

type Asked<T> = Result<T, CompositorError>;

pub struct Sway;

/// Whether this process was started inside sway.
pub fn is_running() -> bool {
    ipc::socket().is_some()
}

/// Text as sway's parser takes it whole, `;` and `,` included.
fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn address(node: &Node) -> String {
    node.id.to_string()
}

fn on(window: &str, what: impl std::fmt::Display) -> String {
    format!("[con_id={window}] {what}")
}

/// `move …` to a workspace, given as a selector.
fn to(workspace: &str) -> String {
    if workspace.starts_with("special") {
        return "move scratchpad".into();
    }
    format!(
        "move --no-auto-back-and-forth container to workspace {}",
        named(workspace)
    )
}

fn named(workspace: &str) -> String {
    quote(workspace.strip_prefix("name:").unwrap_or(workspace))
}

/// What gives the focus back to where it is in `root`.
fn back(root: &Node) -> Vec<String> {
    let Some(path) = root.path(&|n| n.focused) else {
        return vec![];
    };
    let Some(focused) = path.last() else {
        return vec![];
    };
    if focused.kind == "workspace" {
        let name = quote(focused.name.as_deref().unwrap_or_default());
        return vec![format!("workspace --no-auto-back-and-forth {name}")];
    }
    vec![format!("[con_id={}] focus", focused.id)]
}

/// Moving a floating window takes it to the workspace that is in front where
/// it lands. So its own workspace comes after its position, always.
fn float(g: &Geometry) -> String {
    format!(
        "resize set {} px {} px, move absolute position {} px {} px",
        g.size[0], g.size[1], g.at[0], g.at[1]
    )
}

/// The rules for the window that process `pid` will open.
fn rules(
    pid: i32,
    workspace: &str,
    geometry: Option<&Geometry>,
    pinned: bool,
    mark: Option<&str>,
) -> Vec<String> {
    let mut on_map = Vec::new();
    if let Some(g) = geometry {
        on_map.push("floating enable".to_string());
        on_map.push(float(g));
    }
    on_map.push(to(workspace));
    if pinned {
        on_map.push("sticky enable".into());
    }
    if let Some(mark) = mark {
        on_map.push(format!("mark --add {mark}"));
    }
    let mut out = Vec::new();
    if !workspace.starts_with("special") {
        // Where it is tiled from the start, so nothing in front moves.
        out.push(format!("assign [pid={pid}] workspace {}", named(workspace)));
    }
    out.push(format!(
        "for_window [pid={pid}] {}",
        quote(&on_map.join(", "))
    ));
    out
}

/// The commands for what needs no look at the tree first.
fn command(action: &Action) -> Option<String> {
    Some(match action {
        Action::Unmark { window, mark } => on(window, format!("unmark {mark}")),
        Action::SendToWorkspace { window, workspace } => on(window, to(workspace)),
        Action::Float { window } => on(window, "floating enable"),
        Action::Tile { window } => on(window, "floating disable"),
        Action::Resize { window, size } => {
            on(window, format!("resize set {} px {} px", size[0], size[1]))
        }
        Action::MoveTo { window, at } => on(
            window,
            format!("move absolute position {} px {} px", at[0], at[1]),
        ),
        Action::Pin { window } => on(window, "sticky enable"),
        Action::Fullscreen { window, .. } => on(window, "fullscreen enable"),
        Action::Close { window } => on(window, "kill"),
        Action::FocusMonitor(name) => format!("focus output {}", quote(name)),
        Action::FocusWorkspace(selector) => {
            format!("workspace --no-auto-back-and-forth {}", named(selector))
        }
        Action::FocusWindow(window) => on(window, "focus"),
        Action::Launch { .. }
        | Action::WorkspaceToMonitor { .. }
        | Action::Group { .. }
        | Action::Arrange { .. } => return None,
    })
}

fn tree() -> Asked<Node> {
    ipc::ask(ipc::GET_TREE, "")
}

fn failed(why: String) -> CompositorError {
    CompositorError::Failed(why)
}

fn launch(action: &Action) -> Asked<()> {
    let Action::Launch {
        command,
        workspace,
        float,
        pinned,
        mark,
    } = action
    else {
        return Ok(());
    };
    launcher::start(
        command,
        |argv| {
            let argv: Vec<String> = argv.iter().map(|a| quote(a)).collect();
            ipc::run(&format!("exec {}", argv.join(" ")))
        },
        |pid| {
            rules(
                pid,
                workspace,
                float.map(|f| f.geometry).as_ref(),
                *pinned,
                mark.as_deref(),
            )
            .iter()
            .try_for_each(|rule| ipc::run(rule))
        },
    )
}

/// Move a workspace without bringing it to the front where it goes.
fn move_workspace(root: &Node, workspace: &str, monitor: &str) -> Option<String> {
    let home = |o: &&Node| {
        let mut on_it = o.nodes.iter();
        on_it.any(|w| w.kind == "workspace" && w.workspace().selector() == workspace)
    };
    let from = root.nodes.iter().find(home)?;
    if from.name.as_deref() == Some(monitor) {
        return None;
    }
    let ws = from
        .nodes
        .iter()
        .find(|w| w.workspace().selector() == workspace)?;
    let window = ws.path(&Node::is_window)?.last()?.id;
    let mut out = vec![format!(
        "[con_id={window}] move workspace to output {}",
        quote(monitor)
    )];
    // The workspace that was in front there is the one it had last.
    let there = root
        .nodes
        .iter()
        .find(|o| o.name.as_deref() == Some(monitor));
    let front = there.and_then(|o| {
        let latest = o.focus.first()?;
        o.nodes.iter().find(|w| w.id == *latest)?.name.clone()
    });
    if let Some(front) = front {
        out.push(format!(
            "workspace --no-auto-back-and-forth {}",
            quote(&front)
        ));
    }
    out.extend(back(root));
    Some(out.join("; "))
}

impl Compositor for Sway {
    fn name(&self) -> &'static str {
        "sway"
    }

    fn version(&self) -> Asked<String> {
        #[derive(Deserialize)]
        struct Version {
            major: u32,
            minor: u32,
            patch: u32,
        }
        let v: Version = ipc::ask(ipc::GET_VERSION, "")?;
        Ok(format!("{}.{}.{}", v.major, v.minor, v.patch))
    }

    fn instance(&self) -> Option<String> {
        crate::compositor::socket_age(&ipc::socket()?)
    }

    fn windows(&self) -> Asked<Vec<Window>> {
        Ok(tree::windows(&tree()?))
    }

    fn outputs(&self) -> Asked<Vec<Output>> {
        let all: Vec<OutputReply> = ipc::ask(ipc::GET_OUTPUTS, "")?;
        Ok(all.into_iter().filter_map(OutputReply::output).collect())
    }

    fn tiling(&self) -> Tiling {
        tree().map_or_else(
            |_| Tiling::Told {
                kind: tree::KIND,
                workspaces: vec![],
            },
            |root| tree::tiling(&root),
        )
    }

    fn expect(&self, homes: &[(String, Option<String>)]) {
        for (workspace, monitor) in homes {
            let Some(monitor) = monitor else { continue };
            let _ = ipc::run(&format!(
                "workspace {} output {}",
                named(workspace),
                quote(monitor)
            ));
        }
    }

    fn perform(&self, action: &Action) -> Asked<()> {
        match action {
            Action::Launch { .. } => launch(action),
            // There is no such state here, and the window is where it was.
            Action::Fullscreen {
                maximized: true, ..
            } => Ok(()),
            // It refuses that for a window in the scratchpad, which floats.
            Action::Float { window }
                if tree::windows(&tree()?)
                    .iter()
                    .any(|w| w.address == *window && w.floating) =>
            {
                Ok(())
            }
            Action::MoveTo { window, .. } => {
                let root = tree()?;
                let stays = tree::windows(&root)
                    .into_iter()
                    .find(|w| w.address == *window)
                    .filter(|w| !w.workspace.is_special())
                    .map(|w| on(window, to(&w.workspace.selector())));
                let moved = self.spell(action);
                ipc::run(
                    &[Some(moved), stays]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join("; "),
                )
            }
            Action::WorkspaceToMonitor { workspace, monitor } => {
                match move_workspace(&tree()?, workspace, monitor) {
                    Some(commands) => ipc::run(&commands),
                    None => Ok(()),
                }
            }
            Action::Group { tabs, shown } => {
                ipc::run(&arrange::group(&tree()?, tabs, *shown).map_err(failed)?)
            }
            Action::Arrange { windows, .. } => {
                let plan = arrange::plan(&tree()?, windows).map_err(failed)?;
                ipc::run(&plan.commands)?;
                for depth in 0.. {
                    let Some(sizes) = plan.sizes(&tree()?, depth) else {
                        break;
                    };
                    if !sizes.is_empty() {
                        // A window can refuse to be that small. What came of
                        // it is looked at afterwards.
                        let _ = ipc::run(&sizes.join("; "));
                    }
                }
                Ok(())
            }
            other => ipc::run(&self.spell(other)),
        }
    }

    fn spell(&self, action: &Action) -> String {
        match action {
            Action::Launch {
                command, workspace, ..
            } => format!("exec {command}  # on {workspace}"),
            Action::WorkspaceToMonitor { workspace, monitor } => {
                format!("workspace {} output {}", named(workspace), quote(monitor))
            }
            Action::Group { tabs, .. } => format!("# {} as tabs", tabs.join(", ")),
            Action::Arrange { workspace, .. } => format!("# tile workspace {workspace}"),
            other => command(other).unwrap_or_default(),
        }
    }

    fn command(&self) -> &'static str {
        "swaymsg"
    }

    fn events(&self) -> std::io::Result<Box<dyn Events>> {
        ipc::subscribe()
    }

    fn checks(&self, _config: &Config) -> Vec<Check> {
        match self.version() {
            Err(e) => vec![Check::new("sway", Status::Fail, e.to_string())],
            Ok(version) => vec![
                Check::new("sway", Status::Ok, version),
                Check::new(
                    "layout",
                    Status::Ok,
                    "containers are put back as they were, tabbed and stacked ones as tabs",
                ),
            ],
        }
    }

    fn startup(&self, binary: &str, max_age: &str) -> String {
        format!(
            "# in ~/.config/sway/config\n\
             exec {binary} restore --max-age {max_age}\n\
             exec {binary} watch\n"
        )
    }
}

#[derive(Deserialize)]
struct OutputReply {
    id: i64,
    name: String,
    make: Option<String>,
    model: Option<String>,
    serial: Option<String>,
    #[serde(default)]
    active: bool,
    scale: Option<f32>,
    transform: Option<String>,
    current_workspace: Option<String>,
    current_mode: Option<Mode>,
    #[serde(default)]
    focused: bool,
    rect: tree::Rect,
}

#[derive(Deserialize)]
struct Mode {
    width: u32,
    height: u32,
}

impl OutputReply {
    fn output(self) -> Option<Output> {
        let mode = self.current_mode.filter(|_| self.active)?;
        // What a monitor that says nothing about itself is called.
        let known = |s: Option<String>| s.filter(|s| s != "Unknown").unwrap_or_default();
        Some(Output {
            id: self.id as i32,
            name: self.name,
            width: mode.width,
            height: mode.height,
            transform: turned(self.transform.as_deref().unwrap_or_default()),
            active_workspace: self.current_workspace.map(workspace),
            special: None,
            focused: self.focused,
            make: known(self.make),
            model: known(self.model),
            serial: known(self.serial),
            scale: self.scale.filter(|s| *s > 0.0).unwrap_or(1.0),
            x: self.rect.x,
            y: self.rect.y,
            reserved: [0; 4],
        })
    }
}

fn workspace(name: String) -> WorkspaceRef {
    let number: String = name.chars().take_while(char::is_ascii_digit).collect();
    WorkspaceRef::new(number.parse().unwrap_or(0), name)
}

/// `normal`, `90`, `flipped-270`, as the numbers Wayland has for them.
fn turned(transform: &str) -> u32 {
    let (flipped, angle) = match transform.strip_prefix("flipped") {
        Some(rest) => (4, rest.trim_start_matches('-')),
        None => (0, transform),
    };
    flipped + angle.parse::<u32>().unwrap_or(0) / 90
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launched_window_is_placed_by_its_process() {
        let g = Geometry {
            at: [100, 80],
            size: [800, 600],
        };
        assert_eq!(
            rules(42, "name:mail", Some(&g), true, Some("hyprwake-3")),
            [
                "assign [pid=42] workspace \"mail\"",
                "for_window [pid=42] \"floating enable, resize set 800 px 600 px, \
                 move absolute position 100 px 80 px, \
                 move --no-auto-back-and-forth container to workspace \\\"mail\\\", \
                 sticky enable, mark --add hyprwake-3\"",
            ]
        );
        assert_eq!(
            rules(42, "special:special", None, false, None),
            ["for_window [pid=42] \"move scratchpad\""]
        );
    }

    #[test]
    fn a_workspace_moves_behind_the_one_in_front() {
        let root = tree::tests::recorded();
        let moved = move_workspace(&root, "3", "HEADLESS-1").unwrap();
        let steps: Vec<&str> = moved.split("; ").collect();
        assert!(steps[0].ends_with("move workspace to output \"HEADLESS-1\""));
        assert_eq!(steps[1], "workspace --no-auto-back-and-forth \"2\"");
        assert!(steps[2].ends_with("focus"), "{moved}");
        assert_eq!(move_workspace(&root, "3", "HEADLESS-2"), None);
        assert_eq!(move_workspace(&root, "8", "HEADLESS-1"), None);
    }

    #[test]
    fn outputs_are_known_by_what_they_say() {
        let reply = r#"{"id":4,"name":"DP-1","make":"Dell","model":"U2720Q","serial":"Unknown",
            "active":true,"scale":2.0,"transform":"flipped-90","current_workspace":"3:web",
            "current_mode":{"width":3840,"height":2160,"refresh":60000},"focused":true,
            "rect":{"x":1280,"y":0,"width":1920,"height":1080}}"#;
        let reply: OutputReply = serde_json::from_str(reply).unwrap();
        let o = reply.output().unwrap();
        assert_eq!((o.x, o.width, o.scale, o.transform), (1280, 3840, 2.0, 5));
        assert!(o.serial.is_empty());
        assert_eq!(o.active_workspace.unwrap().selector(), "name:3:web");
        assert_eq!(
            [turned("normal"), turned("270"), turned("flipped")],
            [0, 3, 4]
        );
    }

    #[test]
    fn quoting_keeps_separators_and_quotes() {
        assert_eq!(quote(r#"a; "b\" c"#), r#""a; \"b\\\" c""#);
    }
}
