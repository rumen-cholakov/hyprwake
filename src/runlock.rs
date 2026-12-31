//! One restore at a time, and a way for the watcher to see one running.
//!
//! The boot hook and a restore by hand could otherwise both launch every
//! window, and the watcher would save the half-restored desktop in between.
//! An advisory lock the kernel drops with the process: a restore that is
//! killed leaves nothing stale behind.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::Duration;

const FILE: &str = "restore.lock";

/// Held for the length of a restore.
#[derive(Debug)]
pub struct RestoreLock(#[allow(dead_code)] File);

fn open(state_dir: &Path) -> std::io::Result<File> {
    crate::storage::private_dir(state_dir)?;
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state_dir.join(FILE))
}

/// Claim the lock, or `None` when another restore holds it.
///
/// Tried for a moment: the watcher looking whether a restore is running
/// holds it for an instant itself, and that must not stop one.
pub fn acquire(state_dir: &Path) -> std::io::Result<Option<RestoreLock>> {
    let file = open(state_dir)?;
    for _ in 0..20 {
        match file.try_lock() {
            Ok(()) => return Ok(Some(RestoreLock(file))),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    Ok(None)
}

/// Whether a restore is running right now.
pub fn in_progress(state_dir: &Path) -> bool {
    state_dir.join(FILE).exists()
        && open(state_dir)
            .is_ok_and(|f| matches!(f.try_lock_shared(), Err(TryLockError::WouldBlock)))
}

const HOLD: &str = "hold-saves";

/// Tell the watcher to save nothing for a while: every window is about to be
/// closed on purpose, by something that has saved them already. It runs out
/// by itself, in case the shutdown it was for never comes.
pub fn hold_saves(state_dir: &Path, seconds: u64) -> std::io::Result<()> {
    let until = chrono::Utc::now().timestamp() + seconds as i64;
    crate::storage::private_dir(state_dir)?;
    crate::storage::replace(&state_dir.join(HOLD), until.to_string().as_bytes())
}

pub fn saves_held(state_dir: &Path) -> bool {
    std::fs::read_to_string(state_dir.join(HOLD))
        .ok()
        .and_then(|t| t.trim().parse::<i64>().ok())
        .is_some_and(|until| chrono::Utc::now().timestamp() < until)
}

/// Whether the desktop is in between two states, neither worth recording:
/// being put back by a restore, or being closed by `close --all`.
pub fn unsettled(state_dir: &Path) -> bool {
    in_progress(state_dir) || saves_held(state_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_runs_out() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!saves_held(dir.path()));
        hold_saves(dir.path(), 60).unwrap();
        assert!(saves_held(dir.path()));
        assert!(unsettled(dir.path()));
        hold_saves(dir.path(), 0).unwrap();
        assert!(!saves_held(dir.path()));
    }

    #[test]
    fn a_second_restore_waits_its_turn_and_the_watcher_can_tell() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!in_progress(dir.path()));
        let held = acquire(dir.path()).unwrap().expect("free");
        assert!(acquire(dir.path()).unwrap().is_none());
        assert!(in_progress(dir.path()));
        drop(held);
        // A process another test is just starting shares this one's files
        // until it runs its own program.
        let free = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            !in_progress(dir.path())
        });
        assert!(free);
        assert!(acquire(dir.path()).unwrap().is_some());
    }
}
