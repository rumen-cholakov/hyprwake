//! Waiting for the program `uwsm-app` hands its work to.
//!
//! It runs as a unit of its own, started by the first `uwsm-app`. Right after a
//! login there is none yet, and each `uwsm-app` that does not find its pipes
//! restarts it. A restore starts many at once: systemd refuses the sixth
//! restart in ten seconds, and that program is not started at all.

use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::time::{Duration, Instant};

const UNIT: &str = "wayland-wm-app-daemon.service";
const PIPES: [&str; 2] = ["uwsm-app-daemon-in", "uwsm-app-daemon-out"];

/// Long enough for a busy login; after that, programs are started without it.
const PATIENCE: Duration = Duration::from_secs(10);

/// Whether `uwsm-app` can be used now, having started what it needs.
pub fn ready() -> bool {
    let Some(dir) = dirs::runtime_dir() else {
        return false;
    };
    let start = || crate::systemd::user(&["start", "--no-block", UNIT]);
    let ready = ready_in(&dir, start, PATIENCE);
    if !ready {
        crate::logging::log(format!(
            "{UNIT} did not start; programs are started without uwsm-app"
        ));
    }
    ready
}

fn ready_in(dir: &Path, start: impl FnOnce() -> bool, patience: Duration) -> bool {
    let there = || {
        PIPES
            .iter()
            .all(|pipe| std::fs::metadata(dir.join(pipe)).is_ok_and(|m| m.file_type().is_fifo()))
    };
    if there() {
        return true;
    }
    if !start() {
        return false;
    }
    let until = Instant::now() + patience;
    while !there() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_started_once_and_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let short = Duration::from_millis(120);
        assert!(!ready_in(dir.path(), || false, PATIENCE), "no such unit");
        assert!(!ready_in(dir.path(), || true, short), "it never came");
        // A file of that name is not a pipe.
        std::fs::write(dir.path().join(PIPES[0]), "").unwrap();
        assert!(!ready_in(dir.path(), || true, short));
        std::fs::remove_file(dir.path().join(PIPES[0])).unwrap();
        let make = || {
            let mut mkfifo = std::process::Command::new("mkfifo");
            mkfifo.args(PIPES.map(|p| dir.path().join(p)));
            mkfifo.status().is_ok_and(|s| s.success())
        };
        assert!(ready_in(dir.path(), make, PATIENCE));
        let again = || panic!("it runs already");
        assert!(ready_in(dir.path(), again, PATIENCE));
    }
}
