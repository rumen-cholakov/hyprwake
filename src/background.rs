//! Programs that run without a window: a chat gone to the tray, a player
//! that keeps playing.
//!
//! Only those named in `[launch] background`. Most of what runs without a
//! window is started by something else, and must not be started twice.

use crate::process::ProcessInfoProvider;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Background {
    /// As `[launch] background` names it.
    pub program: String,
    pub argv: Vec<String>,
}

const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "fish"];

/// What the kernel keeps of a process's name.
const NAME: usize = 15;

/// The processes of a program, those that started the others first.
pub fn running(program: &str, process: &dyn ProcessInfoProvider) -> Vec<i32> {
    let is_it = |pid: &i32| {
        let short: String = program.chars().take(NAME).collect();
        let file = |arg: &str| arg.rsplit('/').next().unwrap_or_default().to_string();
        let started_as = |argv: Vec<String>| {
            // A shell script goes by the shell's name once it is started
            // the way /proc says it was.
            let script = argv.get(1).filter(|_| SHELLS.contains(&&*file(&argv[0])));
            file(&argv[0]) == program || script.is_some_and(|s| file(s) == program)
        };
        process
            .program(*pid)
            .is_some_and(|name| name == program || name == short)
            || process.cmdline(*pid).is_some_and(started_as)
            || process.flatpak_app(*pid).as_deref() == Some(program)
    };
    process.all().into_iter().filter(is_it).collect()
}

/// Those of `programs` that run and have none of `windows` (their processes).
pub fn without_a_window(
    programs: &[String],
    windows: &[i32],
    process: &dyn ProcessInfoProvider,
) -> Vec<Background> {
    let mut out = Vec::new();
    for program in programs {
        let pids = running(program, process);
        let Some(first) = pids
            .first()
            .filter(|_| !pids.iter().any(|p| windows.contains(p)))
        else {
            continue;
        };
        let argv = process.cmdline(*first);
        let argv = crate::packaging::runnable(argv, *first, program, process);
        if let Some(argv) = argv.filter(|a| !a.is_empty()) {
            out.push(Background {
                program: program.clone(),
                argv,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::mock::MockProcessInfo;

    #[test]
    fn only_named_programs_without_a_window_are_kept() {
        let mut process = MockProcessInfo::default();
        process
            .add(10, "slack", &["/usr/bin/slack", "-u"], "/")
            .add(
                11,
                "slack",
                &["/usr/lib/slack/slack", "--type=renderer"],
                "/",
            )
            .add(20, "a-very-long-nam", &["/usr/bin/a-very-long-name"], "/")
            .add(30, "sshd", &["sshd"], "/")
            .add(40, "bash", &["/bin/bash", "/opt/player"], "/")
            .add(41, "vim", &["vim", "/tmp/player"], "/");
        assert_eq!(running("player", &process), [40]);
        let named = [
            "slack".to_string(),
            "a-very-long-name".into(),
            "gone".into(),
        ];
        let kept = |windows: &[i32]| -> Vec<String> {
            without_a_window(&named, windows, &process)
                .iter()
                .map(|b| b.argv.join(" "))
                .collect()
        };
        assert_eq!(
            kept(&[30]),
            ["/usr/bin/slack -u", "/usr/bin/a-very-long-name"]
        );
        assert_eq!(
            kept(&[11]),
            ["/usr/bin/a-very-long-name"],
            "slack has a window"
        );
    }
}
