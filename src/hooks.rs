//! Commands of yours, run around saves and restores.
//!
//! A `pre_` hook that exits with anything but 0 stops what it precedes, when
//! that is automatic: the watcher's save, the restore at boot. What you ask
//! for by hand goes ahead, and says what the hook said.

use crate::config::HookConfig;
use crate::helper;
use crate::logging::log;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    PreSave,
    PostSave,
    PreRestore,
    PostRestore,
}

impl Event {
    fn name(self) -> &'static str {
        match self {
            Event::PreSave => "pre_save",
            Event::PostSave => "post_save",
            Event::PreRestore => "pre_restore",
            Event::PostRestore => "post_restore",
        }
    }

    fn command(self, hooks: &HookConfig) -> Option<&str> {
        match self {
            Event::PreSave => &hooks.pre_save,
            Event::PostSave => &hooks.post_save,
            Event::PreRestore => &hooks.pre_restore,
            Event::PostRestore => &hooks.post_restore,
        }
        .as_deref()
        .filter(|c| !c.trim().is_empty())
    }
}

/// Run the hook for `event`, if there is one. `Err` says why it did not
/// succeed; a hook that is not configured always succeeds.
///
/// `vars` reach it as `HYPRWAKE_<NAME>`, beside `HYPRWAKE_EVENT`.
pub fn run(hooks: &HookConfig, event: Event, vars: &[(&str, &str)]) -> Result<(), String> {
    let Some(command) = event.command(hooks) else {
        return Ok(());
    };
    let timeout = Duration::from_secs(hooks.timeout_secs);
    let result = shell(command, event, vars, timeout);
    if let Err(why) = &result {
        log(format!("hook {}: {why}", event.name()));
    }
    result
}

fn shell(
    command: &str,
    event: Event,
    vars: &[(&str, &str)],
    timeout: Duration,
) -> Result<(), String> {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", command])
        .env("HYPRWAKE_EVENT", event.name())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (name, value) in vars {
        cmd.env(format!("HYPRWAKE_{name}"), value);
    }
    let mut child = helper::contained(&mut cmd)
        .spawn()
        .map_err(|e| format!("could not start: {e}"))?;
    match helper::wait(&mut child, Instant::now() + timeout) {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(match status.code() {
            Some(code) => format!("exited with {code}"),
            None => "was killed".to_string(),
        }),
        Err(helper::TimedOut) => Err(format!("did not finish within {}s", timeout.as_secs())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hooks(pre_save: &str) -> HookConfig {
        HookConfig {
            pre_save: Some(pre_save.to_string()),
            timeout_secs: 1,
            ..Default::default()
        }
    }

    #[test]
    fn a_hook_sees_what_it_is_called_for_and_can_refuse() {
        let config = hooks("test $HYPRWAKE_EVENT = pre_save && test $HYPRWAKE_SESSION = work");
        let run = |session| run(&config, Event::PreSave, &[("SESSION", session)]);
        assert_eq!(run("work"), Ok(()));
        assert_eq!(run("play"), Err("exited with 1".into()));
    }

    #[test]
    fn no_hook_is_no_objection() {
        assert_eq!(run(&HookConfig::default(), Event::PreRestore, &[]), Ok(()));
        assert_eq!(run(&hooks("false"), Event::PostSave, &[]), Ok(()));
    }

    #[test]
    fn a_hook_that_hangs_is_stopped_with_its_children() {
        let began = Instant::now();
        let mut config = hooks("sleep 30 | sleep 30");
        config.timeout_secs = 0;
        assert!(run(&config, Event::PreSave, &[]).is_err());
        assert!(began.elapsed() < Duration::from_secs(5));
    }
}
