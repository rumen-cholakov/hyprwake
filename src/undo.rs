//! What was closed lately, as a session that can be reopened.

use crate::compositor::Window;
use crate::history;
use crate::session::{Session, SessionClient};
use chrono::{DateTime, Utc};
use std::collections::HashSet;
use std::path::Path;

/// Windows recorded under `name` since `since` in this run of the
/// compositor that are not open now, as they were last seen.
///
/// Told apart by address, which is exact while the compositor runs: a window
/// that only moved, or changed its title, is still the same one.
pub fn closed_since(
    history_dir: &Path,
    name: &str,
    instance: &str,
    live: &[Window],
    since: DateTime<Utc>,
) -> Option<Session> {
    let mut seen: HashSet<(String, String)> = live
        .iter()
        .map(|w| (w.address.clone(), w.class.clone()))
        .collect();
    let mut closed: Vec<SessionClient> = Vec::new();
    let mut newest: Option<Session> = None;
    for session in history::since(history_dir, name, since) {
        if session.instance.as_deref() != Some(instance) {
            continue;
        }
        for client in &session.clients {
            if !client.address.is_empty()
                && seen.insert((client.address.clone(), client.class.clone()))
            {
                closed.push(client.clone());
            }
        }
        newest.get_or_insert(session);
    }
    if closed.is_empty() {
        return None;
    }
    // A window its program would have reopened by itself: not any more, if
    // the one that started the program is still open.
    for i in 0..closed.len() {
        let starts = |c: &SessionClient| c.launch.spawn && c.launch.argv == closed[i].launch.argv;
        if !closed[i].launch.spawn && !closed.iter().any(starts) {
            closed[i].launch.spawn = true;
        }
    }
    let newest = newest?;
    Some(Session {
        name: "undo".to_string(),
        created_at: since,
        clients: closed,
        // Where you are looking now is where you want to stay, and the
        // trees were of windows that are not all being reopened.
        monitors: vec![],
        workspaces: vec![],
        browser_profiles: vec![],
        background: vec![],
        ..newest
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::testing::session_with;
    use crate::workspace::WorkspaceRef;
    use chrono::Duration;

    fn window(class: &str, address: &str) -> Window {
        Window {
            address: address.into(),
            class: class.into(),
            initial_class: class.into(),
            title: String::new(),
            initial_title: String::new(),
            workspace: WorkspaceRef::new(1, "1"),
            monitor: 0,
            at: [0, 0],
            size: [0, 0],
            floating: false,
            pinned: false,
            fullscreen: 0,
            focus_history_id: 0,
            pid: 1,
            mapped: true,
            grouped: vec![],
            visible: true,
            tags: vec![],
        }
    }

    fn recorded(dir: &Path, minutes_ago: i64, windows: &[(&str, &str)], spawn: bool) {
        let classes: Vec<&str> = windows.iter().map(|w| w.0).collect();
        let mut s = session_with("latest", &classes);
        s.instance = Some("now".into());
        s.created_at = Utc::now() - Duration::minutes(minutes_ago);
        for (c, w) in s.clients.iter_mut().zip(windows) {
            c.address = w.1.into();
            c.launch.spawn = spawn;
        }
        history::record(&s, dir, 14).unwrap();
    }

    fn undo(dir: &Path, live: &[Window], instance: &str) -> Vec<String> {
        let since = Utc::now() - Duration::minutes(10);
        closed_since(dir, "latest", instance, live, since)
            .map(|s| s.clients.into_iter().map(|c| c.address).collect())
            .unwrap_or_default()
    }

    #[test]
    fn what_was_closed_in_the_last_minutes_comes_back_once() {
        let dir = tempfile::tempdir().unwrap();
        // Closed long ago; standing at the start of the window; closed since.
        recorded(
            dir.path(),
            60,
            &[("a", "0x1"), ("b", "0x2"), ("old", "0x9")],
            true,
        );
        recorded(dir.path(), 20, &[("a", "0x1"), ("b", "0x2")], true);
        recorded(dir.path(), 5, &[("a", "0x1"), ("c", "0x3")], true);
        recorded(dir.path(), 1, &[("a", "0x1")], true);
        let live = [window("a", "0x1")];
        assert_eq!(undo(dir.path(), &live, "now"), ["0x3", "0x2"]);
        assert!(undo(dir.path(), &live, "another login").is_empty());
    }

    #[test]
    fn a_second_window_of_a_running_program_is_launched_again() {
        let dir = tempfile::tempdir().unwrap();
        recorded(
            dir.path(),
            5,
            &[("chrome", "0x1"), ("chrome", "0x2")],
            false,
        );
        let since = Utc::now() - Duration::minutes(10);
        let live = [window("chrome", "0x1")];
        let s = closed_since(dir.path(), "latest", "now", &live, since).unwrap();
        assert_eq!(s.clients.len(), 1);
        assert!(s.clients[0].launch.spawn);
    }
}
