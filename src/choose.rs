//! Which stored session a restore means.

use crate::logging::log;
use crate::session::{list_autosave_sessions, load_session, Session, SessionError, PREVIOUS};
use chrono::Duration;
use std::path::Path;

/// Why a restore is running. Hooks see it, and an unattended one behaves
/// differently: it respects `--skip-next` and vetoes, and reports by
/// notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Boot,
    Crash,
    Manual,
    Update,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Reason::Boot => "boot",
            Reason::Crash => "crash",
            Reason::Manual => "manual",
            Reason::Update => "update",
        }
    }

    pub fn unattended(self) -> bool {
        self != Reason::Manual
    }
}

/// The session to restore, and what to say when it is not simply the one
/// asked for.
#[derive(Debug)]
pub struct Choice {
    pub session: Session,
    pub note: Option<String>,
}

/// Pick the session called `name`, or the best stand-in for it.
///
/// `instance` is the running compositor. The watcher may well have saved
/// this login's near-empty desktop before an unattended restore gets to run;
/// what was saved then is not what to restore, and the desktop it replaced
/// was kept as [`PREVIOUS`].
pub fn session(
    name: &str,
    reason: Reason,
    is_default: bool,
    instance: Option<&str>,
    dir: &Path,
) -> Result<Choice, SessionError> {
    let found = load_session(name, dir);
    let from_now = |s: &Session| s.instance.is_some() && s.instance.as_deref() == instance;
    if let Ok(session) = &found {
        if reason.unattended() && is_default && from_now(session) {
            if let Ok(previous) = load_session(PREVIOUS, dir) {
                if !from_now(&previous) && previous.clients.len() > session.clients.len() {
                    return Ok(Choice {
                        note: Some(format!(
                            "'{name}' was already saved over since login; restoring \
                             '{PREVIOUS}', the desktop before it."
                        )),
                        session: previous,
                    });
                }
            }
        }
    }
    match found {
        Ok(session) => Ok(Choice {
            session,
            note: None,
        }),
        // The newest autosave with something in it, which is what an
        // unattended restore usually wants.
        Err(SessionError::NotFound(_)) if is_default => list_autosave_sessions(dir)?
            .iter()
            .filter(|s| s.client_count > 0)
            .find_map(|s| load_session(&s.name, dir).ok())
            .map(|session| Choice {
                note: Some(format!(
                    "No '{name}' session; falling back to '{}'.",
                    session.name
                )),
                session,
            })
            .ok_or_else(|| SessionError::NotFound(name.to_string())),
        Err(e) => Err(e),
    }
}

/// Why a session is too old to restore unattended, or `None` when it is not.
pub fn too_old(session: &Session, limit: Duration) -> Option<String> {
    let age = chrono::Utc::now() - session.created_at;
    (age > limit).then(|| {
        let line = format!(
            "'{}' was saved {} ({}), longer ago than the limit of {}",
            session.name,
            crate::text::ago(session.created_at),
            crate::text::local(session.created_at),
            crate::text::age(limit),
        );
        log(format!("restore refused: {line}"));
        line
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::save_session;
    use crate::session::testing::session_with;
    use tempfile::TempDir;

    fn store(dir: &TempDir, name: &str, classes: &[&str], instance: &str) {
        let mut s = session_with(name, classes);
        s.instance = Some(instance.to_string());
        save_session(&s, dir.path()).unwrap();
    }

    fn chosen(dir: &TempDir, reason: Reason) -> String {
        session("latest", reason, true, Some("now"), dir.path())
            .unwrap()
            .session
            .name
    }

    #[test]
    fn a_boot_restore_looks_past_what_this_login_already_saved() {
        let dir = TempDir::new().unwrap();
        store(&dir, "latest", &["foot"], "now");
        store(&dir, PREVIOUS, &["foot", "code", "mpv"], "before");
        assert_eq!(chosen(&dir, Reason::Boot), PREVIOUS);
        assert_eq!(chosen(&dir, Reason::Manual), "latest", "asked for by name");
    }

    #[test]
    fn the_last_logins_own_snapshot_needs_no_stand_in() {
        let dir = TempDir::new().unwrap();
        store(&dir, "latest", &["foot"], "before");
        store(&dir, PREVIOUS, &["foot", "code"], "long before");
        assert_eq!(chosen(&dir, Reason::Boot), "latest");
    }

    #[test]
    fn an_empty_autosave_is_not_fallen_back_on() {
        let dir = TempDir::new().unwrap();
        store(&dir, "autosave-20261221T120000", &["foot"], "before");
        store(&dir, "autosave-20261221T130000", &[], "before");
        assert_eq!(chosen(&dir, Reason::Boot), "autosave-20261221T120000");
        assert!(matches!(
            session("wrok", Reason::Manual, false, None, dir.path()),
            Err(SessionError::NotFound(_))
        ));
    }
}
