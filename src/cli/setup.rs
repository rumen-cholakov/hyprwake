//! `config`, `install`, `uninstall`, `autosave`: what wires hyprwake into a
//! desktop.

use hyprwake::compositor::current;
use hyprwake::config::{config_path, sessions_dir, Config};
use hyprwake::text::count;
use hyprwake::{autosave, omarchy, service};
use std::path::Path;
use std::process::ExitCode;

pub fn config(init: bool, force: bool, settings: &Config) -> ExitCode {
    let path = config_path();
    if !init {
        println!("Config:   {}", path.display());
        println!("Sessions: {}", sessions_dir().display());
        println!("Log:      {}", hyprwake::logging::log_path().display());
        println!();
        println!("Terminals recognised: {}", {
            let providers = hyprwake::provider::ProviderSet::from_config(settings);
            let mut classes: Vec<_> = providers
                .terminals()
                .flat_map(|(p, _)| p.entry.classes.clone())
                .collect();
            classes.sort();
            classes.join(", ")
        });
        println!("Launch through uwsm:  {}", settings.use_uwsm());
        if !path.exists() {
            println!();
            println!(
                "No config file yet; defaults are in use. `hyprwake config --init` writes one."
            );
        }
        return ExitCode::SUCCESS;
    }

    if path.exists() && !force {
        eprintln!(
            "{} already exists. Use --force to overwrite.",
            path.display()
        );
        return ExitCode::FAILURE;
    }
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            eprintln!("hyprwake: {e}");
            return ExitCode::FAILURE;
        }
    }
    match std::fs::write(&path, seeded_config()) {
        Ok(()) => {
            println!("Wrote {}", path.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("hyprwake: {e}");
            ExitCode::FAILURE
        }
    }
}

/// A config file describing what is actually installed on this machine.
///
/// Written in the `[providers]` form. Terminals are only listed: the
/// built-in providers already handle every one found, and a `[providers]`
/// entry adds to the built-ins rather than replacing them, so repeating them
/// would only shadow identical defaults.
fn seeded_config() -> String {
    let defaults: Config = toml::from_str("").expect("defaults parse");
    let providers = hyprwake::provider::ProviderSet::from_config(&defaults);
    let mut out = String::from(
        "# hyprwake configuration\n\
         # Every key is optional; what follows was detected on this machine.\n\
         # `hyprwake providers` shows which provider handles each window class.\n\n",
    );

    out.push_str("[general]\n");
    out.push_str(&format!(
        "default_session = \"{}\"\n\
         sweep_timeout_secs = {}\n\
         debounce_ms = {}\n\n",
        defaults.general.default_session,
        defaults.general.sweep_timeout_secs,
        defaults.general.debounce_ms
    ));

    out.push_str("[launch]\n");
    out.push_str(&format!(
        "# uwsm-app puts restored apps in their own systemd scopes.\nuse_uwsm = {}\n\n",
        which::which("uwsm-app").is_ok()
    ));

    let mut found: Vec<String> = providers
        .terminals()
        .filter(|(_, t)| which::which(&t.binary).is_ok())
        .flat_map(|(p, _)| p.entry.classes.clone())
        .collect();
    found.sort();
    if found.is_empty() {
        out.push_str("# No terminal with a built-in provider is installed here.\n");
    } else {
        out.push_str(&format!(
            "# Terminals found here, handled by built-in providers: {}.\n",
            found.join(", ")
        ));
    }
    out.push_str("# To add another, declare it; see docs/PROVIDERS.md.\n");
    out.push_str(&commented(TERMINAL_EXAMPLE));
    out.push('\n');

    let mut browsers: Vec<_> = hyprwake::browsers::known_browsers()
        .into_iter()
        .filter(|(_, b)| hyprwake::browsers::state_path(b).exists())
        .collect();
    browsers.sort_by(|a, b| a.0.cmp(&b.0));
    if !browsers.is_empty() {
        out.push_str("# Browsers found here. Map profiles to workspaces to have each profile\n");
        out.push_str("# reopened in its own window; without a mapping the browser is restored\n");
        out.push_str("# as an ordinary window.\n");
        for (class, browser) in browsers {
            out.push_str(&commented(&browser_example(&class, &browser)));
            out.push('\n');
        }
    }
    out
}

const TERMINAL_EXAMPLE: &str = "[providers.wezterm]
kind = \"terminal\"
classes = [\"org.wezfurlong.wezterm\"]
binary = \"wezterm\"
cwd_flag = \"--cwd\"
";

/// A `[providers]` entry for a detected browser, uncommented.
fn browser_example(class: &str, browser: &hyprwake::config::BrowserConfig) -> String {
    let mut out = format!(
        "[providers.\"{class}\"]\nclasses = [\"{class}\"]\nbinary = \"{}\"\n",
        browser.binary
    );
    match browser.kind {
        hyprwake::config::BrowserKind::Chromium => {
            out.push_str("kind = \"chromium\"\n");
            out.push_str(&format!("local_state = \"{}\"\n", browser.local_state));
            out.push_str("profile_workspaces = { \"Default\" = \"2\" }\n");
            out.push_str("# Reopen each profile's tabs whatever its startup setting says.\n");
            out.push_str("restore_last_session = false\n");
        }
        hyprwake::config::BrowserKind::Firefox => {
            out.push_str("kind = \"firefox\"\n");
            out.push_str(&format!("profiles_ini = \"{}\"\n", browser.profiles_ini));
            out.push_str("profile_workspaces = { \"default-release\" = \"2\" }\n");
        }
    }
    out
}

/// Comment out every line, keeping comments that are already comments.
fn commented(block: &str) -> String {
    block
        .lines()
        .map(|l| {
            if l.starts_with('#') {
                format!("{l}\n")
            } else {
                format!("# {l}\n")
            }
        })
        .collect()
}

pub fn autosave_timer(
    now: bool,
    install: bool,
    uninstall: bool,
    config: &Config,
    dir: &Path,
) -> ExitCode {
    let systemd_dir = hyprwake::systemd::user_dir();

    if install {
        return match autosave::install(&systemd_dir) {
            Ok((service, timer)) => {
                println!("Wrote {}", service.display());
                println!("Wrote {}", timer.display());
                println!();
                println!("Enable it with:");
                println!("  systemctl --user daemon-reload");
                println!("  systemctl --user enable --now hyprwake-autosave.timer");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("hyprwake: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if uninstall {
        return match autosave::uninstall(&systemd_dir) {
            Ok(()) => {
                println!("Removed the autosave timer.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("hyprwake: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if now {
        return match autosave::run_once(dir, config) {
            Ok((saved, pruned)) => {
                println!(
                    "Autosaved {}; pruned {}.",
                    count(saved, "window"),
                    count(pruned, "old autosave")
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("hyprwake: {e}");
                ExitCode::FAILURE
            }
        };
    }

    println!(
        "Timer: {}",
        if autosave::is_installed(&systemd_dir) {
            "installed"
        } else {
            "not installed"
        }
    );
    println!("Enabled: {}", autosave::is_enabled());
    println!("Active:  {}", autosave::is_active());
    println!("Retain:  {} autosaves", config.general.autosave_retain);
    ExitCode::SUCCESS
}

/// Install the watcher unit and report what happened.
fn install_watch_service() {
    let dir = hyprwake::systemd::user_dir();
    match service::install(&dir) {
        Ok(path) => {
            println!("Wrote {}", path.display());
            if service::enable() {
                println!("Started {} (restarts itself if it dies)", service::UNIT);
            } else {
                println!(
                    "Enable it with: systemctl --user enable --now {}",
                    service::UNIT
                );
            }
        }
        Err(e) => eprintln!("hyprwake: could not write the watcher unit: {e}"),
    }
}

pub fn install(max_age: &str) -> ExitCode {
    install_watch_service();

    if !omarchy::is_omarchy() {
        println!();
        let desktop = current();
        println!("This is not an Omarchy system, so there are no hooks to install.");
        println!("Add this to your {} startup instead:\n", desktop.name());
        println!("{}", desktop.startup(&hyprwake::systemd::binary(), max_age));
        return ExitCode::SUCCESS;
    }
    let Some(hooks) = omarchy::hooks_dir() else {
        eprintln!("hyprwake: cannot locate ~/.config/omarchy/hooks");
        return ExitCode::FAILURE;
    };
    match omarchy::install(&hooks, max_age) {
        Ok(installed) => {
            for path in &installed.written {
                println!("Wrote {}", path.display());
            }
            println!();
            println!("Restore runs at boot; the watcher keeps the session fresh.");
            println!("Save one now with `hyprwake save` so there is something to restore.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("hyprwake: {e}");
            ExitCode::FAILURE
        }
    }
}

pub fn uninstall() -> ExitCode {
    match service::uninstall(&hyprwake::systemd::user_dir()) {
        Ok(true) => println!("Removed {}", service::UNIT),
        Ok(false) => {}
        Err(e) => eprintln!("hyprwake: could not remove the watcher unit: {e}"),
    }
    let Some(hooks) = omarchy::hooks_dir() else {
        println!("Nothing to remove.");
        return ExitCode::SUCCESS;
    };
    match omarchy::uninstall(&hooks) {
        Ok(removed) if removed.is_empty() => {
            println!("No hyprwake hooks were installed.");
            ExitCode::SUCCESS
        }
        Ok(removed) => {
            for path in removed {
                println!("Removed {}", path.display());
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("hyprwake: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyprwake::provider::ProviderSet;

    #[test]
    fn the_seeded_config_parses_and_changes_nothing_builtin() {
        let seeded: Config = toml::from_str(&seeded_config()).expect("seeded config parses");
        let defaults: Config = toml::from_str("").unwrap();
        let (a, b) = (
            ProviderSet::from_config(&seeded),
            ProviderSet::from_config(&defaults),
        );
        for class in [
            "foot",
            "org.omarchy.terminal",
            "kitty",
            "Alacritty",
            "obsidian",
        ] {
            assert_eq!(a.resolve(class).key, b.resolve(class).key, "{class}");
        }
        assert!(a.problems().is_empty(), "{:?}", a.problems());
    }

    #[test]
    fn every_commented_example_parses_once_uncommented() {
        let chromium = hyprwake::config::BrowserConfig {
            binary: "google-chrome-stable".into(),
            kind: hyprwake::config::BrowserKind::Chromium,
            local_state: "google-chrome/Local State".into(),
            profiles_ini: String::new(),
            profile_workspaces: Default::default(),
            default_workspace: None,
            restore_last_session: false,
        };
        let firefox = hyprwake::config::BrowserConfig {
            binary: "zen-browser".into(),
            kind: hyprwake::config::BrowserKind::Firefox,
            local_state: String::new(),
            profiles_ini: ".zen/profiles.ini".into(),
            profile_workspaces: Default::default(),
            default_workspace: None,
            restore_last_session: false,
        };
        for (text, class, kind) in [
            (
                TERMINAL_EXAMPLE.to_string(),
                "org.wezfurlong.wezterm",
                "terminal",
            ),
            (
                browser_example("google-chrome", &chromium),
                "google-chrome",
                "chromium",
            ),
            (
                browser_example("zen-alpha", &firefox),
                "zen-alpha",
                "firefox",
            ),
        ] {
            let config: Config = toml::from_str(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
            let set = ProviderSet::from_config(&config);
            assert_eq!(set.resolve(class).spec.kind(), kind, "{text}");
        }
    }
}
