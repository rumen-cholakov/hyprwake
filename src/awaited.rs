//! Windows that come when nobody is waiting for them any more.
//!
//! A restore waits some seconds for its windows. A program that takes longer,
//! or that a login screen of its own holds up, opens its window wherever you
//! happen to be. And a program that restarts itself, as browsers do to
//! update, brings all its windows back to one workspace. The watcher, which
//! sees every window, puts both where they belong.

use crate::compositor::{Action, Compositor, Window};
use crate::logging::log;
use crate::matching;
use crate::restore::{needs_placement, placement};
use crate::session::SessionClient;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

const FILE: &str = "awaited.json";

/// How long after a restore a window it launched, known by its mark, is still
/// put in its place.
fn patience() -> Duration {
    Duration::minutes(5)
}

/// How long one that only looks like it is. Later, it is more likely that you
/// opened it.
fn benefit_of_the_doubt() -> Duration {
    Duration::minutes(1)
}

/// The windows a restore launched and did not see.
#[derive(Debug, Serialize, Deserialize)]
pub struct Awaited {
    instance: Option<String>,
    since: DateTime<Utc>,
    windows: Vec<Late>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Late {
    /// As it was saved, at the place it is to have now.
    pub client: SessionClient,
    /// What a window of it is marked with, where the compositor can.
    pub mark: String,
    /// The monitor its workspace belongs on, if that is attached. No window
    /// is there to hold the workspace, so the restore could not move it.
    #[serde(default)]
    pub monitor: Option<String>,
}

/// Leave word for the watcher. Nothing to wait for clears it.
pub fn leave(state_dir: &Path, instance: Option<String>, windows: Vec<Late>, now: DateTime<Utc>) {
    let path = state_dir.join(FILE);
    if windows.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    let awaited = Awaited {
        instance,
        since: now,
        windows,
    };
    let kept = serde_json::to_vec(&awaited)
        .map_err(std::io::Error::from)
        .and_then(|json| {
            crate::storage::private_dir(state_dir)?;
            crate::storage::replace(&path, &json)
        });
    if let Err(e) = kept {
        log(format!("late windows will not be placed: {e}"));
    }
}

/// What is still awaited in this run of the compositor.
fn pending(state_dir: &Path, instance: Option<&str>, now: DateTime<Utc>) -> Option<Awaited> {
    let path = state_dir.join(FILE);
    let text = std::fs::read(&path).ok()?;
    let awaited: Option<Awaited> = serde_json::from_slice(&text).ok();
    let good = awaited.filter(|a| now < a.since + patience() && a.instance.as_deref() == instance);
    if good.is_none() {
        let _ = std::fs::remove_file(path);
    }
    good
}

/// Which of `new` are awaited: pairs of a place in `late` and in `new`. By
/// their marks only, or also by what they are.
fn recognised(late: &[Late], new: &[&Window], also_alike: bool) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let marked = |window: &Window, mark: &str| {
        let mut tags = window.tags.iter();
        tags.any(|t| t.trim_end_matches('*') == mark)
    };
    for (w, window) in new.iter().enumerate() {
        let free = |l: &usize| !out.iter().any(|(taken, _)| taken == l);
        let mark = (0..late.len())
            .filter(free)
            .find(|l| marked(window, &late[*l].mark));
        out.extend(mark.map(|l| (l, w)));
    }
    if !also_alike {
        return out;
    }
    let left: Vec<usize> = (0..late.len())
        .filter(|l| !out.iter().any(|(taken, _)| taken == l))
        .collect();
    let others: Vec<usize> = (0..new.len())
        .filter(|w| !out.iter().any(|(_, taken)| taken == w))
        .collect();
    let saved: Vec<&SessionClient> = left.iter().map(|l| &late[*l].client).collect();
    let live: Vec<&Window> = others.iter().map(|w| new[*w]).collect();
    for (pair, w) in matching::pair_all(&saved, &live).into_iter().zip(others) {
        out.extend(pair.map(|(l, _)| (left[l], w)));
    }
    out
}

/// The watcher's memory of what was open.
#[derive(Default)]
pub struct Watched {
    /// What was open when last looked, if that was ever.
    open: Option<Vec<Window>>,
    /// Windows that went together with the rest of their process.
    gone: Vec<Gone>,
    /// Windows that came, and when.
    came: Vec<(Id, DateTime<Utc>)>,
}

/// Its address alone does not tell a window from the one before: Hyprland
/// has the next window where the last one to close was.
type Id = (String, i32);

fn id(window: &Window) -> Id {
    (window.address.clone(), window.pid)
}

struct Gone {
    window: Window,
    at: DateTime<Utc>,
}

/// How long a program has to be back.
fn restart() -> Duration {
    Duration::seconds(90)
}

impl Watched {
    /// Take in what is open now. Cheap enough for every event.
    pub fn look(&mut self, live: &[Window], now: DateTime<Utc>) {
        let there: HashSet<Id> = live.iter().map(id).collect();
        let before = self.open.replace(live.to_vec());
        let Some(before) = before else { return };
        let known: HashSet<Id> = before.iter().map(id).collect();
        let new = live.iter().map(id).filter(|new| !known.contains(new));
        self.came.extend(new.map(|new| (new, now)));
        let left = before.iter().filter(|w| !there.contains(&id(w)));
        self.gone.extend(left.map(|window| Gone {
            window: window.clone(),
            at: now,
        }));
        self.gone.retain(|g| now - g.at < restart());
        self.came.retain(|(came, _)| there.contains(came));
    }

    /// Of the windows that came since this was last asked, those of a program
    /// that restarted itself, each with the one it stands for.
    ///
    /// Two at least, of one process that is gone altogether, back as windows
    /// of one other process: closing a window and opening the program again
    /// somewhere else is something you do, and stays as it is.
    pub fn restarted(&mut self, live: &[Window]) -> Vec<(Window, Window)> {
        let mut out = Vec::new();
        let came = std::mem::take(&mut self.came);
        let old: HashSet<i32> = self.gone.iter().map(|g| g.window.pid).collect();
        for pid in old {
            if live.iter().any(|w| w.pid == pid) {
                continue;
            }
            let gone: Vec<&Gone> = self.gone.iter().filter(|g| g.window.pid == pid).collect();
            let class = &gone[0].window.class;
            let span = gone
                .iter()
                .map(|g| g.at)
                .max()
                .zip(gone.iter().map(|g| g.at).min());
            let Some((last, first)) = span else { continue };
            let at_once = last - first < Duration::seconds(3);
            let came_after = |w: &Window| came.iter().any(|(a, at)| *a == id(w) && *at >= last);
            let back: Vec<&Window> = live
                .iter()
                .filter(|w| w.class == *class && came_after(w))
                .collect();
            let one = back.iter().all(|w| w.pid == back[0].pid);
            if gone.len() < 2 || back.len() < 2 || !at_once || !one {
                continue;
            }
            // Titles alone: they come back on one workspace, which must not
            // count for the one that was there.
            let saved: Vec<SessionClient> = gone
                .iter()
                .map(|g| SessionClient {
                    workspace: crate::workspace::WorkspaceRef::new(0, ""),
                    ..as_saved(&g.window)
                })
                .collect();
            let saved: Vec<&SessionClient> = saved.iter().collect();
            let pairs = matching::pair_all(&saved, &back);
            out.extend(pairs.into_iter().zip(&back).filter_map(|(pair, now)| {
                let (which, basis) = pair?;
                // Not one another would do as well for.
                (basis.tied == 0).then(|| (gone[which].window.clone(), (*now).clone()))
            }));
            self.gone.retain(|g| g.window.pid != pid);
            break;
        }
        out
    }
}

fn as_saved(window: &Window) -> SessionClient {
    SessionClient {
        address: window.address.clone(),
        class: window.class.clone(),
        initial_class: window.initial_class.clone(),
        title: window.title.clone(),
        workspace: window.workspace.clone(),
        at: window.at,
        size: window.size,
        floating: window.floating,
        pinned: window.pinned,
        fullscreen: window.fullscreen,
        ..Default::default()
    }
}

/// `home` is the monitor to move its workspace to, if it is to be moved.
fn put(
    desktop: &dyn Compositor,
    saved: &SessionClient,
    window: &Window,
    home: Option<&String>,
    why: &str,
) {
    crate::restore::unmark(desktop, window);
    if !needs_placement(saved, window) {
        return;
    }
    let mut calls = placement(saved, &window.address);
    if let Some(monitor) = home {
        let to_its_monitor = Action::WorkspaceToMonitor {
            workspace: saved.workspace.selector(),
            monitor: monitor.clone(),
        };
        // Once the window is there to hold it, and before a position on it.
        calls.insert(1, to_its_monitor);
    }
    for call in calls {
        if let Err(e) = desktop.perform(&call) {
            log(format!("{why} {} could not be placed: {e}", saved.class));
        }
    }
    log(format!(
        "{why} {} is back on workspace {}",
        saved.class,
        saved.workspace.selector()
    ));
}

/// The workspaces that exist: with a window on them, or shown.
fn in_use(desktop: &dyn Compositor, live: &[Window]) -> HashSet<String> {
    let shown = desktop.outputs().unwrap_or_default();
    let shown = shown.into_iter().filter_map(|o| o.active_workspace);
    let held = live.iter().map(|w| w.workspace.clone());
    held.chain(shown).map(|w| w.selector()).collect()
}

/// Place what came late from a restore, at once.
pub fn place_late(
    watched: &mut Watched,
    desktop: &dyn Compositor,
    live: &[Window],
    state_dir: &Path,
    now: DateTime<Utc>,
) {
    let came = &mut watched.came;
    if came.is_empty() {
        return;
    }
    let instance = desktop.instance();
    if let Some(awaited) = pending(state_dir, instance.as_deref(), now) {
        let new: Vec<&Window> = live
            .iter()
            .filter(|w| came.iter().any(|(a, _)| *a == id(w)))
            .collect();
        let also_alike = now < awaited.since + benefit_of_the_doubt();
        let found = recognised(&awaited.windows, &new, also_alike);
        let mut opened: HashSet<String> = in_use(desktop, live);
        for (late, window) in &found {
            let Late {
                client, monitor, ..
            } = &awaited.windows[*late];
            // A workspace in use by now is where you want it.
            let opens = opened.insert(client.workspace.selector());
            let home = monitor.as_ref().filter(|_| opens);
            put(desktop, client, new[*window], home, "late:");
        }
        if !found.is_empty() {
            let placed: HashSet<Id> = found.iter().map(|(_, w)| id(new[*w])).collect();
            came.retain(|(a, _)| !placed.contains(a));
            let left = awaited.windows.into_iter().enumerate();
            let left = left.filter(|(i, _)| !found.iter().any(|(l, _)| l == i));
            let left: Vec<Late> = left.map(|(_, late)| late).collect();
            leave(state_dir, instance, left, awaited.since);
        }
    }
}

/// Place what a program that restarted itself brought back, once its windows
/// have all come and have their titles. Returns how many there were.
pub fn place_restarted(watched: &mut Watched, desktop: &dyn Compositor, live: &[Window]) -> usize {
    let back = watched.restarted(live);
    for (old, new) in &back {
        put(desktop, &as_saved(old), new, None, "restarted:");
    }
    back.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::WorkspaceRef;

    fn window(address: &str, class: &str, title: &str, workspace: i32, pid: i32) -> Window {
        let json = serde_json::json!({
            "address": address, "class": class, "initialClass": class, "title": title,
            "workspace": { "id": workspace, "name": workspace.to_string() },
            "at": [0, 0], "size": [10, 10], "pid": pid,
        });
        serde_json::from_value(json).unwrap()
    }

    fn late(class: &str, workspace: i32, mark: &str) -> Late {
        let mut client = as_saved(&window("", class, "", workspace, 0));
        client.workspace = WorkspaceRef::new(workspace, workspace.to_string());
        Late {
            client,
            mark: mark.into(),
            monitor: None,
        }
    }

    fn browser(pid: i32, workspaces: [i32; 3]) -> Vec<Window> {
        let titles = ["News - Web", "Mail - Web", "Docs - Web"];
        (0..3)
            .map(|n| {
                let address = format!("{pid}-{n}");
                window(&address, "web", titles[n], workspaces[n], pid)
            })
            .collect()
    }

    fn after(steps: &[&[Window]]) -> Vec<(String, i32)> {
        let (mut watched, start) = (Watched::default(), Utc::now());
        for (n, live) in steps.iter().enumerate() {
            watched.look(live, start + Duration::seconds(n as i64));
        }
        let mut back: Vec<(String, i32)> = watched
            .restarted(steps.last().unwrap())
            .into_iter()
            .map(|(old, new)| (new.address, old.workspace.id))
            .collect();
        back.sort();
        back
    }

    #[test]
    fn a_program_that_restarts_itself_has_its_windows_told_apart_by_title() {
        let term = window("t", "foot", "x", 1, 7);
        let with = |mut windows: Vec<Window>| {
            windows.push(term.clone());
            windows
        };
        let before = with(browser(10, [2, 3, 4]));
        let gone = with(vec![]);
        let back = with(browser(20, [1, 1, 1]));
        assert_eq!(
            after(&[&before, &gone, &back]),
            [("20-0".into(), 2), ("20-1".into(), 3), ("20-2".into(), 4)]
        );
    }

    #[test]
    fn a_window_where_a_closed_one_was_is_another_one() {
        // All of it between two looks, and with the same addresses.
        let before = browser(10, [2, 3, 4]);
        let mut back = browser(20, [1, 1, 1]);
        for (now, then) in back.iter_mut().zip(before.iter().rev()) {
            now.address = then.address.clone();
        }
        let placed = after(&[&before, &back]);
        assert_eq!(
            placed,
            [("10-0".into(), 4), ("10-1".into(), 3), ("10-2".into(), 2)]
        );
    }

    #[test]
    fn what_you_close_and_open_yourself_is_left_alone() {
        let all = browser(10, [2, 3, 4]);
        let one_back = browser(20, [1, 1, 1])[..1].to_vec();
        assert_eq!(after(&[&all, &[], &one_back]), [], "one window only");
        let still_there = [&all[..1], &browser(20, [1, 1, 1])].concat();
        assert_eq!(after(&[&all, &all[..1], &still_there]), []);
        let slowly: [&[Window]; 6] = [
            &all,
            &all[..2],
            &all[..2],
            &all[..2],
            &all[..2],
            &browser(20, [1, 1, 1]),
        ];
        assert_eq!(after(&slowly), [], "not closed at once");
    }

    #[test]
    fn a_late_window_is_known_by_its_mark_and_else_by_its_class() {
        let waiting = [
            late("code", 3, "hyprwake-1"),
            late("code", 4, "hyprwake-2"),
            late("mpv", 5, "hyprwake-3"),
        ];
        let mut marked = window("0x1", "code", "", 1, 5);
        marked.tags = vec!["hyprwake-2*".into()];
        let other = window("0x2", "mpv", "", 1, 6);
        let stranger = window("0x3", "foot", "", 1, 8);
        let mut found = recognised(&waiting, &[&stranger, &other, &marked], true);
        found.sort();
        assert_eq!(found, [(1, 2), (2, 1)]);
        let later = recognised(&waiting, &[&stranger, &other, &marked], false);
        assert_eq!(later, [(1, 2)], "after a while, by its mark alone");
    }

    #[test]
    fn what_is_awaited_runs_out_and_belongs_to_one_login() {
        let dir = tempfile::TempDir::new().unwrap();
        let now = Utc::now();
        let here = |instance, at| pending(dir.path(), Some(instance), at).map(|a| a.windows.len());
        let wait = || leave(dir.path(), Some("a".into()), vec![late("mpv", 5, "m")], now);
        wait();
        assert_eq!(here("a", now), Some(1));
        assert_eq!(here("b", now), None);
        wait();
        assert_eq!(here("a", now + Duration::minutes(6)), None);
        assert_eq!(here("a", now), None, "it is forgotten then");
    }
}
