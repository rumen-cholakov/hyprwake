//! A session taken from one machine to another, each a home of its own.

use assert_cmd::Command;
use predicates::prelude::*;
use predicates::str::contains;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

struct Machine {
    dir: tempfile::TempDir,
}

impl Machine {
    /// A machine with a name, which two of them on one test runner need.
    fn new(host: &str, config: &str) -> Self {
        let machine = Machine {
            dir: tempfile::TempDir::new().unwrap(),
        };
        let path = machine.path(".config/hyprwake/config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("{config}\n[share]\nhost = \"{host}\"\n")).unwrap();
        machine
    }

    fn path(&self, below_home: &str) -> PathBuf {
        self.dir.path().join(below_home)
    }

    fn hyprwake(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hyprwake"));
        cmd.args(args)
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.path(".config"))
            .env("XDG_DATA_HOME", self.path(".local/share"))
            .env("XDG_STATE_HOME", self.path(".local/state"))
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .current_dir(self.dir.path());
        cmd
    }

    fn stored(&self, name: &str) -> PathBuf {
        self.path(&format!(".local/share/hyprwake/sessions/{name}.json"))
    }

    /// Store a session whose one terminal is in this machine's home.
    fn save(&self, name: &str) {
        let text = std::fs::read_to_string("tests/fixtures/session-v1.json").unwrap();
        let home = self.dir.path().to_str().unwrap();
        let mut session: serde_json::Value =
            serde_json::from_str(&text.replace("/home/user", home)).unwrap();
        session["name"] = name.into();
        let path = self.stored(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, session.to_string()).unwrap();
    }

    fn session(&self, name: &str) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.stored(name)).unwrap()).unwrap()
    }

    fn key(&self) -> String {
        let out = self.hyprwake(&["key"]).output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn export(&self, args: &[&str]) -> Vec<u8> {
        let mut all = vec!["export"];
        all.extend(args);
        let out = self.hyprwake(&all).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    }
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn a_session_goes_to_another_machine_and_its_paths_with_it() {
    let laptop = Machine::new("laptop", "");
    let desktop = Machine::new("desktop", "[paths]\n\"~/projects\" = \"/srv/projects\"\n");
    laptop.save("work");
    let sealed = laptop.export(&["work", "--to", &desktop.key()]);
    assert!(sealed.starts_with(b"age-encryption.org/v1\n"));
    assert!(!String::from_utf8_lossy(&sealed).contains("projects"));

    // Not even the machine it came from can open it.
    laptop
        .hyprwake(&["import", "-", "--as", "copy", "--yes"])
        .write_stdin(sealed.clone())
        .assert()
        .failure()
        .stderr(contains("no key here"));
    laptop.key();
    laptop
        .hyprwake(&["import", "-", "--as", "copy", "--yes"])
        .write_stdin(sealed.clone())
        .assert()
        .failure()
        .stderr(contains("another key than yours"));
    assert!(!laptop.stored("copy").exists());

    desktop
        .hyprwake(&["import", "-", "--yes"])
        .write_stdin(sealed)
        .assert()
        .success()
        .stdout(contains("Stored 'work' from laptop"))
        .stdout(contains("hyprwake restore 'work'"));
    let session = desktop.session("work").to_string();
    assert!(session.contains("/srv/projects/api"), "{session}");
    assert!(!session.contains(text(laptop.dir.path())), "{session}");
    desktop
        .hyprwake(&["list"])
        .assert()
        .success()
        .stdout(contains("work"));
}

#[test]
fn an_import_shows_the_commands_and_stores_nothing_unasked() {
    let laptop = Machine::new("laptop", "");
    let desktop = Machine::new("desktop", "");
    laptop.save("work");
    let plain = laptop.export(&["work", "--plain"]);
    assert!(plain.starts_with(b"{\n"));
    desktop
        .hyprwake(&["import", "-"])
        .write_stdin(plain.clone())
        .assert()
        .failure()
        .stderr(contains(format!(
            "foot -D {}/projects/api",
            text(desktop.dir.path())
        )))
        .stderr(contains("--yes"));
    assert!(!desktop.stored("work").exists());
}

#[test]
fn a_session_of_the_same_name_is_replaced_only_when_told_to() {
    let laptop = Machine::new("laptop", "");
    let desktop = Machine::new("desktop", "");
    laptop.save("work");
    desktop.save("work");
    let before = desktop.session("work");
    let file = laptop.path("work.hyprwake");
    laptop
        .hyprwake(&[
            "export",
            "work",
            "--to",
            &desktop.key(),
            "-o",
            "work.hyprwake",
        ])
        .assert()
        .success()
        .stdout(contains("Wrote work.hyprwake"));
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    desktop
        .hyprwake(&["import", text(&file), "--yes"])
        .assert()
        .failure()
        .stderr(contains("already exists"));
    assert_eq!(desktop.session("work"), before);
    desktop
        .hyprwake(&["import", text(&file), "--yes", "--as", "other"])
        .assert()
        .success();
    assert_eq!(desktop.session("other")["name"], "other");
    desktop
        .hyprwake(&["import", text(&file), "--yes", "--force"])
        .assert()
        .success()
        .stdout(contains("in its history"));
    desktop
        .hyprwake(&["history", "work"])
        .assert()
        .success()
        .stdout(contains("window"));
}

#[test]
fn a_name_that_is_a_path_is_refused() {
    let laptop = Machine::new("laptop", "");
    laptop.save("work");
    let plain = String::from_utf8(laptop.export(&["work", "--plain"])).unwrap();
    let desktop = Machine::new("desktop", "");
    let bad = plain.replace("\"name\": \"work\"", "\"name\": \"../../\\u001b[2Kwork\"");
    assert_ne!(bad, plain);
    desktop
        .hyprwake(&["import", "-", "--yes", "--force"])
        .write_stdin(bad)
        .assert()
        .failure()
        .stderr(contains("cannot name a session").and(contains("\u{1b}").not()));
    desktop
        .hyprwake(&["import", "-", "--yes", "--as", "../work"])
        .write_stdin(plain)
        .assert()
        .failure()
        .stderr(contains("cannot name a session"));
    laptop
        .hyprwake(&["export", "../work"])
        .assert()
        .failure()
        .stderr(contains("cannot name a session"));
}

#[test]
fn an_export_to_a_pipe_by_name_is_nothing_but_the_export() {
    let laptop = Machine::new("laptop", "");
    laptop.save("work");
    let plain = laptop.export(&["work", "--plain", "-o", "/dev/stdout"]);
    serde_json::from_slice::<serde_json::Value>(&plain).unwrap();
}

#[test]
fn a_session_from_a_newer_hyprwake_is_refused_by_name() {
    let laptop = Machine::new("laptop", "");
    laptop.save("work");
    let plain = String::from_utf8(laptop.export(&["work", "--plain"])).unwrap();
    let newer = plain.replace("\"schema_version\": 2", "\"schema_version\": 99");
    assert_ne!(newer, plain);
    laptop
        .hyprwake(&["import", "-", "--yes", "--force"])
        .write_stdin(newer)
        .assert()
        .failure()
        .stderr(contains("upgrade hyprwake"));
}

#[test]
fn a_file_cut_short_changes_nothing() {
    let laptop = Machine::new("laptop", "");
    laptop.save("work");
    let sealed = laptop.export(&["work"]);
    laptop
        .hyprwake(&["import", "-", "--yes", "--force"])
        .write_stdin(&sealed[..sealed.len() - 10])
        .assert()
        .failure()
        .stderr(contains("damaged or incomplete"));
}

#[test]
fn a_key_others_can_read_is_refused_everywhere() {
    let laptop = Machine::new("laptop", "");
    laptop.save("work");
    let public = laptop.key();
    assert!(public.starts_with("age1pq1"));
    assert_eq!(laptop.key(), public);
    let sealed = laptop.export(&["work"]);
    let key = laptop.path(".config/hyprwake/age.txt");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o640)).unwrap();
    for args in [&["key"][..], &["export", "work"], &["import", "-", "--yes"]] {
        laptop
            .hyprwake(args)
            .write_stdin(sealed.clone())
            .assert()
            .failure()
            .stdout(predicate::str::is_empty())
            .stderr(contains("chmod 600"));
    }
}

#[test]
fn machines_share_a_folder_without_touching_each_others_files() {
    let laptop = Machine::new("laptop", "");
    let desktop = Machine::new("desktop", "");
    let keys = [laptop.key(), desktop.key()];
    let folder = tempfile::TempDir::new().unwrap();
    let dir = text(folder.path());
    laptop.save("latest");
    desktop.save("latest");
    let to = ["--to", &keys[0], "--to", &keys[1], "-o", dir];
    for machine in [&laptop, &desktop] {
        machine.export(&[&["latest"][..], &to].concat());
    }
    // As Syncthing leaves them, and newer than either.
    for name in [
        "laptop-latest.sync-conflict-20261230-101010-ABCDEFG.hyprwake",
        ".syncthing.laptop-latest.hyprwake.tmp",
    ] {
        std::fs::write(folder.path().join(name), "not this one").unwrap();
    }
    let mut names: Vec<_> = std::fs::read_dir(folder.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| !n.contains("sync"))
        .collect();
    names.sort();
    assert_eq!(names, ["desktop-latest.hyprwake", "laptop-latest.hyprwake"]);

    // The desktop's own is the newer one, and is passed over.
    desktop
        .hyprwake(&["import", dir, "--yes"])
        .assert()
        .success()
        .stdout(contains("the newest from another machine"))
        .stdout(contains("by this machine"))
        .stdout(contains("sync-conflict").not())
        .stdout(contains("Stored 'laptop-latest'"));
    assert!(desktop.stored("latest").exists());
    assert!(desktop.stored("laptop-latest").exists());

    std::fs::remove_file(folder.path().join("laptop-latest.hyprwake")).unwrap();
    desktop
        .hyprwake(&["import", dir, "--yes", "--force"])
        .assert()
        .failure()
        .stderr(contains("nothing in it is from another machine"));
}

/// The stand-in for ssh runs the other machine's hyprwake, with the arguments
/// ssh would have been given.
#[test]
fn a_session_is_sent_through_the_configured_command() {
    let desktop = Machine::new("desktop", "");
    let scripts = tempfile::TempDir::new().unwrap();
    let ssh = scripts.path().join("ssh");
    std::fs::write(
        &ssh,
        format!(
            "#!/bin/sh\necho \"$@\" > {dir}/args\n[ \"$1\" = desktop ] || exit 7\nshift 2\n\
             HOME={home} XDG_CONFIG_HOME={home}/.config XDG_DATA_HOME={home}/.local/share \
             XDG_STATE_HOME={home}/.local/state exec {exe} \"$@\"\n",
            dir = text(scripts.path()),
            home = text(desktop.dir.path()),
            exe = env!("CARGO_BIN_EXE_hyprwake"),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let laptop = Machine::new("laptop", "");
    laptop.save("latest");
    let path = format!(
        "{}:{}",
        text(scripts.path()),
        std::env::var("PATH").unwrap()
    );
    let send = |args: &[&str]| {
        let mut cmd = laptop.hyprwake(args);
        cmd.env("PATH", &path);
        cmd
    };
    for _ in 0..2 {
        send(&["send", "desktop"])
            .assert()
            .success()
            .stdout(contains("Stored 'laptop-latest' from laptop"));
    }
    assert_eq!(
        std::fs::read_to_string(scripts.path().join("args")).unwrap(),
        "desktop hyprwake import - --yes --force\n"
    );
    assert!(desktop.stored("laptop-latest").exists());

    send(&["send", "elsewhere"])
        .assert()
        .failure()
        .stderr(contains("was not sent"));
    send(&["send", "--", "-oProxyCommand=touch pwned"])
        .assert()
        .failure()
        .stderr(contains("is not a host"));
    assert!(!laptop.path("pwned").exists());
}
