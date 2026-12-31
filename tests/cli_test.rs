use assert_cmd::Command;
use predicates::str::contains;

fn hyprwake() -> Command {
    // Cargo points this at the freshly built binary for integration tests.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hyprwake"));
    // Never the user's own config, sessions or log: a test that resolved a
    // session name or logged would otherwise do it in their home.
    let scratch = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-xdg");
    cmd.env("XDG_CONFIG_HOME", scratch.join("config"))
        .env("XDG_DATA_HOME", scratch.join("share"))
        .env("XDG_STATE_HOME", scratch.join("state"));
    cmd
}

#[test]
fn help_lists_the_main_commands() {
    hyprwake()
        .arg("--help")
        .assert()
        .success()
        .stdout(contains("save"))
        .stdout(contains("restore"))
        .stdout(contains("diff"))
        .stdout(contains("watch"))
        .stdout(contains("status"))
        .stdout(contains("providers"))
        .stdout(contains("doctor"))
        .stdout(contains("undo"))
        .stdout(contains("history"))
        .stdout(contains("open"));
}

#[test]
fn version_is_reported() {
    hyprwake()
        .arg("--version")
        .assert()
        .success()
        .stdout(contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn config_reports_paths_and_detected_terminals() {
    hyprwake()
        .arg("config")
        .assert()
        .success()
        .stdout(contains("config.toml"))
        .stdout(contains("Sessions:"))
        // Regression: with no config file the terminals table used to come
        // back empty, silently disabling terminal capture.
        .stdout(contains("foot"));
}

#[test]
fn an_unknown_command_fails() {
    hyprwake()
        .arg("definitely-not-a-command")
        .assert()
        .failure();
}

#[test]
fn restoring_a_missing_session_fails_cleanly() {
    hyprwake()
        .args(["restore", "no-such-session-xyz"])
        .assert()
        .failure()
        .stderr(contains("no session"));
}

#[test]
fn deleting_a_missing_session_fails_cleanly() {
    hyprwake()
        .args(["delete", "no-such-session-xyz"])
        .assert()
        .failure()
        .stderr(contains("not found"));
}

/// A hyprwake whose config directory is `dir`, so a test controls the
/// providers it sees without touching the real `~/.config`.
fn hyprwake_with_config(dir: &tempfile::TempDir, config: &str) -> Command {
    let conf = dir.path().join("hyprwake");
    std::fs::create_dir_all(&conf).unwrap();
    std::fs::write(conf.join("config.toml"), config).unwrap();
    let mut cmd = hyprwake();
    cmd.env("XDG_CONFIG_HOME", dir.path());
    cmd
}

#[test]
fn providers_lists_the_builtins_and_the_fallback() {
    let dir = tempfile::TempDir::new().unwrap();
    hyprwake_with_config(&dir, "")
        .arg("providers")
        .assert()
        .success()
        .stdout(contains("org.omarchy.terminal"))
        .stdout(contains("generic"))
        .stdout(contains("(any other class)"))
        .stdout(contains("opencode (by lookup)"));
}

#[test]
fn providers_explains_one_class() {
    let dir = tempfile::TempDir::new().unwrap();
    let config =
        "[providers.jet]\nkind = \"command\"\nclasses = [\"jetbrains-*\"]\nspawn = false\n";
    hyprwake_with_config(&dir, config)
        .args(["providers", "jetbrains-idea"])
        .assert()
        .success()
        .stdout(contains("jetbrains-idea → jet (command, [providers])"))
        .stdout(contains("matches the pattern \"jetbrains-*\""))
        .stdout(contains("never launched"));
}

#[test]
fn providers_reports_declaration_problems() {
    let dir = tempfile::TempDir::new().unwrap();
    let config = "[providers.a]\nkind = \"command\"\nclasses = [\"x\"]\n\
                  [providers.b]\nkind = \"command\"\nclasses = [\"x\"]\n";
    hyprwake_with_config(&dir, config)
        .arg("providers")
        .assert()
        .success()
        .stdout(contains("Problems:"))
        .stdout(contains("claimed by both"));
}

#[test]
fn topology_accepts_only_known_values() {
    hyprwake()
        .args(["restore", "--topology", "sideways", "--dry-run"])
        .assert()
        .failure()
        .stderr(contains("adapt"))
        .stderr(contains("saved"));
}

/// A hyprwake with a home of its own, and one session in it.
fn hyprwake_with_session(dir: &tempfile::TempDir, name: &str) -> Command {
    let sessions = dir.path().join("share/hyprwake/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let text = std::fs::read_to_string("tests/fixtures/session-v1.json").unwrap();
    let mut session: serde_json::Value = serde_json::from_str(&text).unwrap();
    session["name"] = name.into();
    std::fs::write(sessions.join(format!("{name}.json")), session.to_string()).unwrap();
    in_home(dir)
}

fn in_home(dir: &tempfile::TempDir) -> Command {
    let mut cmd = hyprwake();
    cmd.env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("XDG_DATA_HOME", dir.path().join("share"))
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env_remove("HYPRLAND_INSTANCE_SIGNATURE");
    cmd
}

#[test]
fn a_misspelt_setting_is_named_on_stderr() {
    let dir = tempfile::TempDir::new().unwrap();
    hyprwake_with_config(&dir, "[general]\ndebounce = 5\n")
        .arg("list")
        .assert()
        .success()
        .stderr(contains("general.debounce"));
}

#[test]
fn a_name_that_is_a_path_is_refused_by_every_command_that_takes_one() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("victim.json"), "{}").unwrap();
    for command in ["delete", "restore", "diff", "edit", "open", "verify"] {
        in_home(&dir)
            .args([command, "../../../victim"])
            .assert()
            .failure();
    }
    assert!(dir.path().join("victim.json").exists());
}

#[test]
fn a_deleted_session_can_be_brought_back() {
    let dir = tempfile::TempDir::new().unwrap();
    hyprwake_with_session(&dir, "work")
        .args(["delete", "work"])
        .assert()
        .success()
        .stdout(contains("--at now"));
    in_home(&dir)
        .args(["list"])
        .assert()
        .success()
        .stdout(contains("No saved"));
    in_home(&dir)
        .args(["history", "work"])
        .assert()
        .success()
        .stdout(contains("window"));
}

/// The session stays reachable under the name the message gives, whatever
/// the watcher does to the default one afterwards.
#[test]
fn a_session_too_old_to_restore_is_set_aside_and_said_so() {
    let dir = tempfile::TempDir::new().unwrap();
    hyprwake_with_session(&dir, "latest")
        .args(["restore", "--max-age", "7d"])
        .env("PATH", "/nonexistent")
        .assert()
        .success()
        .stdout(contains("hyprwake restore previous"));
    assert!(dir
        .path()
        .join("share/hyprwake/sessions/previous.json")
        .exists());
    let log = std::fs::read_to_string(dir.path().join("state/hyprwake/hyprwake.log")).unwrap();
    assert!(log.contains("restore refused"), "{log}");
}

#[test]
fn an_edit_that_breaks_a_session_is_not_stored() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("share/hyprwake/sessions/work.json");
    let mut cmd = hyprwake_with_session(&dir, "work");
    let before = std::fs::read(&path).unwrap();
    cmd.args(["edit", "work"])
        .env("VISUAL", "sh -c 'echo oops > \"$0\"'")
        .assert()
        .failure()
        .stderr(contains("unchanged"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn the_next_restore_is_skipped_once() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut on = hyprwake_with_session(&dir, "latest");
    on.args(["restore", "--skip-next"]).assert().success();
    in_home(&dir)
        .args(["status"])
        .assert()
        .success()
        .stdout(contains("will be skipped"));
    in_home(&dir)
        .args(["restore", "--reason", "boot"])
        .env("PATH", "/nonexistent")
        .assert()
        .success()
        .stdout(contains("--skip-next"));
    let status = in_home(&dir).args(["status", "--json"]).output().unwrap();
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["skip_next_restore"], false);
}

#[test]
fn completions_are_printed_whatever_the_config_says() {
    let dir = tempfile::TempDir::new().unwrap();
    hyprwake_with_config(&dir, "not toml at all [")
        .args(["completions", "bash"])
        .assert()
        .success()
        .stdout(contains("_hyprwake"))
        .stderr(predicates::str::is_empty());
}

#[test]
fn adapters_are_listed_and_off() {
    let dir = tempfile::TempDir::new().unwrap();
    in_home(&dir)
        .arg("adapters")
        .assert()
        .success()
        .stdout(contains("off  tmux"));
}

#[test]
fn a_strangers_adapter_is_added_only_after_a_yes_and_stays_off() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("theirs.toml");
    std::fs::write(
        &file,
        "[adapter]\nname = \"theirs\"\nversion = 1\n[tui]\nprograms = [\"theirs\"]\n\
         [tui.resume.theirs]\nid_command = [\"look\", \"{cwd}\"]\nargs = [\"{id}\"]\n",
    )
    .unwrap();
    let add = |answer: &str, more: &[&str]| {
        let mut cmd = in_home(&dir);
        cmd.args(["adapters", "add"]).arg(&file).args(more);
        cmd.write_stdin(answer).assert()
    };
    let listed = || in_home(&dir).arg("adapters").assert();
    for not in ["", "\n", "no\n"] {
        add(not, &[])
            .failure()
            .stdout(contains("look '{cwd}'"))
            .stderr(contains("nothing was added"));
    }
    listed().success().stdout(contains("off  theirs").count(0));
    add("y\n", &[]).success().stdout(contains("It is off"));
    listed().success().stdout(contains("off  theirs"));
    add("", &["--yes"])
        .success()
        .stdout(contains("It replaces"));
}
