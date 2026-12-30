//! Workspaces follow their monitors when one is attached or detached.
//!
//! Hyprland moves the workspaces of a monitor that goes away to one that is
//! left. When it comes back, what was on it is a matter of record: history
//! has the last desktop these same monitors were part of.

use crate::compositor::Action;
use crate::config::{Config, MonitorProfile};
use crate::history;
use crate::hyprctl::{HyprMonitor, HyprctlClient};
use crate::logging::log;
use crate::restore::{prepare, workspace_monitors, RestoreOptions};
use crate::session::{load_session, Monitor, Session};
use crate::topology;
use std::collections::BTreeMap;
use std::path::Path;

/// What makes two monitors the same one, across ports where that is known.
fn identity(name: &str, make: &str, model: &str, serial: &str) -> String {
    if make.is_empty() && model.is_empty() && serial.is_empty() {
        name.to_string()
    } else {
        format!("{make} {model} {serial}")
    }
}

fn saved_set(monitors: &[Monitor]) -> Vec<String> {
    let mut set: Vec<String> = monitors
        .iter()
        .map(|m| identity(&m.name, &m.make, &m.model, &m.serial))
        .collect();
    set.sort();
    set
}

fn live_set(monitors: &[HyprMonitor]) -> Vec<String> {
    let mut set: Vec<String> = monitors
        .iter()
        .map(|m| identity(&m.name, &m.make, &m.model, &m.serial))
        .collect();
    set.sort();
    set
}

/// Whether a profile's monitors are exactly the ones attached.
fn applies(profile: &MonitorProfile, live: &[HyprMonitor]) -> bool {
    let is = |wanted: &String, m: &HyprMonitor| {
        m.name == *wanted || identity(&m.name, &m.make, &m.model, &m.serial).contains(wanted)
    };
    profile.monitors.len() == live.len()
        && profile
            .monitors
            .iter()
            .all(|w| live.iter().any(|m| is(w, m)))
        && live
            .iter()
            .all(|m| profile.monitors.iter().any(|w| is(w, m)))
}

/// Put the desktop back the way it was with the monitors attached now.
pub fn rearrange(hyprctl: &dyn HyprctlClient, name: &str, sessions_dir: &Path, config: &Config) {
    let monitors = match hyprctl.get_monitors() {
        Ok(monitors) if !monitors.is_empty() => monitors,
        Ok(_) => return,
        Err(e) => return log(format!("hotplug: {e}")),
    };
    let profile = config
        .monitors
        .profiles
        .iter()
        .find(|p| applies(p, &monitors));
    if let Some(profile) = profile {
        return follow_profile(hyprctl, profile, sessions_dir, config);
    }
    let set = live_set(&monitors);
    let seen = history::newest(
        &history::dir_for(sessions_dir),
        |r| r.name == name,
        |s| saved_set(&s.monitors) == set,
    );
    match seen {
        Some(session) => {
            let moved = put_back(hyprctl, &session, &monitors);
            log(format!(
                "hotplug: {} attached; {moved} workspaces moved back to how they were {}",
                set.join(" + "),
                crate::text::ago(session.created_at)
            ));
        }
        None => log(format!(
            "hotplug: {} not seen together before; nothing to go by",
            set.join(" + ")
        )),
    }
}

fn follow_profile(
    hyprctl: &dyn HyprctlClient,
    profile: &MonitorProfile,
    sessions_dir: &Path,
    config: &Config,
) {
    let opts = RestoreOptions {
        layout_only: true,
        ..Default::default()
    };
    let done = load_session(&profile.session, sessions_dir)
        .map_err(|e| e.to_string())
        .and_then(|s| prepare(&s, hyprctl, config, &opts).map_err(|e| e.to_string()))
        .map(|prepared| prepared.run(hyprctl, config, &opts));
    match done {
        Ok(report) => log(format!(
            "hotplug: arranged by '{}': {} moved, {} already there",
            profile.session, report.placed, report.already_open
        )),
        Err(e) => log(format!("hotplug: '{}': {e}", profile.session)),
    }
}

/// Send each workspace that has windows to the monitor it was on in
/// `session`. Returns how many had to move.
fn put_back(hyprctl: &dyn HyprctlClient, session: &Session, live: &[HyprMonitor]) -> usize {
    let on: BTreeMap<String, i32> = hyprctl
        .get_clients()
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.is_restorable() && !c.workspace.is_special())
        .map(|c| (c.workspace.selector(), c.monitor))
        .collect();
    let mut moved = 0;
    for (workspace, saved) in workspace_monitors(session) {
        let record = session.monitors.iter().find(|m| m.name == saved);
        let target = topology::identify(&saved, record, live).map(|(m, _)| m);
        let (Some(target), Some(current)) = (target, on.get(&workspace)) else {
            continue;
        };
        if target.id == *current {
            continue;
        }
        match hyprctl.perform(&Action::WorkspaceToMonitor {
            workspace: workspace.clone(),
            monitor: target.name.clone(),
        }) {
            Ok(()) => moved += 1,
            Err(e) => log(format!("hotplug: workspace {workspace}: {e}")),
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hyprctl::mock::MockHyprctl;
    use crate::session::testing::session_with;
    use crate::topology::tests::{monitors, saved};
    use crate::workspace::WorkspaceRef;

    /// Two windows, on workspace 1 of the panel and 3 of the Dell.
    fn docked() -> Session {
        let mut s = session_with("latest", &["foot", "code"]);
        s.monitors = monitors("docked").iter().map(saved).collect();
        s.clients[0].monitor = "eDP-1".into();
        s.clients[1].monitor = "DP-1".into();
        s.clients[1].workspace = WorkspaceRef::new(3, "3");
        s
    }

    fn desktop(live: Vec<HyprMonitor>, on: i32) -> MockHyprctl {
        let mut windows = crate::diff::as_desktop(&docked());
        for w in &mut windows {
            w.monitor = on;
        }
        let mut hypr = MockHyprctl::new(vec![windows]);
        hypr.monitors = live;
        hypr
    }

    #[test]
    fn a_monitor_that_comes_back_gets_its_workspaces_back() {
        let dir = tempfile::tempdir().unwrap();
        history::record(&docked(), &history::dir_for(dir.path()), 14).unwrap();
        // On another port this time: known by what it is.
        let live = monitors("docked-elsewhere");
        let panel = live.iter().find(|m| m.name == "eDP-1").unwrap().id;
        let hypr = desktop(live, panel);
        rearrange(&hypr, "latest", dir.path(), &Config::default());
        assert_eq!(
            hypr.calls(),
            ["hl.dsp.workspace.move({ workspace = '3', monitor = 'DP-2' })"]
        );
    }

    #[test]
    fn monitors_never_seen_together_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        history::record(&docked(), &history::dir_for(dir.path()), 14).unwrap();
        let hypr = desktop(monitors("other-dock"), 0);
        rearrange(&hypr, "latest", dir.path(), &Config::default());
        assert!(hypr.calls().is_empty(), "{:?}", hypr.calls());
    }

    #[test]
    fn a_profile_needs_all_of_its_monitors_and_no_other() {
        let docked = monitors("docked");
        let named = |names: &[&str]| MonitorProfile {
            monitors: names.iter().map(|n| n.to_string()).collect(),
            session: "work".into(),
        };
        assert!(applies(&named(&["eDP-1", "Dell"]), &docked));
        assert!(!applies(&named(&["eDP-1"]), &docked));
        assert!(!applies(&named(&["eDP-1", "Dell"]), &monitors("laptop")));
    }
}
