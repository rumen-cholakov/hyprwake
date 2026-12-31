//! Keeping the saved session fresh: a systemd timer, a polling daemon, and
//! an event-driven watcher.
//!
//! The watcher is the one to prefer. The compositor publishes layout changes
//! as they happen, so a save can follow the last change by a couple of seconds
//! instead of arriving up to a minute late — while staying idle when nothing
//! moves.

use crate::awaited::{self, Watched};
use crate::compositor::{current, Happening};
use crate::config::Config;
use crate::hooks::{self, Event};
use crate::logging::log;
use crate::save::{perform_save, write_guarded, SaveOptions, SaveOutcome};
use crate::session::{autosave_name_now, list_autosave_sessions, load_session, rotate_autosaves};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SERVICE_NAME: &str = "hyprwake-autosave.service";
const TIMER_NAME: &str = "hyprwake-autosave.timer";

// ── When to save (pure, unit-tested) ───────────────────────────────────────

/// Decides when the watcher next has something to do.
///
/// Pure: time comes in as an argument. The watcher sleeps until
/// [`next`](Self::next) or an event, whichever is first, so an idle desktop
/// costs nothing.
pub struct Schedule {
    quiet: Duration,
    recheck: Option<Duration>,
    /// The last event not yet saved.
    pending: Option<Instant>,
    /// When the desktop last matched the snapshot, on the wall clock: up to
    /// the first event since the last save that was accepted.
    intact_until: Option<DateTime<Utc>>,
    /// A refused save is tried again here: if the windows are still gone,
    /// you closed them.
    retry: Option<Instant>,
    checked: Instant,
    /// The last time a monitor came or went.
    monitors: Option<Instant>,
    /// A restore is running, and this is when to see whether it is done.
    held: Option<Instant>,
}

/// How often to look whether a restore is done. What it put back is saved at
/// once: if the session ends in the seconds after, that is the snapshot to
/// have.
const RESTORE_POLL: Duration = Duration::from_millis(500);

/// How long monitors get to settle: a dock announces its own one at a time.
const MONITORS_SETTLE: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Another set of monitors is attached, and has settled.
    Monitors,
    /// The desktop changed and has settled.
    Settled,
    /// Nothing was announced, but a resize never is.
    Recheck,
}

impl Schedule {
    pub fn new(quiet: Duration, recheck: Duration, now: Instant) -> Self {
        Self {
            quiet,
            recheck: (!recheck.is_zero()).then_some(recheck),
            pending: None,
            intact_until: None,
            retry: None,
            checked: now,
            monitors: None,
            held: None,
        }
    }

    pub fn on_event(&mut self, now: Instant, wall: DateTime<Utc>) {
        self.pending = Some(now);
        self.intact_until.get_or_insert(wall);
    }

    pub fn on_monitors(&mut self, now: Instant) {
        self.monitors = Some(now);
    }

    /// Not now: a restore is running.
    pub fn hold(&mut self, now: Instant) {
        self.held = Some(now + RESTORE_POLL);
    }

    pub fn intact_until(&self) -> Option<DateTime<Utc>> {
        self.intact_until
    }

    pub fn next(&self) -> Option<Instant> {
        // Nothing is saved in between: the compositor has just thrown the
        // workspaces of a detached monitor together.
        if let Some(last) = self.monitors {
            return Some(last + MONITORS_SETTLE);
        }
        if let Some(at) = self.held {
            return Some(at);
        }
        if let Some(last) = self.pending {
            return Some(last + self.quiet);
        }
        let recheck = self.recheck.map(|r| self.checked + r);
        match (self.retry, recheck) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn due(&mut self, now: Instant) -> Option<Due> {
        if self.next().is_none_or(|at| now < at) {
            return None;
        }
        if self.monitors.take().is_some() {
            // What moved is then saved, as any other change.
            self.pending = Some(now);
            return Some(Due::Monitors);
        }
        let held = self.held.take().is_some();
        let settled =
            self.pending.take().is_some() || held || self.retry.is_some_and(|at| now >= at);
        self.checked = now;
        Some(if settled { Due::Settled } else { Due::Recheck })
    }

    /// The snapshot on disk now matches the desktop.
    pub fn accepted(&mut self) {
        self.intact_until = None;
        self.retry = None;
    }

    pub fn refused(&mut self, now: Instant, window: Duration) {
        self.retry = Some(now + window);
    }
}

// ── Run loops ──────────────────────────────────────────────────────────────

/// Save whenever the layout settles. Runs until the compositor goes away.
///
/// Holds the watcher lock for its lifetime, so starting a watcher when one is
/// already running is refused rather than doubled up. `replace` stops the
/// running one first, which is what an upgrade wants.
pub fn watch(
    name: &str,
    sessions_dir: &Path,
    config: &Config,
    replace: bool,
) -> std::io::Result<()> {
    let _lock = crate::watchlock::acquire(
        &crate::logging::state_dir(),
        replace,
        &crate::watchlock::is_live_hyprwake,
    )
    .map_err(|e| match e {
        crate::watchlock::LockError::Io(e) => e,
        // AddrInUse lets the caller tell "one is already running" -- which is
        // success for anything making sure the watcher is up -- apart from a
        // real failure to start.
        other => std::io::Error::new(std::io::ErrorKind::AddrInUse, other.to_string()),
    })?;

    crate::storage::clear_leftovers(sessions_dir);
    let mut events = current().events()?;
    log(format!("watch: following {}", current().name()));
    // Announced only once the lock is held and the socket is open, so the
    // message is never a claim about a watcher that did not start.
    println!("Watching for layout changes; saving '{name}' when things settle.");

    // Resizing a tiled window or moving a split emits no event at all, so
    // the layout recorded at the last save can go stale with nothing to say
    // so. A slow, quiet re-check catches it, writing only when the desktop
    // actually differs from what was saved.
    let mut schedule = Schedule::new(
        Duration::from_millis(config.general.debounce_ms),
        Duration::from_secs(config.general.recheck_secs),
        Instant::now(),
    );
    // What happened before the first event is known to nobody, such as while
    // a watcher that died was away. Not at a login: until the restore had its
    // turn, what is stored is better than what is open.
    match crate::session::load_session(name, sessions_dir) {
        Ok(stored) if stored.instance != current().instance() => {
            if current().after_a_crash() {
                recover(&stored, config);
            }
        }
        _ => schedule.on_event(Instant::now(), Utc::now()),
    }
    let mut watched = Watched::default();
    let mut look = Some(Instant::now());
    loop {
        let wait = [schedule.next(), look]
            .into_iter()
            .flatten()
            .min()
            .map(|at| at.saturating_duration_since(Instant::now()));
        if wait != Some(Duration::ZERO) {
            match events.next(wait)? {
                Happening::Layout => {
                    schedule.on_event(Instant::now(), Utc::now());
                    look.get_or_insert(Instant::now() + LOOK_AFTER);
                }
                Happening::Outputs if config.monitors.hotplug => {
                    schedule.on_monitors(Instant::now());
                }
                Happening::Outputs | Happening::Nothing => {}
                Happening::Ending | Happening::Gone => {
                    log("watch: the compositor is ending, and so is this");
                    return Ok(());
                }
            }
        }
        if look.is_some_and(|at| at <= Instant::now()) {
            look = None;
            observe(&mut watched);
        }
        if let Some(due) = schedule.due(Instant::now()) {
            if due == Due::Settled && config.restore.follow_restarts && follow(&mut watched) {
                // Moving them back is a change that will settle in its turn.
                schedule.on_event(Instant::now(), Utc::now());
                continue;
            }
            tick(due, &mut schedule, name, sessions_dir, config);
        }
    }
}

/// A login restores through its hook or your compositor's configuration. What
/// comes back after a crash runs neither.
fn recover(stored: &crate::session::Session, config: &Config) {
    let lost = crate::text::count(stored.clients.len(), "window");
    if !config.restore.after_crash {
        crate::notify::send(
            &format!("{} crashed", current().name()),
            &format!(
                "The session it had, {lost}, is kept. To bring it back: \
                 hyprwake restore --reason crash"
            ),
        );
        return;
    }
    log(format!("watch: restoring {lost} after a crash"));
    let restore = std::env::current_exe().and_then(|hyprwake| {
        std::process::Command::new(hyprwake)
            .args(["restore", "--reason", "crash", "--", &stored.name])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    });
    match restore {
        // It says itself how it went.
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(e) => log(format!("watch: could not restore: {e}")),
    }
}

/// How long after a change to look at the windows: once for the many events
/// that one change is made of.
const LOOK_AFTER: Duration = Duration::from_millis(150);

/// See which windows came and went, and place those a restore still waits
/// for.
fn observe(watched: &mut Watched) {
    let state = crate::logging::state_dir();
    // While a restore runs, what comes is its own to place.
    if crate::runlock::unsettled(&state) {
        return;
    }
    if let Ok(live) = current().windows() {
        watched.look(&live, Utc::now());
        awaited::place_late(watched, current(), &live, &state, Utc::now());
    }
}

/// Put the windows of a program that restarted itself back. Whether there
/// were any.
fn follow(watched: &mut Watched) -> bool {
    if crate::runlock::unsettled(&crate::logging::state_dir()) {
        return false;
    }
    let live = current().windows().unwrap_or_default();
    awaited::place_restarted(watched, current(), &live) > 0
}

/// Save because something is due, and tell the schedule how it went.
fn tick(due: Due, schedule: &mut Schedule, name: &str, sessions_dir: &Path, config: &Config) {
    // A desktop being put back is not one to record. The end of the restore
    // is noticed here rather than announced, so keep looking.
    if crate::runlock::unsettled(&crate::logging::state_dir()) {
        if due == Due::Monitors {
            schedule.on_monitors(Instant::now());
        } else {
            schedule.hold(Instant::now());
        }
        return;
    }
    if due == Due::Monitors {
        crate::hotplug::rearrange(current(), name, sessions_dir, config);
        return;
    }
    let opts = SaveOptions {
        only_if_changed: true,
        intact_until: schedule.intact_until(),
        ..Default::default()
    };
    match save_now(name, sessions_dir, config, &opts) {
        Some(SaveOutcome::RefusedDrop { .. }) => schedule.refused(
            Instant::now(),
            Duration::from_secs(config.general.save_drop_window_secs.max(1) as u64),
        ),
        Some(SaveOutcome::Saved(n)) => {
            if due == Due::Recheck {
                log(format!("recheck: desktop changed, {n} windows"));
            }
            schedule.accepted();
        }
        Some(SaveOutcome::Unchanged(_)) => schedule.accepted(),
        // Nothing open, or no compositor to ask: the desktop on disk is
        // still the last whole one.
        Some(SaveOutcome::RefusedEmpty { .. }) | None => {}
    }
}

/// Save on a fixed interval. Simpler than [`watch`] and independent of the
/// event socket, at the cost of a stale window between ticks.
pub fn poll_daemon(name: &str, sessions_dir: &Path, config: &Config) -> ! {
    let interval = Duration::from_secs(config.general.save_interval_secs.max(1));
    log(format!("daemon: saving '{name}' every {interval:?}"));
    let mut intact_until = None;
    loop {
        if !crate::runlock::unsettled(&crate::logging::state_dir()) {
            let opts = SaveOptions {
                only_if_changed: true,
                intact_until,
                ..Default::default()
            };
            if let Some(SaveOutcome::Saved(_) | SaveOutcome::Unchanged(_)) =
                save_now(name, sessions_dir, config, &opts)
            {
                intact_until = Some(Utc::now());
            }
        }
        std::thread::sleep(interval);
    }
}

/// Save, or log why not. The outcome is `None` when there was none.
fn save_now(
    name: &str,
    sessions_dir: &Path,
    config: &Config,
    opts: &SaveOptions,
) -> Option<SaveOutcome> {
    let process = crate::process::RealProcessInfo;
    let vars = [("SESSION", name)];
    if hooks::run(&config.hooks, Event::PreSave, &vars).is_err() {
        return None;
    }
    match perform_save(name, sessions_dir, config, current(), &process, opts) {
        Ok(outcome) => {
            if matches!(outcome, SaveOutcome::Saved(_)) {
                let _ = hooks::run(&config.hooks, Event::PostSave, &vars);
            }
            Some(outcome)
        }
        Err(e) => {
            log(format!("autosave failed: {e}"));
            None
        }
    }
}

/// One timestamped snapshot plus rotation, for the systemd timer.
///
/// Every autosave has a name of its own, so it is judged against the newest
/// one before it: a timer that fires during a logout must not leave an empty
/// snapshot as the newest, which is the one a restore falls back on.
pub fn run_once(sessions_dir: &Path, config: &Config) -> Result<(usize, usize), String> {
    let process = crate::process::RealProcessInfo;
    let session =
        crate::capture::capture_session(&autosave_name_now(), current(), &process, config)
            .map_err(|e| e.to_string())?;
    store_autosave(session, sessions_dir, config)
}

fn store_autosave(
    session: crate::session::Session,
    sessions_dir: &Path,
    config: &Config,
) -> Result<(usize, usize), String> {
    if session.clients.is_empty() {
        log("autosave skipped: nothing is open");
        return Ok((0, 0));
    }
    let newest = list_autosave_sessions(sessions_dir)
        .map_err(|e| e.to_string())?
        .first()
        .and_then(|s| load_session(&s.name, sessions_dir).ok());
    let outcome = write_guarded(
        session,
        newest,
        sessions_dir,
        config,
        &SaveOptions::default(),
    )
    .map_err(|e| e.to_string())?;
    let saved = match outcome {
        SaveOutcome::Saved(n) | SaveOutcome::Unchanged(n) => n,
        SaveOutcome::RefusedEmpty { .. } | SaveOutcome::RefusedDrop { .. } => 0,
    };
    let pruned = rotate_autosaves(sessions_dir, config.general.autosave_retain)
        .map_err(|e| e.to_string())?;
    Ok((saved, pruned))
}

// ── systemd timer ──────────────────────────────────────────────────────────

fn binary_path() -> String {
    which::which("hyprwake")
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "hyprwake".to_string())
}

fn service_content() -> String {
    format!(
        "[Unit]\n\
         Description=hyprwake session autosave\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart={} autosave --now\n",
        binary_path()
    )
}

fn timer_content() -> String {
    "[Unit]\n\
     Description=hyprwake session autosave timer\n\
     \n\
     [Timer]\n\
     OnUnitActiveSec=10min\n\
     OnBootSec=1min\n\
     \n\
     [Install]\n\
     WantedBy=timers.target\n"
        .to_string()
}

pub fn install(systemd_dir: &Path) -> std::io::Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(systemd_dir)?;
    if which::which("hyprwake").is_err() {
        eprintln!(
            "hyprwake: not on PATH; edit {}/{SERVICE_NAME} to use an absolute path.",
            systemd_dir.display()
        );
    }
    let service_path = systemd_dir.join(SERVICE_NAME);
    let timer_path = systemd_dir.join(TIMER_NAME);
    std::fs::write(&service_path, service_content())?;
    std::fs::write(&timer_path, timer_content())?;
    Ok((service_path, timer_path))
}

pub fn uninstall(systemd_dir: &Path) -> std::io::Result<()> {
    // Only when there is something to disable: a timer that was never
    // installed here may still be a real unit somewhere else on the system.
    if systemd_dir.join(TIMER_NAME).exists() {
        let _ = crate::systemd::user(&["disable", "--now", TIMER_NAME]);
    }
    for name in [TIMER_NAME, SERVICE_NAME] {
        let path = systemd_dir.join(name);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

pub fn is_installed(systemd_dir: &Path) -> bool {
    systemd_dir.join(TIMER_NAME).exists()
}

pub fn is_active() -> bool {
    crate::systemd::user(&["is-active", "--quiet", TIMER_NAME])
}

pub fn is_enabled() -> bool {
    crate::systemd::user(&["is-enabled", "--quiet", TIMER_NAME])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn a_save_waits_for_quiet_and_a_burst_makes_one() {
        let t0 = Instant::now();
        let mut s = Schedule::new(MS(100), Duration::ZERO, t0);
        assert_eq!(s.next(), None, "an idle watcher sleeps until an event");
        for offset in [0, 40, 80] {
            s.on_event(t0 + MS(offset), Utc::now());
            assert_eq!(s.due(t0 + MS(offset + 10)), None);
        }
        assert_eq!(s.next(), Some(t0 + MS(180)));
        assert_eq!(s.due(t0 + MS(180)), Some(Due::Settled));
        assert_eq!(s.due(t0 + MS(400)), None, "firing consumes the burst");
    }

    #[test]
    fn a_recheck_comes_round_only_when_nothing_else_did() {
        let t0 = Instant::now();
        let mut s = Schedule::new(MS(10), MS(1000), t0);
        assert_eq!(s.next(), Some(t0 + MS(1000)));
        s.on_event(t0 + MS(900), Utc::now());
        assert_eq!(s.due(t0 + MS(910)), Some(Due::Settled));
        assert_eq!(s.next(), Some(t0 + MS(1910)));
        assert_eq!(s.due(t0 + MS(1910)), Some(Due::Recheck));
    }

    #[test]
    fn a_refused_save_remembers_when_the_desktop_was_whole_and_is_retried() {
        let t0 = Instant::now();
        let whole = Utc::now();
        let mut s = Schedule::new(MS(10), Duration::ZERO, t0);
        s.on_event(t0, whole);
        s.on_event(t0 + MS(5), whole + chrono::Duration::seconds(9));
        assert_eq!(s.due(t0 + MS(15)), Some(Due::Settled));
        assert_eq!(s.intact_until(), Some(whole), "the first of the burst");
        s.refused(t0 + MS(15), MS(500));
        s.on_event(t0 + MS(100), whole + chrono::Duration::seconds(30));
        assert_eq!(s.intact_until(), Some(whole), "still not accepted since");
        assert_eq!(s.due(t0 + MS(110)), Some(Due::Settled));
        s.refused(t0 + MS(110), MS(500));
        assert_eq!(s.due(t0 + MS(610)), Some(Due::Settled), "the retry");
        s.accepted();
        assert_eq!((s.next(), s.intact_until()), (None, None));
    }

    #[test]
    fn what_a_restore_put_back_is_saved_as_soon_as_it_is_done() {
        let t0 = Instant::now();
        let mut s = Schedule::new(MS(3000), Duration::ZERO, t0);
        s.on_event(t0, Utc::now());
        assert_eq!(s.due(t0 + MS(3000)), Some(Due::Settled));
        s.hold(t0 + MS(3000));
        s.on_event(t0 + MS(3400), Utc::now());
        assert_eq!(s.due(t0 + MS(3400)), None);
        assert_eq!(s.due(t0 + MS(3500)), Some(Due::Settled));
        s.accepted();
        assert_eq!(s.next(), None);
    }

    #[test]
    fn a_dock_is_waited_out_and_nothing_is_saved_meanwhile() {
        let t0 = Instant::now();
        let mut s = Schedule::new(MS(10), Duration::ZERO, t0);
        s.on_monitors(t0);
        s.on_event(t0, Utc::now());
        s.on_monitors(t0 + MS(700));
        assert_eq!(s.due(t0 + MS(1600)), None);
        assert_eq!(s.due(t0 + MS(2200)), Some(Due::Monitors));
        assert_eq!(s.due(t0 + MS(2210)), Some(Due::Settled));
    }

    /// Autosaves are named by the minute, so the guard that compares a save
    /// with the one it replaces used to find nothing to compare with.
    #[test]
    fn an_autosave_during_a_logout_does_not_become_the_newest() {
        use crate::session::testing::session_with;
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let store = |stamp: &str, classes: &[&str]| {
            let name = format!("autosave-20261222T{stamp}");
            store_autosave(session_with(&name, classes), dir.path(), &config).unwrap()
        };
        assert_eq!(store("120000", &["a", "b", "c", "d"]).0, 4);
        assert_eq!(store("120001", &[]).0, 0);
        assert_eq!(store("120002", &["a"]).0, 0);
        let kept = list_autosave_sessions(dir.path()).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].client_count, 4);
    }

    #[test]
    fn timer_units_are_written_and_removed() {
        let dir = TempDir::new().unwrap();
        assert!(!is_installed(dir.path()));
        let (service, timer) = install(dir.path()).unwrap();
        assert!(service.exists() && timer.exists());
        assert!(is_installed(dir.path()));

        let unit = std::fs::read_to_string(&service).unwrap();
        assert!(unit.contains("autosave --now"));
        assert!(std::fs::read_to_string(&timer)
            .unwrap()
            .contains("OnUnitActiveSec=10min"));

        let _ = crate::systemd::take_calls();
        uninstall(dir.path()).unwrap();
        assert!(!is_installed(dir.path()));
        assert!(!service.exists());
        assert_eq!(
            crate::systemd::take_calls(),
            vec![vec!["disable", "--now", TIMER_NAME]]
        );
    }

    #[test]
    fn uninstalling_when_nothing_is_installed_is_fine() {
        let _ = crate::systemd::take_calls();
        let dir = TempDir::new().unwrap();
        assert!(uninstall(dir.path()).is_ok());
        assert!(
            crate::systemd::take_calls().is_empty(),
            "a timer never installed here must not be disabled elsewhere"
        );
    }
}
