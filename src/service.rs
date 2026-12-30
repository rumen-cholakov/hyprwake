//! The watcher as a systemd user service.
//!
//! Started from a boot hook with `setsid`, the watcher has exactly one life:
//! if it dies, nothing notices until the next reboot. As a user unit it is
//! restarted on failure, its output lands in the journal, and "is it running?"
//! has an answer that does not involve grepping the process table.

use std::path::{Path, PathBuf};

pub const UNIT: &str = "hyprwake-watch.service";

pub fn unit_content(binary: &str) -> String {
    format!(
        "[Unit]\n\
         Description=hyprwake session watcher\n\
         Documentation=https://github.com/rumen-cholakov/hyprwake\n\
         # Bound to the graphical session: there is nothing to watch without\n\
         # a compositor, and the unit should go away with it.\n\
         PartOf=graphical-session.target\n\
         After=graphical-session.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         # --replace so starting the unit takes over from a watcher started\n\
         # by hand, rather than refusing and leaving the old binary running.\n\
         ExecStart={binary} watch --replace\n\
         # As the session stops, while its windows are still there.\n\
         ExecStop={binary} save --final\n\
         TimeoutStopSec=10\n\
         Restart=always\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy=graphical-session.target\n"
    )
}

pub fn install(systemd_dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(systemd_dir)?;
    let path = systemd_dir.join(UNIT);
    std::fs::write(&path, unit_content(&crate::systemd::binary()))?;
    Ok(path)
}

pub fn uninstall(systemd_dir: &Path) -> std::io::Result<bool> {
    let path = systemd_dir.join(UNIT);
    if !path.exists() {
        return Ok(false);
    }
    let _ = systemctl(&["disable", "--now", UNIT]);
    std::fs::remove_file(&path)?;
    let _ = systemctl(&["daemon-reload"]);
    Ok(true)
}

pub fn is_installed(systemd_dir: &Path) -> bool {
    systemd_dir.join(UNIT).exists()
}

/// Whether the installed unit is the one this version writes. One from an
/// earlier version keeps working, without what was added since.
pub fn is_current(systemd_dir: &Path) -> bool {
    std::fs::read_to_string(systemd_dir.join(UNIT)).is_ok_and(|unit| {
        // Whichever binary it names: that is a choice, not an age.
        let settings = |text: &str| -> Vec<String> {
            text.lines()
                .filter(|l| !l.starts_with('#'))
                .map(|l| match l.split_once('=') {
                    Some((key, value)) if key.starts_with("Exec") => {
                        let args = value.split_once(' ').map_or("", |(_, a)| a);
                        format!("{key} {args}")
                    }
                    _ => l.to_string(),
                })
                .collect()
        };
        settings(&unit) == settings(&unit_content("hyprwake"))
    })
}

/// Reload units and enable the watcher, reporting whether it came up.
pub fn enable() -> bool {
    let _ = systemctl(&["daemon-reload"]);
    systemctl(&["enable", "--now", UNIT])
}

pub fn is_active() -> bool {
    systemctl(&["is-active", "--quiet", UNIT])
}

pub fn is_enabled() -> bool {
    systemctl(&["is-enabled", "--quiet", UNIT])
}

fn systemctl(args: &[&str]) -> bool {
    crate::systemd::user(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn the_unit_restarts_the_watcher_and_follows_the_session() {
        let unit = unit_content("/usr/bin/hyprwake");
        assert!(unit.contains("ExecStart=/usr/bin/hyprwake watch --replace"));
        assert!(unit.contains("Restart=always"));
        assert!(unit.contains("PartOf=graphical-session.target"));
        assert!(unit.contains("WantedBy=graphical-session.target"));
    }

    #[test]
    fn the_unit_takes_over_rather_than_refusing() {
        // Without --replace, starting the unit after a hand-started watcher
        // would exit immediately and leave the old binary running.
        assert!(unit_content("hyprwake").contains("watch --replace"));
    }

    #[test]
    fn install_writes_the_unit_and_uninstall_removes_it() {
        let _ = crate::systemd::take_calls();
        let dir = TempDir::new().unwrap();
        assert!(!is_installed(dir.path()));
        let path = install(dir.path()).unwrap();
        assert!(path.exists());
        assert!(is_installed(dir.path()));
        assert!(uninstall(dir.path()).unwrap());
        assert!(!is_installed(dir.path()));
        // What it would have run. This test once *ran* it, against the
        // developer's own systemd, stopping their watcher every `cargo test`.
        assert_eq!(
            crate::systemd::take_calls(),
            vec![vec!["disable", "--now", UNIT], vec!["daemon-reload"]]
        );
    }

    #[test]
    fn the_unit_saves_last_and_an_older_one_is_told_apart() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(UNIT);
        let unit = unit_content("/somewhere/else/hyprwake");
        assert!(unit.contains("ExecStop=/somewhere/else/hyprwake save --final"));
        std::fs::write(&path, &unit).unwrap();
        assert!(is_current(dir.path()), "another binary is not another unit");
        let old: String = unit
            .lines()
            .filter(|l| !l.starts_with("ExecStop"))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&path, old).unwrap();
        assert!(!is_current(dir.path()));
    }

    #[test]
    fn uninstalling_nothing_is_not_an_error() {
        let _ = crate::systemd::take_calls();
        let dir = TempDir::new().unwrap();
        assert!(!uninstall(dir.path()).unwrap());
        assert!(
            crate::systemd::take_calls().is_empty(),
            "nothing to disable"
        );
    }
}
