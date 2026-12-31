//! `hyprwake resume-with -- <command>`: a program says itself how it wants to
//! be reopened.
//!
//! What it says holds while it runs, and is kept where a reboot clears it. The
//! next save puts it into the session.

use crate::process::{descends, started_at};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Declared {
    /// When the process began: another may have its number by now.
    began: u64,
    pub cwd: String,
    pub argv: Vec<String>,
}

pub fn dir() -> PathBuf {
    dirs::runtime_dir()
        .unwrap_or_else(crate::logging::state_dir)
        .join("hyprwake/resume")
}

/// Note what process `pid` says, or with nothing in `argv`, forget it.
pub fn declare(dir: &Path, pid: i32, cwd: &str, argv: Vec<String>) -> std::io::Result<()> {
    let file = dir.join(pid.to_string());
    if argv.is_empty() {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let began = started_at(pid)
        .ok_or_else(|| std::io::Error::other(format!("there is no process {pid}")))?;
    let said = Declared {
        began,
        cwd: cwd.to_string(),
        argv,
    };
    crate::storage::private_dir(dir)?;
    crate::storage::replace(&file, &serde_json::to_vec(&said)?)
}

/// What a process under `terminal` has said. Forgets those that are gone.
pub fn find(dir: &Path, terminal: i32) -> Option<Declared> {
    let mut found = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.parse::<i32>().ok()) else {
            continue;
        };
        let said: Option<Declared> = std::fs::read(entry.path())
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok());
        match said.filter(|s| started_at(pid) == Some(s.began)) {
            Some(said) if descends(pid, terminal) => found = Some(said),
            Some(_) => {}
            None => {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_program_says_holds_while_it_runs() {
        let dir = tempfile::TempDir::new().unwrap();
        let me = std::process::id() as i32;
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let argv = vec!["agent".to_string(), "--resume".into(), "x 1".into()];
        declare(dir.path(), pid, "/w", argv.clone()).unwrap();
        let said = find(dir.path(), me).unwrap();
        assert_eq!((said.cwd.as_str(), &said.argv), ("/w", &argv));
        assert_eq!(find(dir.path(), pid).unwrap().argv, argv);
        let mut other = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        assert_eq!(
            find(dir.path(), other.id() as i32),
            None,
            "another terminal"
        );

        for c in [&mut child, &mut other] {
            c.kill().unwrap();
            c.wait().unwrap();
        }
        assert_eq!(find(dir.path(), me), None);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(declare(dir.path(), pid, "/w", argv).is_err(), "it is gone");
    }
}
