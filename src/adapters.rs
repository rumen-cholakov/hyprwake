//! Adapters: how to bring back a program, as a file.
//!
//! An adapter is a piece of configuration with a name and a version: the
//! `[tui]`, `[apps]` and `[providers]` tables a program needs. The ones that
//! come with hyprwake are off until listed in `[adapters] enable`; one put
//! in `~/.config/hyprwake/adapters/` is on because it is there. Support for
//! a program can so be written, shared and updated without a release.
//!
//! What you wrote in your own config always wins over an adapter.

use crate::config::{AppConfig, Config, ResumeConfig};
use crate::logging::log;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

const BUILT_IN: &[&str] = &[
    include_str!("../adapters/nvim-session.toml"),
    include_str!("../adapters/ssh.toml"),
    include_str!("../adapters/tmux.toml"),
];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adapter {
    adapter: About,
    #[serde(default)]
    tui: Tui,
    #[serde(default)]
    apps: HashMap<String, AppConfig>,
    #[serde(default)]
    providers: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct About {
    name: String,
    version: u32,
    #[serde(default)]
    description: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tui {
    #[serde(default)]
    programs: Vec<String>,
    #[serde(default)]
    confirm: Vec<String>,
    #[serde(default)]
    resume: HashMap<String, ResumeConfig>,
}

/// An adapter as `hyprwake adapters` lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub name: String,
    pub version: u32,
    pub description: String,
    /// The file it came from; `None` for one that came with hyprwake.
    pub file: Option<PathBuf>,
    pub enabled: bool,
}

/// What was found, and what could not be used and why.
#[derive(Debug, Default)]
pub struct Found {
    adapters: Vec<(Adapter, Option<PathBuf>)>,
    pub problems: Vec<String>,
}

pub fn dir(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or(Path::new("."))
        .join("adapters")
}

/// Every adapter there is: those of the directory first, which so replace a
/// built-in one of the same name.
pub fn find(dir: &Path) -> Found {
    let mut found = Found::default();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .collect();
    files.sort();
    for path in files {
        // It can name commands that are run at every save, so it is held to
        // the same standard as a helper program.
        let read = crate::external::trusted_file(&path)
            .map_err(|e| e.to_string())
            .and_then(|p| std::fs::read_to_string(p).map_err(|e| e.to_string()))
            .and_then(|t| parse(&t));
        match read {
            Ok(adapter) => found.adapters.push((adapter, Some(path))),
            Err(e) => found.problems.push(format!("{}: {e}", path.display())),
        }
    }
    for text in BUILT_IN {
        let adapter = parse(text).expect("built-in adapters parse; a test checks");
        if !found
            .adapters
            .iter()
            .any(|(a, _)| a.adapter.name == adapter.adapter.name)
        {
            found.adapters.push((adapter, None));
        }
    }
    found
}

fn parse(text: &str) -> Result<Adapter, String> {
    toml::from_str(text).map_err(|e| e.to_string())
}

impl Found {
    pub fn list(&self, config: &Config) -> Vec<Listed> {
        self.adapters
            .iter()
            .map(|(a, file)| Listed {
                name: a.adapter.name.clone(),
                version: a.adapter.version,
                description: a.adapter.description.clone(),
                enabled: is_enabled(a, file.as_deref(), config),
                file: file.clone(),
            })
            .collect()
    }

    /// Put the enabled ones into `config`. `written` is the user's own file,
    /// which says what they decided themselves.
    pub fn apply(&self, config: &mut Config, written: &toml::Value) {
        let decided = |path: &[&str]| {
            path.iter()
                .try_fold(written, |at, key| at.get(key))
                .is_some()
        };
        for name in &config.adapters.enable {
            if !self.adapters.iter().any(|(a, _)| a.adapter.name == *name) {
                log(format!("adapters: there is none called '{name}'"));
            }
        }
        for (a, file) in &self.adapters {
            if !is_enabled(a, file.as_deref(), config) {
                continue;
            }
            for (list, more) in [
                (&mut config.tui.programs, &a.tui.programs),
                (&mut config.tui.confirm, &a.tui.confirm),
            ] {
                for program in more {
                    if !list.contains(program) {
                        list.push(program.clone());
                    }
                }
            }
            for (program, rule) in &a.tui.resume {
                if !decided(&["tui", "resume", program]) {
                    config.tui.resume.insert(program.clone(), rule.clone());
                }
            }
            for (class, app) in &a.apps {
                if !decided(&["apps", class]) {
                    config.apps.insert(class.clone(), app.clone());
                }
            }
            for (key, provider) in &a.providers {
                if decided(&["providers", key]) {
                    continue;
                }
                match provider.clone().try_into() {
                    Ok(provider) => {
                        config.providers.insert(key.clone(), provider);
                    }
                    Err(e) => log(format!(
                        "adapters: {}: [providers.{key}]: {e}",
                        a.adapter.name
                    )),
                }
            }
        }
    }
}

fn is_enabled(a: &Adapter, file: Option<&Path>, config: &Config) -> bool {
    let named = |list: &[String]| list.contains(&a.adapter.name);
    !named(&config.adapters.disable) && (file.is_some() || named(&config.adapters.enable))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn configured(user: &str, dir: &Path) -> Config {
        let mut config: Config = toml::from_str(user).unwrap();
        find(dir).apply(&mut config, &toml::from_str(user).unwrap());
        config
    }

    fn write(dir: &Path, name: &str, text: &str, mode: u32) {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn private() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    #[test]
    fn those_that_come_with_hyprwake_parse_and_wait_to_be_asked_for() {
        let dir = private();
        let found = find(dir.path());
        assert!(found.problems.is_empty(), "{:?}", found.problems);
        assert_eq!(found.adapters.len(), BUILT_IN.len());
        let off = configured("", dir.path());
        assert!(!off.tui.programs.contains(&"ssh".to_string()));
        let on = configured("[adapters]\nenable = [\"ssh\", \"tmux\"]\n", dir.path());
        assert!(on.tui.programs.contains(&"ssh".to_string()));
        assert!(on.tui.confirm.contains(&"ssh".to_string()));
        assert!(on.tui.resume.contains_key("tmux: client"));
        assert!(on.tui.programs.contains(&"nvim".to_string()), "added to");
    }

    #[test]
    fn a_file_is_on_because_it_is_there_and_your_config_wins() {
        let dir = private();
        write(
            dir.path(),
            "crush.toml",
            "[adapter]\nname = \"crush\"\nversion = 1\n[tui]\nprograms = [\"crush\"]\n\
             [tui.resume.crush]\nargs = [\"--theirs\"]\n\
             [providers.crushed]\nkind = \"command\"\nclasses = [\"crush-ui\"]\n",
            0o600,
        );
        let config = configured("", dir.path());
        assert_eq!(config.tui.resume["crush"].args, ["--theirs"]);
        assert!(config.providers.contains_key("crushed"));
        let mine = configured("[tui.resume.crush]\nargs = [\"--mine\"]\n", dir.path());
        assert_eq!(mine.tui.resume["crush"].args, ["--mine"]);
        let without = configured("[adapters]\ndisable = [\"crush\"]\n", dir.path());
        assert!(!without.tui.programs.contains(&"crush".to_string()));
    }

    #[test]
    fn a_file_others_can_write_or_that_does_not_parse_is_refused_by_name() {
        let dir = private();
        let ok = "[adapter]\nname = \"x\"\nversion = 1\n";
        write(dir.path(), "open.toml", ok, 0o666);
        write(dir.path(), "typo.toml", &format!("{ok}[tiu]\n"), 0o600);
        let found = find(dir.path());
        assert_eq!(found.problems.len(), 2);
        assert!(
            found.problems[0].contains("open.toml"),
            "{:?}",
            found.problems
        );
        assert!(found.problems[1].contains("tiu"), "{:?}", found.problems);
    }
}
