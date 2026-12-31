//! Taking a session to another machine: what `export` writes and `import`
//! reads.
//!
//! An export is the session, with the home directory and the machine it came
//! from, encrypted to an age key. age hides what is in a file. It does not
//! say who wrote it, and a session is a list of commands: that is why an
//! import shows them and asks.

use crate::config::{Config, ShareConfig};
use crate::provider::{ProviderSet, ProviderSpec};
use crate::session::{is_kept_automatically, migrated, Session, SessionError};
use age::armor::{ArmoredReader, ArmoredWriter, Format};
use age::pq::{Identity, Recipient};
use age::secrecy::ExposeSecret;
use age::{DecryptError, Decryptor, Encryptor};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The format of what surrounds the session. The session has its own version.
const FORMAT: u64 = 1;

/// Far above any real session, and small enough to read into memory from
/// someone else.
const MAX_BYTES: u64 = 16 * 1024 * 1024;

pub const EXTENSION: &str = "hyprwake";

#[derive(Debug, thiserror::Error)]
pub enum ShareError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("that is larger than {} MiB, which no session is", MAX_BYTES / 1024 / 1024)]
    TooLarge,
    #[error("that is not a hyprwake export: {0}")]
    NotAnExport(String),
    #[error("it was exported by a newer hyprwake (format {0}); upgrade hyprwake to read it")]
    TooNew(u64),
    #[error("it is encrypted, and there is no key here to open it with ({})", .0.display())]
    NoKey(PathBuf),
    #[error(
        "it is encrypted to another key than yours. Export it again with --to and what \
         `hyprwake key` prints here"
    )]
    NotForYou,
    #[error("it is damaged or incomplete: {0}")]
    Damaged(String),
    #[error("could not encrypt it: {0}")]
    Encrypt(#[from] age::EncryptError),
    #[error(
        "{} can be read by others (mode {mode:03o}), so it is not used. Close it with \
         `chmod 600`, or delete it to get a new key if someone may have read it",
        path.display()
    )]
    OpenKey { path: PathBuf, mode: u32 },
    #[error("{} holds no post-quantum age key (AGE-SECRET-KEY-PQ-1…): {why}", path.display())]
    BadKey { path: PathBuf, why: String },
    #[error("{0}")]
    BadRecipient(String),
    #[error("{0}")]
    Other(String),
}

// ── The export ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Export {
    /// The machine it is from. Not known for a bare session file.
    pub host: Option<String>,
    /// The home directory its paths are in, likewise.
    pub home: Option<String>,
    pub exported_at: DateTime<Utc>,
    pub session: Session,
}

impl Export {
    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(&serde_json::json!({
            "hyprwake_export": FORMAT,
            "host": self.host,
            "home": self.home,
            "exported_at": self.exported_at,
            "session": self.session,
        }))
    }

    /// An export, or a session file as it is stored.
    pub fn parse(json: &[u8]) -> Result<Export, ShareError> {
        // The reason may quote what is in the file.
        let not =
            |why: &dyn std::fmt::Display| ShareError::NotAnExport(printable(&why.to_string()));
        let mut value: Value = serde_json::from_slice(json).map_err(|e| not(&e))?;
        let read = |value| match migrated(value) {
            Err(SessionError::Json(e)) => Err(not(&e)),
            other => Ok(other?),
        };
        let Some(format) = value.get("hyprwake_export") else {
            let session = read(value)?;
            return Ok(Export {
                host: None,
                home: None,
                exported_at: session.created_at,
                session,
            });
        };
        match format.as_u64() {
            Some(FORMAT) => {}
            Some(newer) if newer > FORMAT => return Err(ShareError::TooNew(newer)),
            _ => return Err(not(&"its format is no version number")),
        }
        let text = |key: &str| value[key].as_str().map(String::from);
        let (host, home) = (text("host"), text("home"));
        let exported_at = serde_json::from_value(value["exported_at"].clone());
        let session = read(value["session"].take())?;
        Ok(Export {
            host,
            home,
            exported_at: exported_at.unwrap_or(session.created_at),
            session,
        })
    }

    /// The name it is stored under here, unless told otherwise.
    ///
    /// What a machine saves by itself has the same name everywhere, and the
    /// watcher here would write over it within minutes. It gets the name of
    /// the machine it is from: `laptop-latest`.
    pub fn name_here(&self, default_session: &str) -> String {
        let name = &self.session.name;
        match &self.host {
            Some(host) if name == default_session || is_kept_automatically(name) => {
                format!("{host}-{name}")
            }
            _ => name.clone(),
        }
    }
}

/// Everything there is to read, unless it is too much.
pub fn read_all(from: impl Read) -> Result<Vec<u8>, ShareError> {
    let mut bytes = Vec::new();
    from.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ShareError::TooLarge);
    }
    Ok(bytes)
}

/// An export as it was written: encrypted, armored or plain.
pub fn read(bytes: &[u8], key: &Path) -> Result<Export, ShareError> {
    let text = bytes.trim_ascii_start();
    if text.starts_with(b"age-encryption.org/") {
        Export::parse(&open(bytes, &keys(key)?)?)
    } else if text.starts_with(b"-----BEGIN AGE ENCRYPTED FILE-----") {
        Export::parse(&open(text, &keys(key)?)?)
    } else {
        Export::parse(bytes)
    }
}

// ── Encryption ─────────────────────────────────────────────────────────────

/// Encrypt to every one of `to`. Armored is the form that can be shown in a
/// terminal or pasted into a message.
pub fn seal(plain: &[u8], to: &[Recipient], armored: bool) -> Result<Vec<u8>, ShareError> {
    let to = to.iter().map(|r| r as &dyn age::Recipient);
    let format = if armored {
        Format::AsciiArmor
    } else {
        Format::Binary
    };
    let mut out = Vec::new();
    let armor = ArmoredWriter::wrap_output(&mut out, format)?;
    let mut writer = Encryptor::with_recipients(to)?.wrap_output(armor)?;
    writer.write_all(plain)?;
    writer.finish()?.finish()?;
    Ok(out)
}

fn open(sealed: &[u8], keys: &[Identity]) -> Result<Vec<u8>, ShareError> {
    let failed = |e: DecryptError| match e {
        DecryptError::NoMatchingKeys => ShareError::NotForYou,
        e => ShareError::Damaged(e.to_string()),
    };
    let decryptor = Decryptor::new_buffered(ArmoredReader::new(sealed)).map_err(failed)?;
    let mut plain = Vec::new();
    decryptor
        .decrypt(keys.iter().map(|k| k as &dyn age::Identity))
        .map_err(failed)?
        .read_to_end(&mut plain)
        .map_err(|e| ShareError::Damaged(e.to_string()))?;
    Ok(plain)
}

/// Someone else's public key, as `hyprwake key` prints it.
pub fn recipient(text: &str) -> Result<Recipient, ShareError> {
    let text = text.trim();
    text.parse().map_err(|e| {
        // They are 2000 characters long; the start says which one it was.
        let start: String = text.chars().take(20).collect();
        ShareError::BadRecipient(if text.starts_with("age1pq1") {
            format!("'{start}…' is not a whole public key: {e}")
        } else if text.starts_with("age1") || text.starts_with("ssh-") {
            format!(
                "'{start}…' is a key of a kind that is not post-quantum; use what \
                 `hyprwake key` prints on the other machine"
            )
        } else {
            format!("'{start}' is not a public key; they start with age1pq1")
        })
    })
}

// ── Your key ───────────────────────────────────────────────────────────────

/// With the config, not with the sessions: a synced sessions directory must
/// not carry the key to what is exported from it.
pub fn key_path() -> PathBuf {
    crate::config::config_path().with_file_name("age.txt")
}

/// The keys in an identity file as age writes them. The first is yours;
/// others only open what was encrypted to them.
fn keys(path: &Path) -> Result<Vec<Identity>, ShareError> {
    let mut file = std::fs::File::open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => ShareError::NoKey(path.to_path_buf()),
        _ => ShareError::BadKey {
            path: path.to_path_buf(),
            why: e.to_string(),
        },
    })?;
    let mode = file.metadata()?.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(ShareError::OpenKey {
            path: path.to_path_buf(),
            mode,
        });
    }
    let bad = |why: &str| ShareError::BadKey {
        path: path.to_path_buf(),
        why: why.to_string(),
    };
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| bad(&e.to_string()))?;
    let keys = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.parse().map_err(bad))
        .collect::<Result<Vec<Identity>, _>>()?;
    if keys.is_empty() {
        return Err(bad("it has no key in it"));
    }
    Ok(keys)
}

/// Your public key, and whether it was made just now.
pub fn own_key(path: &Path) -> Result<(Recipient, bool), ShareError> {
    match keys(path) {
        Ok(keys) => return Ok((keys[0].to_public(), false)),
        Err(ShareError::NoKey(_)) => {}
        Err(e) => return Err(e),
    }
    let key = Identity::generate();
    let public = key.to_public();
    let text = format!(
        "# created: {}\n# public key: {public}\n{}\n",
        Utc::now().to_rfc3339(),
        key.to_string().expose_secret()
    );
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Never over one that is there: what was encrypted to it would be lost.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .inspect_err(|_| {
            let _ = std::fs::remove_file(path);
        })?;
    Ok((public, true))
}

// ── Paths ──────────────────────────────────────────────────────────────────

/// Where directories of the machine a session is from are on this one.
pub struct Moves {
    from_home: Option<String>,
    home: String,
    /// `[paths]`, the most specific first.
    paths: Vec<(String, String)>,
}

impl Moves {
    pub fn new(
        from_home: Option<&str>,
        home: &Path,
        paths: &BTreeMap<String, String>,
    ) -> Result<Self, ShareError> {
        let home = home.display().to_string();
        let home = home.trim_end_matches('/');
        let directory = |text: &str| -> Result<String, ShareError> {
            let whole = match text.strip_prefix('~') {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
                _ => text.to_string(),
            };
            if whole.starts_with('/') {
                Ok(whole.trim_end_matches('/').to_string())
            } else {
                Err(ShareError::Other(format!(
                    "[paths] '{text}' is not a whole path, starting with / or ~"
                )))
            }
        };
        let mut paths = paths
            .iter()
            .map(|(from, to)| Ok((directory(from)?, directory(to)?)))
            .collect::<Result<Vec<_>, ShareError>>()?;
        paths.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
        Ok(Moves {
            // A home of `/` has everything in it, and says nothing about it.
            from_home: from_home
                .map(|from| from.trim_end_matches('/').to_string())
                .filter(|from| from.starts_with('/')),
            home: home.to_string(),
            paths,
        })
    }

    fn configured(&self, path: &str) -> Option<String> {
        self.paths
            .iter()
            .find_map(|(from, to)| moved(path, from, to))
    }

    /// `path` here. One that is nowhere in particular stays as it is, and so
    /// does what is no path.
    fn path(&self, path: &str, template: bool) -> String {
        // In a template the home directory is a variable already, which only
        // `[paths]` can still say something about.
        if let Some(rest) = path.strip_prefix("{home}").filter(|_| template) {
            return self
                .configured(&format!("{}{rest}", self.home))
                .unwrap_or_else(|| path.to_string());
        }
        let from_home = self.from_home.as_ref();
        let at_home = from_home
            .and_then(|from| moved(path, from, &self.home))
            .unwrap_or_else(|| path.to_string());
        self.configured(&at_home).unwrap_or(at_home)
    }

    /// [`path`](Self::path) for an argument: a path, or the value of a flag
    /// (`--working-directory=/path`, `--load-extension=/one,/two`).
    fn argument(&self, arg: &str, template: bool) -> String {
        match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with('-') => {
                let values: Vec<&str> = value.split(',').collect();
                let list = values.iter().all(|v| v.starts_with(['/', '{']));
                let value = if list {
                    let values = values.iter().map(|v| self.path(v, template));
                    values.collect::<Vec<_>>().join(",")
                } else {
                    self.path(value, template)
                };
                format!("{flag}={value}")
            }
            _ => self.path(arg, template),
        }
    }

    /// Point a session at the directories of this machine.
    pub fn apply(&self, session: &mut Session, shells: &BTreeSet<String>) {
        let template = session.project.is_some();
        let windows = session.clients.iter_mut().map(|c| &mut c.launch.argv);
        let background = session.background.iter_mut().map(|b| &mut b.argv);
        for argv in windows.chain(background) {
            let script = script(argv, shells);
            for (i, arg) in argv.iter_mut().enumerate() {
                if Some(i) != script {
                    *arg = self.argument(arg, template);
                }
            }
        }
        if let Some(project) = &mut session.project {
            *project = self.path(project, template);
        }
    }
}

/// `path` with the directory `from` replaced, where it is that directory or
/// in it: `/home/me` is not the start of `/home/meg`.
fn moved(path: &str, from: &str, to: &str) -> Option<String> {
    let rest = path.strip_prefix(from)?;
    if from.is_empty() || !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    let whole = format!("{to}{rest}");
    Some(if whole.is_empty() { "/".into() } else { whole })
}

/// Which argument is a script a shell is given (`sh -c SCRIPT`). It may start
/// like a path, but it is a program, and is not edited.
///
/// Only a shell's: the `-c` of a program written in Python is more likely its
/// configuration, and that does move.
fn script(argv: &[String], shells: &BTreeSet<String>) -> Option<usize> {
    let name = |arg: &str| arg.rsplit('/').next().unwrap_or_default().to_string();
    let shell = argv.iter().position(|a| shells.contains(&name(a)))?;
    Some(shell + crate::resume::script_argument(&argv[shell..])?)
}

// ── What it would run ──────────────────────────────────────────────────────

/// Every command a restore of `session` would start here, to be read by
/// whoever decides whether it is stored.
pub fn commands(session: &Session, config: &Config, home: &Path) -> Vec<String> {
    let session = crate::context::expand(session.clone(), None, home);
    let providers = ProviderSet::from_config(config);
    let asks = |key: &String| {
        providers.get(key).is_some_and(
            |p| matches!(&p.entry.spec, ProviderSpec::External(e) if e.relaunch.is_some()),
        )
    };
    let windows = session.clients.iter().filter(|c| c.launch.spawn).map(|c| {
        let line = crate::lua::shell_join(&c.launch.argv);
        match c.launch.provider.as_ref().filter(|key| asks(key)) {
            Some(key) => format!("{line}  (or what your '{key}' helper makes of it)"),
            None => line,
        }
    });
    let profiles = session.browser_profiles.iter().filter_map(|p| {
        let browser = providers.browser_for(&p.class)?;
        Some(crate::lua::shell_join(&crate::browsers::profile_argv(
            &browser, p,
        )))
    });
    let background = session.background.iter();
    let background = background.map(|b| crate::lua::shell_join(&b.argv));
    windows
        .chain(profiles)
        .chain(background)
        .map(|c| printable(&c))
        .collect()
}

/// Directories and files the session's commands name that this machine does
/// not have: a checkout not made yet, a disk not attached.
pub fn absent(session: &Session) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let windows = session.clients.iter().map(|c| &c.launch.argv);
    let background = session.background.iter().map(|b| &b.argv);
    for argv in windows.chain(background) {
        // The program itself is looked for by `restore`.
        for arg in argv.iter().skip(1) {
            let path = arg.split_once('=').map_or(arg.as_str(), |(_, value)| value);
            let there = !path.starts_with('/') || Path::new(path).exists();
            if !there && !out.iter().any(|p| p == path) {
                out.push(path.to_string());
            }
        }
    }
    out
}

/// Text from another machine as it can be shown: a terminal acts on control
/// characters, and with those a command could hide itself.
pub fn printable(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\'' | '"' | '\\' => out.push(c),
            c => out.extend(c.escape_debug()),
        }
    }
    out
}

// ── A synced folder ────────────────────────────────────────────────────────

/// What this machine is called.
pub fn host(config: &ShareConfig) -> Result<String, ShareError> {
    let host = match &config.host {
        Some(host) => host.clone(),
        None => std::fs::read_to_string("/proc/sys/kernel/hostname")?
            .trim()
            .to_string(),
    };
    // It becomes part of a file name.
    crate::session::check_name(&host).map_err(|_| {
        ShareError::Other(format!(
            "'{host}' cannot be used as this machine's name; give it another with [share] host"
        ))
    })?;
    Ok(host)
}

/// Each machine writes files of its own, so that no two ever write the same
/// one and a sync has nothing to merge.
pub fn file_in(dir: &Path, host: &str, name: &str) -> PathBuf {
    dir.join(format!("{host}-{name}.{EXTENSION}"))
}

/// A file in a synced folder, and what is in it.
pub struct Found {
    pub path: PathBuf,
    pub export: Result<Export, ShareError>,
}

/// The exports in a folder, newest first and last those that cannot be read.
/// The time is the one inside: a sync gives files new ones.
pub fn folder(dir: &Path, key: &Path) -> std::io::Result<Vec<Found>> {
    let mut found: Vec<Found> = std::fs::read_dir(dir)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_export(path) && path.is_file())
        .map(|path| Found {
            export: std::fs::File::open(&path)
                .map_err(ShareError::from)
                .and_then(read_all)
                .and_then(|bytes| read(&bytes, key)),
            path,
        })
        .collect();
    found.sort_by(|a, b| {
        let at = |f: &Found| f.export.as_ref().ok().map(|e| e.exported_at);
        at(b).cmp(&at(a)).then_with(|| a.path.cmp(&b.path))
    });
    Ok(found)
}

/// Not the copy Syncthing keeps of the losing side of a conflict, nor a file
/// that is still being written by it or by us.
fn is_export(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.extension().is_some_and(|e| e == EXTENSION)
        && !name.starts_with(['.', '~'])
        && !name.contains(".sync-conflict-")
}

// ── Sending ────────────────────────────────────────────────────────────────

/// The command that takes a session to `host`.
pub fn send_command(config: &ShareConfig, host: &str) -> Result<Vec<String>, ShareError> {
    // ssh would take it for an option, and it has some that run commands.
    if host.is_empty() || host.starts_with('-') {
        return Err(ShareError::Other(format!("'{host}' is not a host")));
    }
    if !config.send.iter().any(|arg| arg.contains("{host}")) {
        return Err(ShareError::Other(
            "[share] send has no {host} in it, so it would not go where you say".into(),
        ));
    }
    Ok(config
        .send
        .iter()
        .map(|arg| arg.replace("{host}", host))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::testing::session_with;
    use crate::session::SCHEMA_VERSION;

    fn export(name: &str) -> Export {
        Export {
            host: Some("laptop".into()),
            home: Some("/home/ann".into()),
            exported_at: Utc::now(),
            session: session_with(name, &["foot"]),
        }
    }

    fn key_in(dir: &Path) -> (PathBuf, Recipient) {
        let path = dir.join("age.txt");
        let (public, _) = own_key(&path).unwrap();
        (path, public)
    }

    fn mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    // ── keys and encryption ──

    #[test]
    fn what_is_not_on_this_machine_is_named_once() {
        let mut session = crate::session::testing::session_with("t", &["foot", "zathura", "code"]);
        let argv = [
            vec!["foot", "-D", "/", "--app-id=foot"],
            vec!["/gone/bin/zathura", "/gone/a.pdf", "relative.pdf"],
            vec!["code", "--folder=/gone/b", "/gone/a.pdf"],
        ];
        for (client, argv) in session.clients.iter_mut().zip(argv) {
            client.launch.argv = argv.into_iter().map(String::from).collect();
        }
        assert_eq!(absent(&session), ["/gone/a.pdf", "/gone/b"]);
    }

    #[test]
    fn an_export_is_read_back_in_every_form() {
        let dir = tempfile::tempdir().unwrap();
        let (key, public) = key_in(dir.path());
        let json = export("work").to_json().unwrap();
        for bytes in [
            seal(json.as_bytes(), std::slice::from_ref(&public), false).unwrap(),
            seal(json.as_bytes(), &[public], true).unwrap(),
            json.clone().into_bytes(),
        ] {
            let back = read(&bytes, &key).unwrap();
            assert_eq!(back.session.name, "work");
            assert_eq!(back.host.as_deref(), Some("laptop"));
            assert_eq!(back.home.as_deref(), Some("/home/ann"));
        }
    }

    #[test]
    fn a_stored_session_file_can_be_imported_too() {
        let json = serde_json::to_vec(&session_with("work", &["foot"])).unwrap();
        let back = read(&json, Path::new("/nonexistent")).unwrap();
        assert_eq!((back.session.name.as_str(), back.home), ("work", None));
    }

    #[test]
    fn each_of_several_recipients_can_open_it_and_nobody_else() {
        let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
        let keys: Vec<_> = dirs.iter().map(|d| key_in(d.path())).collect();
        let to = [keys[0].1.clone(), keys[1].1.clone()];
        let sealed = seal(b"{}", &to, false).unwrap();
        let opened = |i: usize| open(&sealed, &super::keys(&keys[i].0).unwrap());
        assert_eq!(opened(0).unwrap(), b"{}");
        assert_eq!(opened(1).unwrap(), b"{}");
        assert!(matches!(opened(2), Err(ShareError::NotForYou)));
    }

    #[test]
    fn a_file_cut_short_anywhere_is_never_half_read() {
        let dir = tempfile::tempdir().unwrap();
        let (key, public) = key_in(dir.path());
        let json = export("work").to_json().unwrap();
        for armored in [false, true] {
            let sealed = seal(json.as_bytes(), std::slice::from_ref(&public), armored).unwrap();
            for keep in [
                40,
                200,
                sealed.len() / 2,
                sealed.len() - 60,
                sealed.len() - 1,
            ] {
                let result = read(&sealed[..keep], &key);
                // Of an armored file, the last byte is only a line end.
                if armored && keep == sealed.len() - 1 {
                    assert!(result.is_ok());
                } else {
                    assert!(
                        matches!(result, Err(ShareError::Damaged(_))),
                        "{keep} of {}, armored: {armored}",
                        sealed.len()
                    );
                }
            }
        }
    }

    #[test]
    fn a_changed_byte_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let (key, public) = key_in(dir.path());
        let mut sealed = seal(b"{}", &[public], false).unwrap();
        *sealed.last_mut().unwrap() ^= 1;
        assert!(matches!(read(&sealed, &key), Err(ShareError::Damaged(_))));
    }

    #[test]
    fn the_key_is_private_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/age.txt");
        let (public, new) = own_key(&path).unwrap();
        assert!(new);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let (again, new) = own_key(&path).unwrap();
        assert!(!new);
        assert_eq!(again.to_string(), public.to_string());
        assert_eq!(
            recipient(&public.to_string()).unwrap().to_string(),
            public.to_string()
        );
    }

    #[test]
    fn a_key_others_can_read_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let (key, public) = key_in(dir.path());
        let sealed = seal(b"{}", &[public], false).unwrap();
        for open_to in [0o640, 0o604, 0o620] {
            mode(&key, open_to);
            assert!(matches!(own_key(&key), Err(ShareError::OpenKey { .. })));
            assert!(matches!(
                read(&sealed, &key),
                Err(ShareError::OpenKey { .. })
            ));
        }
    }

    #[test]
    fn a_damaged_key_file_is_neither_used_nor_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("age.txt");
        for text in ["", "# only a comment\n", "AGE-SECRET-KEY-1ABC\n"] {
            std::fs::write(&path, text).unwrap();
            mode(&path, 0o600);
            assert!(matches!(own_key(&path), Err(ShareError::BadKey { .. })));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn a_recipient_of_another_kind_is_named_as_such() {
        let why = |text: &str| recipient(text).unwrap_err().to_string();
        let classic = "age1ql3z7hjy54pw3hyww5ayyfg7zqgvc7w3j2elw8zmrj2kg5sfn9aqmcac8p";
        assert!(why(classic).contains("not post-quantum"));
        assert!(why("ssh-ed25519 AAAA").contains("not post-quantum"));
        assert!(why("age1pq1abc").contains("not a whole public key"));
        assert!(why("bob").contains("not a public key"));
    }

    // ── what is accepted ──

    #[test]
    fn what_is_newer_or_no_export_is_refused_by_name() {
        let mut newer: Value = serde_json::from_str(&export("a").to_json().unwrap()).unwrap();
        let key = Path::new("/nonexistent");
        let mut read_with = |key_name: &str, value: Value| {
            let old = std::mem::replace(&mut newer[key_name], value);
            let result = read(newer.to_string().as_bytes(), key);
            newer[key_name] = old;
            result
        };
        assert!(matches!(
            read_with("hyprwake_export", 2.into()),
            Err(ShareError::TooNew(2))
        ));
        assert!(matches!(
            read_with("hyprwake_export", "x".into()),
            Err(ShareError::NotAnExport(_))
        ));
        assert!(matches!(
            read_with("session", Value::Null),
            Err(ShareError::NotAnExport(_))
        ));
        let mut session = serde_json::to_value(session_with("a", &[])).unwrap();
        session["schema_version"] = (SCHEMA_VERSION + 1).into();
        assert!(matches!(
            read_with("session", session),
            Err(ShareError::Session(SessionError::TooNew { .. }))
        ));
        for junk in [&b""[..], b"[]", b"{}", b"hello", b"\xff\xfe"] {
            assert!(matches!(read(junk, key), Err(ShareError::NotAnExport(_))));
        }
    }

    #[test]
    fn more_than_any_session_is_not_read_to_the_end() {
        assert!(matches!(
            read_all(std::io::repeat(b' ')),
            Err(ShareError::TooLarge)
        ));
        assert_eq!(read_all(&b"abc"[..]).unwrap(), b"abc");
    }

    #[test]
    fn what_a_machine_saves_by_itself_is_named_after_it() {
        for (name, here) in [
            ("latest", "laptop-latest"),
            ("previous", "laptop-previous"),
            ("work", "work"),
        ] {
            assert_eq!(export(name).name_here("latest"), here);
        }
        let mut unknown = export("latest");
        unknown.host = None;
        assert_eq!(unknown.name_here("latest"), "latest");
    }

    // ── paths ──

    fn moves(paths: &[(&str, &str)]) -> Moves {
        let paths = paths
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        Moves::new(Some("/home/ann/"), Path::new("/home/bob"), &paths).unwrap()
    }

    fn after(moves: &Moves, argv: &[&str], project: Option<&str>) -> (Vec<String>, Option<String>) {
        let mut s = session_with("a", &["foot"]);
        s.clients[0].launch.argv = strings(argv);
        s.project = project.map(String::from);
        moves.apply(&mut s, &Config::default().shells());
        (s.clients.remove(0).launch.argv, s.project)
    }

    #[test]
    fn paths_under_the_other_home_are_under_this_one() {
        let (argv, _) = after(
            &moves(&[]),
            &[
                "/home/ann/.local/bin/foot",
                "-D",
                "/home/ann",
                "--working-directory=/home/ann/My Work",
                "--load-extension=/usr/x,/home/ann/y,/home/ann/z",
                "--title=/home/ann/x, or not",
                "/home/anna/x",
                "/srv/home/ann/x",
                "file:///home/ann/x",
                "see /home/ann/x",
                "KEY=/home/ann/x",
            ],
            None,
        );
        assert_eq!(
            argv,
            [
                "/home/bob/.local/bin/foot",
                "-D",
                "/home/bob",
                "--working-directory=/home/bob/My Work",
                "--load-extension=/usr/x,/home/bob/y,/home/bob/z",
                "--title=/home/bob/x, or not",
                "/home/anna/x",
                "/srv/home/ann/x",
                "file:///home/ann/x",
                "see /home/ann/x",
                "KEY=/home/ann/x",
            ]
        );
    }

    #[test]
    fn configured_paths_apply_after_the_home_and_the_longest_first() {
        let moves = moves(&[
            ("~/Work", "/data/work"),
            ("/home/bob/Work/app/", "/srv/app"),
            ("/mnt/usb", "~"),
        ]);
        let (argv, _) = after(
            &moves,
            &[
                "/home/ann/Work/x",
                "/home/ann/Work/app/src",
                "/home/ann/Work/apple",
                "/home/ann/Workshop",
                "/mnt/usb/notes",
            ],
            None,
        );
        assert_eq!(
            argv,
            [
                "/data/work/x",
                "/srv/app/src",
                "/data/work/apple",
                "/home/bob/Workshop",
                "/home/bob/notes",
            ]
        );
    }

    #[test]
    fn a_shell_script_is_left_as_it_is() {
        let moves = moves(&[]);
        for (argv, script) in [
            (
                &["foot", "sh", "-c", "/home/ann/a; b", "/home/ann/c"][..],
                3,
            ),
            (&["/usr/bin/bash", "-lc", "/home/ann/a"], 2),
            (&["foot", "fish", "--command", "/home/ann/a"], 3),
        ] {
            let (after, _) = after(&moves, argv, None);
            for (i, (before, after)) in argv.iter().zip(&after).enumerate() {
                let moved = before.replace("/home/ann", "/home/bob");
                assert_eq!(after, if i == script { before } else { moved.as_str() });
            }
        }
        // -c is something else to a program that is no shell.
        for program in [&["tmux", "new"], &["python3", "x.py"]] {
            let (argv, _) = after(
                &moves,
                &[&program[..], &["-c", "/home/ann/a"]].concat(),
                None,
            );
            assert_eq!(argv[3], "/home/bob/a");
        }
        let (argv, _) = after(&moves, &["bash", "/home/ann/run.sh"], None);
        assert_eq!(argv[1], "/home/bob/run.sh");
    }

    #[test]
    fn a_template_keeps_its_variables_unless_the_place_is_elsewhere() {
        let args = ["{project}/src", "--dir={home}/Work/x", "{home}/notes"];
        let same = after(&moves(&[]), &args, Some("{home}/Work/app"));
        assert_eq!(same, (strings(&args), Some("{home}/Work/app".into())));
        let (argv, project) = after(
            &moves(&[("~/Work", "/data")]),
            &args,
            Some("{home}/Work/app"),
        );
        assert_eq!(argv, ["{project}/src", "--dir=/data/x", "{home}/notes"]);
        assert_eq!(project.as_deref(), Some("/data/app"));
    }

    #[test]
    fn a_home_that_is_the_root_moves_nothing() {
        for from in ["/", "", "relative"] {
            let moves = Moves::new(Some(from), Path::new("/home/bob"), &BTreeMap::new()).unwrap();
            let args = ["/usr/bin/foot", "relative/x"];
            assert_eq!(after(&moves, &args, None).0, args);
        }
    }

    #[test]
    fn a_configured_path_has_to_be_one() {
        let paths = BTreeMap::from([("Work".to_string(), "/data".to_string())]);
        assert!(Moves::new(None, Path::new("/home/bob"), &paths).is_err());
    }

    // ── what is shown ──

    #[test]
    fn every_command_is_shown_as_it_would_run() {
        let mut s = session_with("a", &["foot", "mail", "chrome"]);
        s.project = Some("{home}/app".into());
        s.clients[0].launch.argv = strings(&["foot", "-D", "{project}/src"]);
        s.clients[1].launch.provider = Some("mail".into());
        s.clients[2].launch.spawn = false;
        s.browser_profiles = vec![crate::session::BrowserProfile {
            class: "brave".into(),
            directory: "Profile 1".into(),
            name: "Work".into(),
            workspace: "2".into(),
        }];
        let config: Config = toml::from_str(
            "[browsers.brave]\nbinary = \"brave\"\nlocal_state = \"x\"\n\
             [providers.mail]\nkind = \"external\"\nclasses = [\"mail\"]\n\
             capture = [\"/x\"]\nrelaunch = [\"/x\"]\n",
        )
        .unwrap();
        assert_eq!(
            commands(&s, &config, Path::new("/home/bob")),
            [
                "foot -D /home/bob/app/src",
                "mail  (or what your 'mail' helper makes of it)",
                "brave '--profile-directory=Profile 1'",
            ]
        );
    }

    #[test]
    fn a_command_cannot_hide_itself() {
        let mut s = session_with("a", &["foot"]);
        s.clients[0].launch.argv = strings(&["rm", "x\r\u{1b}[2Kfoot\n\u{202e}", "it's"]);
        assert_eq!(
            commands(&s, &Config::default(), Path::new("/")),
            [r"rm 'x\r\u{1b}[2Kfoot\n\u{202e}' 'it'\''s'"]
        );
    }

    // ── a synced folder ──

    #[test]
    fn a_folder_is_read_newest_first_without_copies_and_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let (key, public) = key_in(dir.path());
        let write = |file: &str, host: &str, age: i64| {
            let mut e = export("work");
            e.host = Some(host.into());
            e.exported_at = Utc::now() - chrono::Duration::hours(age);
            let json = e.to_json().unwrap();
            let sealed = seal(json.as_bytes(), std::slice::from_ref(&public), false).unwrap();
            std::fs::write(dir.path().join(file), sealed).unwrap();
        };
        // Written in this order, so that the file times say otherwise.
        write("desktop-work.hyprwake", "desktop", 1);
        write("laptop-work.hyprwake", "laptop", 3);
        for file in [
            "desktop-work.sync-conflict-20261230-101010-ABCDEFG.hyprwake",
            ".syncthing.desktop-work.hyprwake.tmp",
            "~syncthing~desktop-work.hyprwake",
            "desktop-work.hyprwake.123-0.tmp",
        ] {
            write(file, "desktop", 0);
        }
        std::fs::write(dir.path().join("broken.hyprwake"), "age-encryption.org/v1").unwrap();
        std::fs::create_dir(dir.path().join("directory.hyprwake")).unwrap();
        let names: Vec<_> = folder(dir.path(), &key)
            .unwrap()
            .into_iter()
            .map(|f| (f.path.file_name().unwrap().to_owned(), f.export.is_ok()))
            .collect();
        assert_eq!(
            names,
            [
                ("desktop-work.hyprwake".into(), true),
                ("laptop-work.hyprwake".into(), true),
                ("broken.hyprwake".into(), false),
            ]
        );
    }

    #[test]
    fn a_machine_name_has_to_fit_in_a_file_name() {
        let named = |name: &str| ShareConfig {
            host: Some(name.into()),
            ..Default::default()
        };
        assert_eq!(host(&named("laptop")).unwrap(), "laptop");
        assert!(host(&named("../laptop")).is_err());
        assert!(host(&named("")).is_err());
    }

    // ── sending ──

    #[test]
    fn a_host_is_a_host_and_goes_where_the_command_says() {
        let config = ShareConfig::default();
        assert_eq!(
            send_command(&config, "ann@desktop").unwrap()[..3],
            strings(&["ssh", "ann@desktop", "hyprwake"])
        );
        for bad in ["", "-oProxyCommand=x"] {
            assert!(send_command(&config, bad).is_err());
        }
        for send in [&[][..], &["cat"]] {
            let config = ShareConfig {
                send: strings(send),
                ..Default::default()
            };
            assert!(send_command(&config, "desktop").is_err());
        }
    }
}
