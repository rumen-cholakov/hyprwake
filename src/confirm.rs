//! Ask before running: `hyprwake confirm -- <command>`.
//!
//! For programs that do something when started, not only show something:
//! reconnecting to another machine at login should be your decision. The
//! terminal comes back with the question in it.

use crate::process::ProcessInfoProvider;
use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::os::unix::process::CommandExt;

const COMMAND: &str = "confirm";

/// `argv`, asked about first.
pub fn asking(argv: Vec<String>) -> Vec<String> {
    ["hyprwake", COMMAND, "--"]
        .into_iter()
        .map(String::from)
        .chain(argv)
        .collect()
}

/// The question a terminal is showing, if it is: the process asking, and its
/// command line.
pub fn waiting(terminal: i32, process: &dyn ProcessInfoProvider) -> Option<(i32, Vec<String>)> {
    let names = BTreeSet::from(["hyprwake".to_string()]);
    let pid = process.find_descendant(terminal, &names, 4)?;
    let argv = process.cmdline(pid)?;
    let command = argv.strip_prefix_at(COMMAND)?;
    Some((pid, asking(command)))
}

trait After {
    fn strip_prefix_at(&self, word: &str) -> Option<Vec<String>>;
}

impl After for Vec<String> {
    /// What follows `<program> <word> --`.
    fn strip_prefix_at(&self, word: &str) -> Option<Vec<String>> {
        match self.as_slice() {
            [_, w, dashes, rest @ ..] if w == word && dashes == "--" && !rest.is_empty() => {
                Some(rest.to_vec())
            }
            _ => None,
        }
    }
}

/// Show `argv`, and become it if told to. Otherwise become a shell, so the
/// terminal is not lost with the answer.
pub fn run(argv: &[String]) -> std::io::Error {
    println!(
        "This terminal was running:\n\n  {}\n",
        crate::lua::shell_join(argv)
    );
    print!("Run it again? [Y/n] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let read = std::io::stdin().lock().read_line(&mut answer);
    let yes = matches!(read, Ok(n) if n > 0)
        && matches!(answer.trim().to_lowercase().as_str(), "" | "y" | "yes");
    if yes {
        let error = std::process::Command::new(&argv[0]).args(&argv[1..]).exec();
        eprintln!("hyprwake: {}: {error}", argv[0]);
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    std::process::Command::new(shell).exec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::mock::MockProcessInfo;

    #[test]
    fn an_unanswered_question_is_saved_as_the_same_question() {
        let mut p = MockProcessInfo::default();
        p.add(1, "foot", &["foot"], "/w");
        let argv = asking(vec!["ssh".into(), "host".into()]);
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        p.add(2, "hyprwake", &words, "/w");
        p.children.insert(1, vec![2]);
        assert_eq!(waiting(1, &p), Some((2, argv)));
    }

    #[test]
    fn hyprwake_doing_something_else_is_not_a_question() {
        let mut p = MockProcessInfo::default();
        p.add(1, "foot", &["foot"], "/w");
        p.add(2, "hyprwake", &["hyprwake", "watch"], "/w");
        p.children.insert(1, vec![2]);
        assert_eq!(waiting(1, &p), None);
    }
}
