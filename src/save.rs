//! The save operation, with the guard that makes unattended saving safe.

use crate::capture::{capture_session, CaptureError};
use crate::compositor::Compositor;
use crate::config::Config;
use crate::logging::log;
use crate::process::ProcessInfoProvider;
use crate::session::{
    is_kept_automatically, load_session, save_session, Session, SessionError, PREVIOUS,
};
use chrono::{DateTime, Utc};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("capture failed: {0}")]
    Capture(#[from] CaptureError),
    #[error("storage failed: {0}")]
    Storage(#[from] SessionError),
}

#[derive(Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Session written, with the number of windows it holds.
    Saved(usize),
    /// The snapshot on disk already says this, so it was left alone.
    Unchanged(usize),
    /// Nothing was open and a populated session already existed, so the old
    /// one was kept.
    RefusedEmpty { kept: usize },
    /// Most of the session had just disappeared, so the old one was kept.
    RefusedDrop { kept: usize, captured: usize },
}

#[derive(Debug, Default, Clone)]
pub struct SaveOptions {
    /// Write whatever is open, even over a fuller snapshot.
    pub force: bool,
    /// Leave the file alone when the desktop is as it was last saved.
    pub only_if_changed: bool,
    /// The session is ending: a window already gone was closed by that, not
    /// by you, so a snapshot that still has it is the better one.
    pub ending: bool,
    /// When the desktop was last known to match the snapshot on disk. The
    /// watcher knows: until the first event of the burst it is reacting to.
    /// Without it, only the snapshot's own age says anything.
    pub intact_until: Option<DateTime<Utc>>,
}

/// How long an unchanged desktop goes without being written again. Its age
/// is what `restore --max-age` judges, and a desktop left alone for a week
/// is a week-old arrangement but not a week-old session.
const REFRESH: chrono::Duration = chrono::Duration::hours(1);

/// Capture the desktop and write it to `name`.
///
/// A save that finds no windows never overwrites a populated session. Logout
/// and reboot flows close every window before the session ends, and a
/// periodic save landing in that gap would otherwise replace the last good
/// snapshot with an empty one — exactly when it is needed most.
pub fn perform_save(
    name: &str,
    sessions_dir: &Path,
    config: &Config,
    desktop: &dyn Compositor,
    process: &dyn ProcessInfoProvider,
    opts: &SaveOptions,
) -> Result<SaveOutcome, SaveError> {
    let session = capture_session(name, desktop, process, config)?;
    let previous = load_session(name, sessions_dir).ok();
    write_guarded(session, previous, sessions_dir, config, opts)
}

/// Whether two snapshots describe the same desktop: everything but when
/// they were taken and by what.
fn same_desktop(a: &Session, b: &Session) -> bool {
    let shape = |s: &Session| {
        serde_json::json!({
            "instance": s.instance,
            "monitors": s.monitors,
            "workspaces": s.workspaces,
            "clients": s.clients,
            "browser_profiles": s.browser_profiles,
            "background": s.background,
        })
    };
    shape(a) == shape(b)
}

/// Storage half of [`perform_save`], separated so the guard can be tested
/// without a compositor. `previous` is the snapshot this one would replace,
/// or — for a timestamped autosave, which replaces none — the newest one of
/// its kind.
pub fn write_guarded(
    session: Session,
    previous: Option<Session>,
    sessions_dir: &Path,
    config: &Config,
    opts: &SaveOptions,
) -> Result<SaveOutcome, SaveError> {
    let captured = session.clients.len();
    let previous = previous.filter(|p| !p.clients.is_empty());

    if let Some(previous) = previous.as_ref().filter(|_| !opts.force) {
        let kept = previous.clients.len();
        if captured == 0 {
            log(format!(
                "save skipped: kept previous session ({kept} windows), refusing empty save"
            ));
            return Ok(SaveOutcome::RefusedEmpty { kept });
        }
        // Whichever login it is from: one that ends before its first save
        // was over in seconds, and what the last one left is still the
        // desktop to come back to.
        if opts.ending && captured < kept {
            log(format!(
                "save skipped: {captured} of {kept} windows left as the session ends; \
                 the snapshot that has them all stays"
            ));
            return Ok(SaveOutcome::RefusedDrop { kept, captured });
        }
        // What an earlier login left is not collapsing now; it is set aside
        // below instead of being guarded.
        let same_login = previous.instance.is_none() || previous.instance == session.instance;
        // A desktop that lost most of its windows moments after it was whole
        // is being torn down, not rearranged. Saving then would replace a
        // good session with a half-empty one -- which is what a restore or a
        // logout looks like in progress.
        let whole = opts
            .intact_until
            .map_or(previous.created_at, |t| t.max(previous.created_at));
        let age = (Utc::now() - whole).num_seconds();
        let collapsed = (captured as f64) < kept as f64 * config.general.save_drop_fraction;
        if same_login && collapsed && age < config.general.save_drop_window_secs {
            log(format!(
                "save skipped: {captured} of {kept} windows left {age}s after they were all \
                 open, refusing to record a collapsing session"
            ));
            return Ok(SaveOutcome::RefusedDrop { kept, captured });
        }
        if opts.only_if_changed
            && previous.name == session.name
            && Utc::now() - previous.created_at < REFRESH
            && same_desktop(previous, &session)
        {
            return Ok(SaveOutcome::Unchanged(captured));
        }
    }

    // The first save of a login lands on what the last one left. That is the
    // desktop to go back to if the restore was refused, failed, or has not
    // run yet, so it is set aside before it is replaced.
    if let Some(previous) = previous.filter(|p| {
        p.name == session.name
            && p.name == config.general.default_session
            && session.instance.is_some()
            && p.instance != session.instance
    }) {
        let windows = previous.clients.len();
        let kept = Session {
            name: PREVIOUS.to_string(),
            ..previous
        };
        save_session(&kept, sessions_dir)?;
        log(format!(
            "kept the last login's session as '{PREVIOUS}' ({windows} windows)"
        ));
    }

    save_session(&session, sessions_dir)?;
    log(format!("saved {captured} windows as '{}'", session.name));
    if config.history.days > 0 && !is_kept_automatically(&session.name) {
        let dir = crate::history::dir_for(sessions_dir);
        if let Err(e) = crate::history::record(&session, &dir, config.history.days) {
            log(format!("history: not recorded: {e}"));
        }
    }
    Ok(SaveOutcome::Saved(captured))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{LaunchInfo, SessionClient};
    use crate::workspace::WorkspaceRef;
    use tempfile::TempDir;

    #[test]
    fn a_recheck_writes_only_when_the_desktop_changed() {
        use crate::compositor::Window;
        use crate::hyprland::mock::MockHyprland;
        use crate::process::mock::MockProcessInfo;
        let dir = TempDir::new().unwrap();
        let window = |x: i32| Window {
            address: "0x1".into(),
            class: "foot".into(),
            initial_class: "foot".into(),
            title: "t".into(),
            initial_title: String::new(),
            workspace: WorkspaceRef::new(1, "1"),
            monitor: 0,
            at: [x, 0],
            size: [800, 600],
            floating: true,
            pinned: false,
            fullscreen: 0,
            focus_history_id: 0,
            pid: 10,
            mapped: true,
            grouped: vec![],
            visible: true,
            tags: vec![],
        };
        let mut proc = MockProcessInfo::default();
        proc.add(10, "foot", &["foot"], "/w");
        let cfg = config();
        let save = |frames| {
            let hypr = MockHyprland::new(vec![frames]);
            let opts = SaveOptions {
                only_if_changed: true,
                ..Default::default()
            };
            perform_save("latest", dir.path(), &cfg, &hypr, &proc, &opts).unwrap()
        };
        assert_eq!(save(vec![window(0)]), SaveOutcome::Saved(1));
        let first = std::fs::read_to_string(dir.path().join("latest.json")).unwrap();
        assert_eq!(
            save(vec![window(0)]),
            SaveOutcome::Unchanged(1),
            "nothing moved, nothing written"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("latest.json")).unwrap(),
            first,
            "the snapshot, timestamp included, is untouched"
        );
        assert_eq!(save(vec![window(40)]), SaveOutcome::Saved(1));
    }

    fn config() -> Config {
        toml::from_str("").unwrap()
    }

    fn save_with(s: Session, dir: &Path, cfg: &Config, opts: &SaveOptions) -> SaveOutcome {
        let previous = load_session(&s.name, dir).ok();
        write_guarded(s, previous, dir, cfg, opts).unwrap()
    }

    /// The default config and no options.
    fn guarded(s: Session, dir: &Path) -> SaveOutcome {
        save_with(s, dir, &config(), &SaveOptions::default())
    }

    fn windows(name: &str, dir: &Path) -> usize {
        load_session(name, dir).unwrap().clients.len()
    }

    fn in_login(mut s: Session, login: &str) -> Session {
        s.instance = Some(login.to_string());
        s
    }

    /// A session that claims to have been saved `secs` ago.
    fn aged(name: &str, windows: usize, secs: i64) -> Session {
        let mut s = session(name, windows);
        s.created_at = chrono::Utc::now() - chrono::Duration::seconds(secs);
        s
    }

    fn session(name: &str, windows: usize) -> Session {
        Session {
            name: name.to_string(),
            schema_version: crate::session::SCHEMA_VERSION,
            created_by: env!("CARGO_PKG_VERSION").to_string(),
            instance: None,
            scope: vec![],
            project: None,
            loaded_from: None,
            workspaces: vec![],
            created_at: Utc::now(),
            hyprland_version: "0.56.2".to_string(),
            compositor: None,
            monitors: vec![],
            clients: (0..windows)
                .map(|i| SessionClient {
                    address: String::new(),
                    class: format!("app{i}"),
                    initial_class: format!("app{i}"),
                    title: String::new(),
                    workspace: WorkspaceRef::new(1, "1"),
                    monitor: String::new(),
                    at: [0, 0],
                    size: [100, 100],
                    floating: false,
                    pinned: false,
                    fullscreen: 0,
                    focus_history_id: 0,
                    group: None,
                    group_position: None,
                    group_shown: false,
                    identity: Default::default(),
                    launch: LaunchInfo {
                        argv: vec![format!("app{i}")],
                        spawn: true,
                        provider: None,
                        provider_state: None,
                    },
                })
                .collect(),
            browser_profiles: vec![],
            background: vec![],
        }
    }

    #[test]
    fn a_populated_save_is_written() {
        let dir = TempDir::new().unwrap();
        assert_eq!(
            guarded(session("latest", 3), dir.path()),
            SaveOutcome::Saved(3)
        );
        assert_eq!(load_session("latest", dir.path()).unwrap().clients.len(), 3);
    }

    #[test]
    fn an_empty_save_never_replaces_a_populated_session() {
        let dir = TempDir::new().unwrap();
        guarded(session("latest", 4), dir.path());

        let outcome = guarded(session("latest", 0), dir.path());
        assert_eq!(outcome, SaveOutcome::RefusedEmpty { kept: 4 });
        assert_eq!(
            load_session("latest", dir.path()).unwrap().clients.len(),
            4,
            "the last good session must survive a shutdown-time empty save"
        );
    }

    #[test]
    fn an_empty_save_is_allowed_when_nothing_was_saved_before() {
        let dir = TempDir::new().unwrap();
        assert_eq!(
            guarded(session("latest", 0), dir.path()),
            SaveOutcome::Saved(0)
        );
    }

    #[test]
    fn an_empty_save_may_replace_an_empty_session() {
        let dir = TempDir::new().unwrap();
        guarded(session("latest", 0), dir.path());
        assert_eq!(
            guarded(session("latest", 0), dir.path()),
            SaveOutcome::Saved(0)
        );
    }

    #[test]
    fn a_collapsing_session_is_not_recorded() {
        // What a logout or a restore in progress looks like: most of the
        // windows gone, moments after a full snapshot.
        let dir = TempDir::new().unwrap();
        guarded(aged("latest", 6, 5), dir.path());
        assert_eq!(
            guarded(session("latest", 2), dir.path()),
            SaveOutcome::RefusedDrop {
                kept: 6,
                captured: 2
            }
        );
        assert_eq!(load_session("latest", dir.path()).unwrap().clients.len(), 6);
    }

    #[test]
    fn a_gradual_loss_is_a_real_change() {
        // The same drop, but the previous save is old: the user closed
        // things and meant it.
        let dir = TempDir::new().unwrap();
        guarded(aged("latest", 6, 600), dir.path());
        assert_eq!(
            guarded(session("latest", 2), dir.path()),
            SaveOutcome::Saved(2)
        );
    }

    #[test]
    fn a_modest_loss_is_recorded() {
        let dir = TempDir::new().unwrap();
        guarded(aged("latest", 6, 5), dir.path());
        assert_eq!(
            guarded(session("latest", 4), dir.path()),
            SaveOutcome::Saved(4),
            "closing two of six windows is ordinary use"
        );
    }

    #[test]
    fn force_writes_a_collapsing_session_anyway() {
        let dir = TempDir::new().unwrap();
        guarded(aged("latest", 6, 5), dir.path());
        assert_eq!(
            save_with(
                session("latest", 1),
                dir.path(),
                &config(),
                &SaveOptions {
                    force: true,
                    ..Default::default()
                }
            ),
            SaveOutcome::Saved(1)
        );
    }

    #[test]
    fn the_guard_can_be_turned_off() {
        let dir = TempDir::new().unwrap();
        let mut cfg = config();
        cfg.general.save_drop_fraction = 0.0;
        let none = SaveOptions::default();
        save_with(aged("latest", 6, 5), dir.path(), &cfg, &none);
        assert_eq!(
            save_with(session("latest", 1), dir.path(), &cfg, &none),
            SaveOutcome::Saved(1)
        );
    }

    #[test]
    fn the_guard_is_per_session_name() {
        let dir = TempDir::new().unwrap();
        guarded(session("work", 5), dir.path());
        // An empty "latest" must not be blocked by a populated "work".
        assert_eq!(
            guarded(session("latest", 0), dir.path()),
            SaveOutcome::Saved(0)
        );
    }

    /// The loss this was written for: a 10-window session 12 days old was
    /// refused at boot as too old, and 52 seconds later the watcher wrote a
    /// 1-window desktop over it.
    #[test]
    fn the_first_save_of_a_login_sets_the_last_one_aside() {
        let dir = TempDir::new().unwrap();
        guarded(in_login(aged("latest", 10, 1_000_000), "a"), dir.path());
        assert_eq!(
            guarded(in_login(session("latest", 1), "b"), dir.path()),
            SaveOutcome::Saved(1)
        );
        assert_eq!(windows(PREVIOUS, dir.path()), 10);
        guarded(in_login(session("latest", 2), "b"), dir.path());
        assert_eq!(windows(PREVIOUS, dir.path()), 10, "only the first save");
        assert_eq!(windows("latest", dir.path()), 2);
    }

    #[test]
    fn a_named_session_has_no_previous_login() {
        let dir = TempDir::new().unwrap();
        guarded(in_login(session("work", 5), "a"), dir.path());
        guarded(in_login(session("work", 4), "b"), dir.path());
        assert!(load_session(PREVIOUS, dir.path()).is_err());
    }

    /// A logout two hours after the last change: the snapshot is old, but the
    /// desktop was whole until a second ago.
    #[test]
    fn a_collapse_is_judged_from_when_the_desktop_was_last_whole() {
        let dir = TempDir::new().unwrap();
        guarded(aged("latest", 7, 7200), dir.path());
        let opts = SaveOptions {
            intact_until: Some(Utc::now() - chrono::Duration::seconds(4)),
            ..Default::default()
        };
        assert_eq!(
            save_with(session("latest", 2), dir.path(), &config(), &opts),
            SaveOutcome::RefusedDrop {
                kept: 7,
                captured: 2
            }
        );
        assert_eq!(windows("latest", dir.path()), 7);
    }

    #[test]
    fn a_session_that_is_ending_only_ever_gains() {
        let dir = TempDir::new().unwrap();
        guarded(aged("latest", 7, 7200), dir.path());
        let opts = SaveOptions {
            ending: true,
            ..Default::default()
        };
        let end = |n| save_with(session("latest", n), dir.path(), &config(), &opts);
        assert_eq!(
            end(6),
            SaveOutcome::RefusedDrop {
                kept: 7,
                captured: 6
            }
        );
        assert_eq!(end(7), SaveOutcome::Saved(7));
    }

    /// A reboot seconds after a restore: the session on disk is still the
    /// last login's, and most windows are gone by the time of the last save.
    #[test]
    fn a_login_that_ends_before_its_first_save_leaves_the_last_ones() {
        let dir = TempDir::new().unwrap();
        guarded(in_login(aged("latest", 11, 90), "a"), dir.path());
        let opts = SaveOptions {
            ending: true,
            ..Default::default()
        };
        let end = |n| {
            let now = in_login(session("latest", n), "b");
            save_with(now, dir.path(), &config(), &opts)
        };
        assert_eq!(
            end(2),
            SaveOutcome::RefusedDrop {
                kept: 11,
                captured: 2
            }
        );
        assert_eq!(windows("latest", dir.path()), 11);
        assert_eq!(end(11), SaveOutcome::Saved(11));
    }

    #[test]
    fn an_unchanged_desktop_is_written_again_once_its_age_would_mislead() {
        let dir = TempDir::new().unwrap();
        let opts = SaveOptions {
            only_if_changed: true,
            ..Default::default()
        };
        let again = |age| {
            guarded(aged("latest", 3, age), dir.path());
            save_with(session("latest", 3), dir.path(), &config(), &opts)
        };
        assert_eq!(again(60), SaveOutcome::Unchanged(3));
        assert_eq!(again(2 * 3600), SaveOutcome::Saved(3));
    }

    #[test]
    fn saves_are_recorded_in_history_and_kept_copies_are_not() {
        let dir = TempDir::new().unwrap();
        guarded(in_login(aged("latest", 3, 60), "a"), dir.path());
        guarded(in_login(session("latest", 2), "b"), dir.path());
        guarded(session("autosave-20260101T000000", 2), dir.path());
        let past = crate::history::dir_for(dir.path());
        assert_eq!(crate::history::entries(&past, "latest").len(), 2);
        assert!(crate::history::entries(&past, PREVIOUS).is_empty());
        assert!(crate::history::entries(&past, "autosave-20260101T000000").is_empty());
    }
}
