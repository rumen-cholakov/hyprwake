//! Other people's programs, run for a bounded time.
//!
//! Hooks, id commands and external providers all run during a save, and the
//! watcher saves unattended: whatever a program does, it must not take the
//! watcher with it.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The program was still running, or still writing, when its time was up. It
/// has been stopped.
#[derive(Debug, PartialEq, Eq)]
pub struct TimedOut;

/// Make `command` the leader of a group, so that it can be stopped together
/// with everything it started. Everything below expects this.
pub fn contained(command: &mut Command) -> &mut Command {
    command.process_group(0)
}

fn stop(child: &mut Child) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .stderr(Stdio::null())
        .status();
    // Should there be no `kill` to run.
    let _ = child.kill();
    let _ = child.wait();
}

/// Wait for `child` to finish, and stop it if it has not by `deadline`.
pub fn wait(child: &mut Child, deadline: Instant) -> Result<ExitStatus, TimedOut> {
    let mut pause = Duration::from_millis(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(50));
            }
            _ => {
                stop(child);
                return Err(TimedOut);
            }
        }
    }
}

/// Everything `child` prints, up to `limit` bytes, and how it ended.
pub fn output(
    child: &mut Child,
    limit: u64,
    timeout: Duration,
) -> Result<(ExitStatus, String), TimedOut> {
    let deadline = Instant::now() + timeout;
    let stdout = child.stdout.take();
    let (tx, rx) = mpsc::channel();
    // Read on another thread: a program that never closes its output cannot
    // be waited for on this one.
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(stdout) = stdout {
            let _ = stdout.take(limit).read_to_string(&mut text);
        }
        let _ = tx.send(text);
    });
    let Ok(text) = rx.recv_timeout(timeout) else {
        stop(child);
        return Err(TimedOut);
    };
    // Having said all it will is not having finished.
    Ok((wait(child, deadline)?, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Child {
        contained(Command::new("sh").args(["-c", script]))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }

    #[test]
    fn output_and_status_come_back() {
        let limit = Duration::from_secs(20);
        let (status, text) = output(&mut sh("echo hello; exit 3"), 1000, limit).unwrap();
        assert_eq!((status.code(), text.as_str()), (Some(3), "hello\n"));
        let (_, text) = output(&mut sh("echo hello"), 3, limit).unwrap();
        assert_eq!(text, "hel");
    }

    #[test]
    fn a_program_that_goes_on_after_closing_its_output_is_stopped() {
        let start = Instant::now();
        let mut child = sh("echo done; exec >&-; sleep 30");
        let result = output(&mut child, 1000, Duration::from_millis(200));
        assert_eq!(result, Err(TimedOut));
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn what_it_started_is_stopped_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("late");
        let mut child = sh(&format!("(sleep 1; touch {}) & wait", file.display()));
        let deadline = Instant::now() + Duration::from_millis(100);
        assert_eq!(wait(&mut child, deadline), Err(TimedOut));
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!file.exists());
    }
}
