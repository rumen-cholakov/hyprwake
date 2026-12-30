//! Contexts: a session of some workspaces, opened and closed as one.
//!
//! A context is an ordinary session file with a scope. One saved with a
//! project directory is a template as well: paths under it, and under the
//! home directory, are stored as `{project}` and `{home}`, and filled in
//! wherever it is opened — another checkout, another machine.

use crate::compositor::Action;
use crate::hyprctl::{HyprClient, HyprctlClient};
use crate::logging::log;
use crate::session::{LayoutNode, Session};
use crate::workspace::WorkspaceRef;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const FILE: &str = "context";

/// Whether `text` names this workspace: `3`, `mail`, `name:mail`,
/// `special:magic`.
pub fn names(workspace: &WorkspaceRef, text: &str) -> bool {
    workspace.selector() == text || workspace.name == text
}

/// What of `session` is on these workspaces.
pub fn scoped(mut session: Session, workspaces: &[String]) -> Session {
    let within = |w: &WorkspaceRef| workspaces.iter().any(|name| names(w, name));
    let mut moved_to: HashMap<usize, usize> = HashMap::new();
    let mut clients = Vec::new();
    for (i, client) in session.clients.into_iter().enumerate() {
        if within(&client.workspace) {
            moved_to.insert(i, clients.len());
            clients.push(client);
        }
    }
    session.workspaces.retain(|w| within(&w.workspace));
    for w in &mut session.workspaces {
        w.layout = w.layout.take().and_then(|t| renumbered(t, &moved_to));
        for column in &mut w.columns {
            for client in &mut column.clients {
                *client = moved_to.get(client).copied().unwrap_or(*client);
            }
        }
    }
    // Opening it should not send every other monitor somewhere.
    for m in &mut session.monitors {
        if !m.active_workspace.as_ref().is_some_and(within) {
            m.active_workspace = None;
        }
    }
    session
        .browser_profiles
        .retain(|p| workspaces.contains(&p.workspace));
    // The first window of a program outside the scope is not there to
    // reopen the ones inside it.
    for i in 0..clients.len() {
        let argv = &clients[i].launch.argv;
        let started = clients
            .iter()
            .any(|c| c.launch.spawn && c.launch.argv == *argv);
        if !started && session.browser_profiles.is_empty() {
            clients[i].launch.spawn = true;
        }
    }
    session.scope = workspaces.to_vec();
    session.clients = clients;
    session
}

fn renumbered(node: LayoutNode, moved_to: &HashMap<usize, usize>) -> Option<LayoutNode> {
    Some(match node {
        LayoutNode::Leaf { client } => LayoutNode::Leaf {
            client: *moved_to.get(&client)?,
        },
        LayoutNode::Split { axis, ratio, a, b } => LayoutNode::Split {
            axis,
            ratio,
            a: Box::new(renumbered(*a, moved_to)?),
            b: Box::new(renumbered(*b, moved_to)?),
        },
    })
}

/// Live windows a session's own are to be looked for among: those in its
/// scope, or all of them.
pub fn within_scope<'a>(session: &Session, live: &'a [HyprClient]) -> Vec<&'a HyprClient> {
    live.iter()
        .filter(|w| {
            session.scope.is_empty() || session.scope.iter().any(|name| names(&w.workspace, name))
        })
        .collect()
}

// ── Templates ──────────────────────────────────────────────────────────────

/// `text` with every occurrence of the path `from` replaced, where it is a
/// whole path or the start of one: `/home/me/app` is not in
/// `/home/me/apple`.
fn replace_path(text: &str, from: &str, to: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(from) {
        let after = &rest[i + from.len()..];
        let whole = !after
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'));
        out.push_str(&rest[..i]);
        out.push_str(if whole { to } else { from });
        rest = after;
    }
    out + rest
}

/// Store paths under `project` and `home` as variables.
pub fn into_template(mut session: Session, project: &Path, home: &Path) -> Session {
    let (project, home) = (project.display().to_string(), home.display().to_string());
    for client in &mut session.clients {
        for arg in &mut client.launch.argv {
            *arg = replace_path(arg, &project, "{project}");
            *arg = replace_path(arg, &home, "{home}");
        }
    }
    session.project = Some(replace_path(&project, &home, "{home}"));
    session
}

/// Fill a template's variables in, for `project` or else the directory it
/// was made from. A session that is no template is left alone, whatever its
/// command lines look like.
pub fn expand(mut session: Session, project: Option<&Path>, home: &Path) -> Session {
    let Some(made_from) = session.project.take() else {
        return session;
    };
    let home = home.display().to_string();
    let project = project
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| made_from.replace("{home}", &home));
    for client in &mut session.clients {
        for arg in &mut client.launch.argv {
            *arg = arg.replace("{project}", &project).replace("{home}", &home);
        }
    }
    session
}

// ── The context that is open ───────────────────────────────────────────────

pub fn current(state_dir: &Path) -> Option<String> {
    let name = std::fs::read_to_string(state_dir.join(FILE)).ok()?;
    Some(name.trim().to_string()).filter(|n| !n.is_empty())
}

pub fn set_current(state_dir: &Path, name: Option<&str>) {
    let path: PathBuf = state_dir.join(FILE);
    let done = match name {
        Some(name) => crate::storage::private_dir(state_dir)
            .and_then(|()| crate::storage::replace(&path, name.as_bytes())),
        None => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    };
    if let Err(e) = done {
        log(format!("context: could not note which is open: {e}"));
    }
}

// ── Closing ────────────────────────────────────────────────────────────────

/// Ask windows to close, as their close button would, and wait for them.
/// Returns the classes of those still there: a program with something
/// unsaved asks about it, and that is for you to answer.
pub fn close(
    hyprctl: &dyn HyprctlClient,
    windows: &[&HyprClient],
    patience: Duration,
) -> Vec<String> {
    for w in windows {
        let asked = hyprctl.perform(&Action::Close {
            window: w.address.clone(),
        });
        if let Err(e) = asked {
            log(format!("close {}: {e}", w.class));
        }
    }
    let deadline = Instant::now() + patience;
    loop {
        let open: HashSet<String> = match hyprctl.get_clients() {
            Ok(live) => live.into_iter().map(|w| w.address).collect(),
            Err(_) => return vec![],
        };
        let left: Vec<String> = windows
            .iter()
            .filter(|w| open.contains(&w.address))
            .map(|w| w.class.clone())
            .collect();
        if left.is_empty() || Instant::now() >= deadline {
            return left;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::{leaf, node};
    use crate::session::testing::session_with;
    use crate::session::{Axis, Workspace};

    fn on(session: &mut Session, places: &[i32]) {
        for (c, id) in session.clients.iter_mut().zip(places) {
            c.workspace = WorkspaceRef::new(*id, id.to_string());
        }
    }

    #[test]
    fn a_scope_keeps_its_windows_and_their_tree() {
        let mut s = session_with("thesis", &["mail", "foot", "code"]);
        on(&mut s, &[1, 3, 3]);
        s.workspaces = vec![Workspace {
            workspace: WorkspaceRef::new(3, "3"),
            monitor: "eDP-1".into(),
            layout: Some(node(Axis::Horizontal, 0.5, leaf(1), leaf(2))),
            columns: vec![],
            layout_kind: Some("dwindle".into()),
            layout_confidence: Some(1.0),
        }];
        let s = scoped(s, &["3".to_string()]);
        let classes: Vec<&str> = s.clients.iter().map(|c| c.class.as_str()).collect();
        assert_eq!(classes, ["foot", "code"]);
        assert_eq!(
            crate::layout::leaves(s.workspaces[0].layout.as_ref().unwrap()),
            [0, 1]
        );
        assert_eq!(s.scope, ["3"]);
    }

    #[test]
    fn a_window_whose_program_started_outside_the_scope_is_launched() {
        let mut s = session_with("web", &["chrome", "chrome"]);
        on(&mut s, &[1, 2]);
        s.clients[1].launch.spawn = false;
        assert!(scoped(s, &["2".to_string()]).clients[0].launch.spawn);
    }

    #[test]
    fn a_template_follows_its_project_and_home() {
        let mut s = session_with("dev", &["foot"]);
        s.clients[0].launch.argv = vec![
            "foot".into(),
            "--working-directory=/home/ann/Work/app/src".into(),
            "/home/ann/Work/apple".into(),
        ];
        let t = into_template(s, Path::new("/home/ann/Work/app"), Path::new("/home/ann"));
        assert_eq!(
            t.clients[0].launch.argv[1..],
            ["--working-directory={project}/src", "{home}/Work/apple"]
        );
        let there = Path::new("/home/bob");
        let same = expand(t.clone(), None, there);
        assert_eq!(
            same.clients[0].launch.argv[1..],
            [
                "--working-directory=/home/bob/Work/app/src",
                "/home/bob/Work/apple"
            ]
        );
        let other = expand(t, Some(Path::new("/srv/app2")), there);
        assert_eq!(
            other.clients[0].launch.argv[1],
            "--working-directory=/srv/app2/src"
        );
    }

    #[test]
    fn braces_in_an_ordinary_session_are_left_alone() {
        let mut s = session_with("latest", &["foot"]);
        s.clients[0].launch.argv = vec!["echo".into(), "{project}".into()];
        let s = expand(s, Some(Path::new("/x")), Path::new("/home/ann"));
        assert_eq!(s.clients[0].launch.argv[1], "{project}");
    }
}
