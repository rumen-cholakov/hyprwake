//! Adapters: how to bring back a program, as a file.
//!
//! An adapter is a piece of configuration with a name and a version: the
//! `[tui]`, `[apps]` and `[providers]` tables a program needs. The ones that
//! come with hyprwake are off until listed in `[adapters] enable`; one put
//! in `~/.config/hyprwake/adapters/` is on because it is there. Support for
//! a program can so be written, shared and updated without a release.
//!
//! One written by somebody else comes in through [`offer`], which shows what
//! it would run. What was agreed to is noted in a lock file beside it, so a
//! file that has changed since is not used, and it waits to be enabled like
//! the ones that come with hyprwake. A file the lock does not know is yours.
//!
//! What you wrote in your own config always wins over an adapter.

use crate::config::{AppConfig, Config, ResumeConfig};
use crate::logging::log;
use crate::lua::shell_join;
use crate::provider::{ProviderEntry, ProviderSpec};
use crate::{external, resume, storage};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

const BUILT_IN: &[&str] = &[
    include_str!("../adapters/abduco.toml"),
    include_str!("../adapters/aider.toml"),
    include_str!("../adapters/copilot.toml"),
    include_str!("../adapters/crush.toml"),
    include_str!("../adapters/dtach.toml"),
    include_str!("../adapters/emacsclient.toml"),
    include_str!("../adapters/file-managers.toml"),
    include_str!("../adapters/gemini.toml"),
    include_str!("../adapters/goose.toml"),
    include_str!("../adapters/grok.toml"),
    include_str!("../adapters/kakoune.toml"),
    include_str!("../adapters/kimi.toml"),
    include_str!("../adapters/micro.toml"),
    include_str!("../adapters/mosh.toml"),
    include_str!("../adapters/nvim-auto-session.toml"),
    include_str!("../adapters/nvim-persistence.toml"),
    include_str!("../adapters/nvim-session.toml"),
    include_str!("../adapters/nvim-this-session.toml"),
    include_str!("../adapters/oh-my-pi.toml"),
    include_str!("../adapters/pi.toml"),
    include_str!("../adapters/qwen.toml"),
    include_str!("../adapters/screen.toml"),
    include_str!("../adapters/shpool.toml"),
    include_str!("../adapters/ssh.toml"),
    include_str!("../adapters/tmux.toml"),
    include_str!("../adapters/vim-session.toml"),
    include_str!("../adapters/zellij.toml"),
];

/// What was added by `hyprwake adapters add`: file name to SHA-256.
type Lock = BTreeMap<String, String>;

const LOCK: &str = "adapters.lock";

/// No adapter comes near this. A larger file is something else.
const MAX_FILE: u64 = 256 * 1024;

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
    adapters: Vec<(Adapter, Origin)>,
    pub problems: Vec<String>,
}

/// Where an adapter came from, and so whether being there is enough.
#[derive(Debug, Clone, PartialEq)]
enum Origin {
    Hyprwake,
    /// A file you put there yourself.
    You(PathBuf),
    /// A file that came in through `hyprwake adapters add`.
    Added(PathBuf),
}

impl Origin {
    fn file(&self) -> Option<&PathBuf> {
        match self {
            Origin::Hyprwake => None,
            Origin::You(file) | Origin::Added(file) => Some(file),
        }
    }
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
    let lock = read_lock(dir).unwrap_or_else(|e| {
        // Which files are yours cannot be told, so none is taken for it.
        files.clear();
        found.problems.push(format!(
            "{}: {e}, so no file beside it is used",
            dir.join(LOCK).display()
        ));
        Lock::new()
    });
    for path in files {
        let agreed = lock.get(&file_name(&path));
        // It can name commands that are run at every save, so it is held to
        // the same standard as a helper program.
        let read = external::trusted_file(&path)
            .map_err(|e| e.to_string())
            .and_then(|p| std::fs::read(p).map_err(|e| e.to_string()))
            .and_then(|content| match agreed {
                Some(sum) if *sum != checksum(&content) => Err(format!(
                    "changed since it was added; look at it, then `hyprwake adapters add {}`",
                    shell_join(&[path.to_string_lossy().into_owned()])
                )),
                _ => parse(&content),
            });
        match read {
            Ok(adapter) if agreed.is_some() => found.adapters.push((adapter, Origin::Added(path))),
            Ok(adapter) => found.adapters.push((adapter, Origin::You(path))),
            Err(e) => found.problems.push(format!("{}: {e}", path.display())),
        }
    }
    for text in BUILT_IN {
        let adapter = built_in(text);
        if !found
            .adapters
            .iter()
            .any(|(a, _)| a.adapter.name == adapter.adapter.name)
        {
            found.adapters.push((adapter, Origin::Hyprwake));
        }
    }
    found
}

fn parse(content: &[u8]) -> Result<Adapter, String> {
    toml::from_slice(content).map_err(|e| e.to_string())
}

fn built_in(text: &str) -> Adapter {
    parse(text.as_bytes()).expect("built-in adapters parse; a test checks")
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn checksum(content: &[u8]) -> String {
    Sha256::digest(content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn read_lock(dir: &Path) -> Result<Lock, String> {
    match std::fs::read_to_string(dir.join(LOCK)) {
        Ok(text) => toml::from_str(&text).map_err(|_| "is not a list of checksums".to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Lock::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// Somebody else's adapter, read and found fit to be asked about.
#[derive(Debug)]
pub struct Offer {
    adapter: Adapter,
    content: Vec<u8>,
    dir: PathBuf,
}

/// Read `file`, to be added to `dir`. Nothing is written yet.
pub fn offer(file: &Path, dir: &Path) -> Result<Offer, String> {
    let at = |e: String| format!("{}: {e}", file.display());
    let meta = std::fs::metadata(file).map_err(|e| at(e.to_string()))?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return Err(at("is not an adapter file".to_string()));
    }
    // From here on what was read counts, not what the file says later.
    let content = std::fs::read(file).map_err(|e| at(e.to_string()))?;
    let adapter = parse(&content).map_err(at)?;
    check(&adapter).map_err(at)?;
    let offer = Offer {
        adapter,
        content,
        dir: dir.to_path_buf(),
    };

    // One that took the place of another would be on wherever that was.
    let name = &offer.adapter.adapter.name;
    let to = offer.file();
    let lock = read_lock(dir).map_err(|e| format!("{}: {e}", dir.join(LOCK).display()))?;
    for (other, from) in find(dir).adapters {
        if other.adapter.name == *name && from.file() != Some(&to) {
            return Err(match from.file() {
                None => format!("an adapter called {name} comes with hyprwake"),
                Some(file) => format!("{} is already called {name}", file.display()),
            });
        }
    }
    let yours = !lock.contains_key(&file_name(&to));
    if yours && std::fs::read(&to).is_ok_and(|there| there != offer.content) {
        return Err(format!(
            "{} is there and was not added by this command; move it away first",
            to.display()
        ));
    }
    Ok(offer)
}

/// What somebody else's adapter is held to on top of parsing. One you wrote
/// is checked where it is used.
fn check(a: &Adapter) -> Result<(), String> {
    let name = &a.adapter.name;
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    if name.is_empty() || name.starts_with('-') || name.len() > 64 || !name.chars().all(plain) {
        return Err(format!("{name:?} is not a name for an adapter"));
    }
    for (key, provider) in &a.providers {
        ProviderEntry::deserialize(provider.clone())
            .map_err(|e| format!("[providers.{key}]: {e}"))?;
    }
    for (program, rule) in &a.tui.resume {
        if [&rule.id_command, &started(program, rule, &rule.args)]
            .into_iter()
            .any(|command| resume::splices_into_script(command))
        {
            return Err(format!(
                "[tui.resume.{program}] puts a value into the text of a script, where the name \
                 of a directory could become a command. It has to be an argument of its own: \
                 sh -c '… \"$1\" …' sh {{cwd}}"
            ));
        }
    }
    Ok(())
}

/// The command line a rule leads to, but for what it keeps of the old one.
fn started(program: &str, rule: &ResumeConfig, args: &[String]) -> Vec<String> {
    std::iter::once(rule.program.as_deref().unwrap_or(program))
        .map(String::from)
        .chain(args.iter().cloned())
        .collect()
}

impl Offer {
    pub fn name(&self) -> &str {
        &self.adapter.adapter.name
    }

    /// Where it goes.
    pub fn file(&self) -> PathBuf {
        self.dir.join(format!("{}.toml", self.name()))
    }

    /// What it is and every command it would run.
    pub fn describe(&self) -> String {
        let About {
            name,
            version,
            description,
        } = &self.adapter.adapter;
        let (mut saves, mut restores) = (vec![], vec![]);
        for program in &self.adapter.tui.programs {
            let rule = self.adapter.tui.resume.get(program);
            if rule.is_none_or(|r| r.args.is_empty()) {
                restores.push(format!("{program}, as it was started"));
            }
        }
        for (program, rule) in BTreeMap::from_iter(&self.adapter.tui.resume) {
            if !rule.id_command.is_empty() {
                saves.push(shell_join(&rule.id_command));
            }
            for (args, when) in [
                (&rule.args, ""),
                (&rule.fallback, ", if no session is found"),
            ] {
                if !args.is_empty() {
                    restores.push(shell_join(&started(program, rule, args)) + when);
                }
            }
        }
        for (class, app) in BTreeMap::from_iter(&self.adapter.apps) {
            if let Some(binary) = &app.binary {
                restores.push(format!("{binary}, for windows of the class {class}"));
            }
        }
        for provider in self.adapter.providers.values() {
            let Ok(entry) = ProviderEntry::deserialize(provider.clone()) else {
                continue;
            };
            let binary = match &entry.spec {
                ProviderSpec::External(helper) => {
                    saves.push(shell_join(&helper.capture));
                    let whatever = "whatever that says".to_string();
                    restores.push(helper.relaunch.as_ref().map_or(whatever, |r| {
                        format!("{}, then whatever that says", shell_join(r))
                    }));
                    None
                }
                ProviderSpec::Terminal(t) => {
                    let command = std::iter::once(&t.binary).chain(&t.extra_args);
                    Some(shell_join(&command.cloned().collect::<Vec<_>>()))
                }
                ProviderSpec::Chromium(b) => Some(b.binary.clone()),
                ProviderSpec::Firefox(b) => Some(b.binary.clone()),
                ProviderSpec::Command(c) => c.binary.clone(),
            };
            let classes = entry.classes.join(", ");
            restores.extend(binary.map(|b| format!("{b}, for windows of the class {classes}")));
        }

        let mut out = format!("{name}, version {version}: {}\n", shown(description));
        for (what, commands) in [
            ("At every save it runs:", saves),
            ("At a restore it starts:", restores),
        ] {
            if commands.is_empty() {
                continue;
            }
            out += &format!("\n{what}\n");
            for command in commands {
                out += &format!("    {}\n", shown(&command));
            }
        }
        out
    }

    /// Add it, or put it in the place of an earlier version.
    pub fn add(&self) -> std::io::Result<()> {
        storage::private_dir(&self.dir)?;
        let mut lock = read_lock(&self.dir).map_err(std::io::Error::other)?;
        lock.retain(|file, _| self.dir.join(file).exists());
        lock.insert(file_name(&self.file()), checksum(&self.content));
        let text = toml::to_string(&lock).map_err(std::io::Error::other)?;
        // The lock first: without it the file would count as yours, and be
        // on. With only the lock written the old file is refused.
        storage::replace(
            &self.dir.join(LOCK),
            format!(
                "# Written by `hyprwake adapters add`: what each file was when you\n\
                 # agreed to it. One that differs is not used.\n{text}"
            )
            .as_bytes(),
        )?;
        storage::replace(&self.file(), &self.content)
    }
}

/// `text` without anything a terminal would act on, or a file could show
/// something else than it does. Further lines are set in, so that none looks
/// like one of ours.
pub fn shown(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' => "\n    ".to_string(),
            '\'' | '"' | '\\' => c.to_string(),
            _ => c.escape_debug().to_string(),
        })
        .collect()
}

impl Found {
    pub fn list(&self, config: &Config) -> Vec<Listed> {
        self.adapters
            .iter()
            .map(|(a, from)| Listed {
                name: a.adapter.name.clone(),
                version: a.adapter.version,
                description: a.adapter.description.clone(),
                enabled: is_enabled(a, from, config),
                file: from.file().cloned(),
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
        for (a, from) in &self.adapters {
            if !is_enabled(a, from, config) {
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

fn is_enabled(a: &Adapter, from: &Origin, config: &Config) -> bool {
    let named = |list: &[String]| list.contains(&a.adapter.name);
    !named(&config.adapters.disable)
        && (matches!(from, Origin::You(_)) || named(&config.adapters.enable))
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
        for (adapter, _) in &found.adapters {
            check(adapter).unwrap();
        }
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

    const THEIRS: &str = "[adapter]\nname = \"theirs\"\nversion = 2\ndescription = \"A\u{202e}B\"\n\
         [tui]\nprograms = [\"theirs\", \"plain\"]\n\
         [tui.resume.theirs]\nid_command = [\"sh\", \"-c\", \"a\\nAdd it? \\u001B[2J\", \"sh\", \"{cwd}\"]\n\
         args = [\"--go\", \"{id}\"]\nfallback = [\"--last\"]\n\
         [apps.note]\nbinary = \"note-bin\"\n\
         [providers.mail]\nkind = \"external\"\nclasses = [\"mail\"]\ncapture = [\"~/bin/ask\"]\n";

    #[test]
    fn a_strangers_adapter_shows_every_command_before_it_is_added() {
        let (dir, from) = (private(), private());
        write(from.path(), "x.toml", THEIRS, 0o644);
        let offer = offer(&from.path().join("x.toml"), dir.path()).unwrap();
        assert_eq!(
            offer.describe(),
            "theirs, version 2: A\\u{202e}B\n\
             \nAt every save it runs:\n    \
             sh -c 'a\n    Add it? \\u{1b}[2J' sh '{cwd}'\n    \
             '~/bin/ask'\n\
             \nAt a restore it starts:\n    \
             plain, as it was started\n    \
             theirs --go '{id}'\n    \
             theirs --last, if no session is found\n    \
             note-bin, for windows of the class note\n    \
             whatever that says\n"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_added_file_waits_to_be_enabled_and_is_not_used_once_it_changed() {
        let (dir, from) = (private(), private());
        let source = from.path().join("x.toml");
        write(from.path(), "x.toml", THEIRS, 0o644);
        write(
            dir.path(),
            "mine.toml",
            "[adapter]\nname = \"mine\"\nversion = 1\n",
            0o600,
        );
        offer(&source, dir.path()).unwrap().add().unwrap();

        let has = |user: &str| {
            let config = configured(user, dir.path());
            config.tui.programs.contains(&"theirs".to_string())
        };
        let enabled = "[adapters]\nenable = [\"theirs\"]\n";
        assert!(!has(""), "being there is not enough");
        assert!(has(enabled));
        let listed = find(dir.path()).list(&Config::default());
        assert!(listed.iter().any(|a| a.name == "mine" && a.enabled));

        let added = dir.path().join("theirs.toml");
        std::fs::write(&added, format!("{THEIRS}# more\n")).unwrap();
        assert!(!has(enabled));
        let problems = find(dir.path()).problems;
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("changed since"), "{problems:?}");

        // Agreed to as it is now, and then to the first one again.
        for file in [&added, &source] {
            offer(file, dir.path()).unwrap().add().unwrap();
            assert!(has(enabled), "{}", file.display());
        }
    }

    #[test]
    fn a_lock_that_cannot_be_read_leaves_every_file_unused() {
        let dir = private();
        write(
            dir.path(),
            "mine.toml",
            "[adapter]\nname = \"mine\"\nversion = 1\n",
            0o600,
        );
        std::fs::write(dir.path().join(LOCK), "not a lock").unwrap();
        let found = find(dir.path());
        assert!(found
            .adapters
            .iter()
            .all(|(_, from)| *from == Origin::Hyprwake));
        assert!(found.problems[0].contains(LOCK), "{:?}", found.problems);
    }

    #[test]
    fn what_a_strangers_adapter_may_not_be() {
        let (dir, from) = (private(), private());
        let mine = "[adapter]\nname = \"mine\"\nversion = 1\n";
        write(dir.path(), "mine.toml", mine, 0o600);
        write(
            dir.path(),
            "other.toml",
            &mine.replace("mine", "else"),
            0o600,
        );
        let about = |name: &str| format!("[adapter]\nname = \"{name}\"\nversion = 1\n");
        for (text, why) in [
            (about("../up"), "not a name"),
            (about("-x"), "not a name"),
            (about("tmux"), "comes with hyprwake"),
            (about("else"), "already called"),
            (about("mine") + "description = \"new\"\n", "move it away"),
            (about("x") + "[tiu]\n", "tiu"),
            (
                about("x") + "[providers.p]\nkind = \"no\"\nclasses = []\n",
                "providers.p",
            ),
            (
                about("x")
                    + "[tui.resume.p]\nargs = []\n\
                       id_command = [\"xargs\", \"sh\", \"-c\", \"ls '{cwd}'\"]\n",
                "text of a script",
            ),
            (
                about("x") + "[tui.resume.p]\nprogram = \"bash\"\nargs = [\"-c\", \"p {id}\"]\n",
                "text of a script",
            ),
            (
                about("x") + &"#".repeat(MAX_FILE as usize),
                "not an adapter",
            ),
        ] {
            write(from.path(), "x.toml", &text, 0o600);
            let refused = offer(&from.path().join("x.toml"), dir.path()).unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
        assert!(offer(from.path(), dir.path()).is_err(), "a folder");
        assert!(!dir.path().join(LOCK).exists());
    }
}
