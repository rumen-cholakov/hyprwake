//! Command lines that still work tomorrow.
//!
//! `/proc/<pid>/cmdline` says how a process was started, which is not always
//! how to start it: inside a Flatpak it names a path only the sandbox has,
//! from an AppImage one under a mount that goes with the process, and from a
//! Nix wrapper the program without the environment the wrapper sets up.

use crate::process::ProcessInfoProvider;
use std::path::{Path, PathBuf};

/// `argv` as it can be run again, or `None` when nothing is known that could.
/// `class` is only used to look for a `.desktop` file, when what the process
/// says about itself does not lead to a program.
pub fn runnable(
    argv: Option<Vec<String>>,
    pid: i32,
    class: &str,
    process: &dyn ProcessInfoProvider,
) -> Option<Vec<String>> {
    if draws_for_others(pid, process) {
        return process.desktop_command(class);
    }
    if let Some(app) = process.flatpak_app(pid) {
        return Some(vec!["flatpak".into(), "run".into(), app]);
    }
    // Known to be running, with nothing to say for itself: whoever
    // configured a binary for it knows more.
    let silent = argv.as_ref().is_some_and(Vec::is_empty);
    let argv = argv
        .filter(|a| !a.is_empty())
        .map(|a| match process.env(pid, "APPIMAGE") {
            Some(image) => from_appimage(a, image),
            None => unwrapped(a, process),
        });
    match argv {
        Some(argv) if process.can_run(&argv[0]) => Some(argv),
        // Better a command that looks wrong than none: a program that is
        // not there now may be back after an update.
        argv => process
            .desktop_command(class)
            .or(argv)
            .or(silent.then(Vec::new)),
    }
}

/// A Chromium browser by the script that started it, not the program that one
/// runs: without what the script sets, the windows of Chromium itself have
/// another class, and window rules and a restore miss them.
pub fn by_launcher(
    mut argv: Vec<String>,
    pid: i32,
    process: &dyn ProcessInfoProvider,
) -> Vec<String> {
    let script = process.env(pid, "CHROME_WRAPPER");
    if let (Some(script), Some(program)) = (script.filter(|s| process.can_run(s)), argv.first_mut())
    {
        *program = script;
    }
    argv
}

/// Whether a window's process only passes on what X11 programs draw, as
/// niri's does. Which program that is, nobody says.
pub fn draws_for_others(pid: i32, process: &dyn ProcessInfoProvider) -> bool {
    // The kernel keeps 15 characters of a name.
    process
        .comm(pid)
        .is_some_and(|name| "xwayland-satellite".starts_with(&name) && name.len() == 15)
}

/// The image itself, not the mount it runs from.
fn from_appimage(argv: Vec<String>, image: String) -> Vec<String> {
    let mounted = |a: &String| a.contains("/.mount_");
    std::iter::once(image)
        .chain(argv.into_iter().skip(1).filter(|a| !mounted(a)))
        .collect()
}

/// `…/bin/.foo-wrapped` is what Nix's `…/bin/foo` runs.
fn unwrapped(mut argv: Vec<String>, process: &dyn ProcessInfoProvider) -> Vec<String> {
    let path = Path::new(&argv[0]);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix('.')?.strip_suffix("-wrapped"));
    if let Some(name) = name {
        let wrapper = path.with_file_name(name).display().to_string();
        argv[0] = if process.can_run(&wrapper) {
            wrapper
        } else {
            name.to_string()
        };
    }
    argv
}

/// The command of the `.desktop` file for a window class, from the first of
/// `dirs` that has one: the file that says so (`StartupWMClass`), or else the
/// one named after the class.
pub fn desktop_command(class: &str, dirs: &[PathBuf]) -> Option<Vec<String>> {
    let mut by_name = None;
    for (path, text) in entries(dirs) {
        let Some(exec) = value(&text, "Exec") else {
            continue;
        };
        if value(&text, "StartupWMClass").is_some_and(|c| c.eq_ignore_ascii_case(class)) {
            return parse_exec(exec);
        }
        let stem = path.file_stem().and_then(|s| s.to_str());
        if by_name.is_none() && stem.is_some_and(|s| s.eq_ignore_ascii_case(class)) {
            by_name = parse_exec(exec);
        }
    }
    by_name
}

/// The commands of all `.desktop` files in `dirs`.
pub fn desktop_commands(dirs: &[PathBuf]) -> Vec<Vec<String>> {
    entries(dirs)
        .filter_map(|(_, text)| value(&text, "Exec").and_then(parse_exec))
        .collect()
}

/// The `.desktop` files in `dirs` and what is in them.
fn entries(dirs: &[PathBuf]) -> impl Iterator<Item = (PathBuf, String)> + '_ {
    dirs.iter()
        .flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten().flatten())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "desktop"))
        .filter_map(|path| Some((std::fs::read_to_string(&path).ok()?, path)))
        .map(|(text, path)| (path, text))
}

/// A key of the `[Desktop Entry]` section; actions have sections of their own.
fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .skip_while(|l| l.trim() != "[Desktop Entry]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key))
        .map(|(_, v)| v.trim())
}

/// An `Exec` line as arguments, without the `%f`-like fields.
fn parse_exec(exec: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            '\\' if quoted => word.get_or_insert_default().extend(chars.next()),
            '%' => match chars.next() {
                Some('%') => word.get_or_insert_default().push('%'),
                _ => continue,
            },
            c if c.is_whitespace() && !quoted => out.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[derive(Default)]
    struct Fake {
        appimage: Option<&'static str>,
        flatpak: Option<&'static str>,
        runs: Vec<&'static str>,
        desktop: Option<&'static str>,
        launcher: Option<&'static str>,
        comm: Option<&'static str>,
    }

    #[test]
    fn a_browser_is_started_by_its_script() {
        let argv = || vec!["/usr/lib/chromium/chromium".to_string(), "--x".into()];
        let started = |runs: &[&'static str]| {
            let fake = Fake {
                launcher: Some("/usr/bin/chromium"),
                runs: runs.to_vec(),
                ..Default::default()
            };
            by_launcher(argv(), 1, &fake).join(" ")
        };
        assert_eq!(started(&["/usr/bin/chromium"]), "/usr/bin/chromium --x");
        assert_eq!(started(&[]), "/usr/lib/chromium/chromium --x", "it is gone");
    }

    impl ProcessInfoProvider for Fake {
        fn cmdline(&self, _: i32) -> Option<Vec<String>> {
            None
        }
        fn cwd(&self, _: i32) -> Option<PathBuf> {
            None
        }
        fn comm(&self, _: i32) -> Option<String> {
            self.comm.map(String::from)
        }
        fn children(&self, _: i32) -> Vec<i32> {
            vec![]
        }
        fn open_files(&self, _: i32) -> Vec<String> {
            vec![]
        }
        fn exe(&self, _: i32) -> Option<PathBuf> {
            None
        }
        fn env(&self, _: i32, name: &str) -> Option<String> {
            match name {
                "APPIMAGE" => self.appimage.map(String::from),
                "CHROME_WRAPPER" => self.launcher.map(String::from),
                _ => None,
            }
        }
        fn flatpak_app(&self, _: i32) -> Option<String> {
            self.flatpak.map(String::from)
        }
        fn can_run(&self, program: &str) -> bool {
            self.runs.contains(&program)
        }
        fn desktop_command(&self, _: &str) -> Option<Vec<String>> {
            self.desktop.map(|d| vec![d.to_string()])
        }
    }

    fn run(argv: &[&str], fake: Fake) -> Vec<String> {
        let argv = argv.iter().map(|a| a.to_string()).collect();
        runnable(Some(argv), 1, "x", &fake).unwrap()
    }

    #[test]
    fn a_flatpak_is_run_by_its_id() {
        let fake = Fake {
            flatpak: Some("org.gimp.GIMP"),
            ..Default::default()
        };
        assert_eq!(
            run(&["/app/bin/gimp-3.0"], fake),
            ["flatpak", "run", "org.gimp.GIMP"]
        );
    }

    #[test]
    fn an_x11_program_behind_a_bridge_is_run_by_its_desktop_file() {
        let bridge = |desktop| Fake {
            comm: Some("xwayland-satell"),
            runs: vec!["xwayland-satellite"],
            desktop,
            ..Default::default()
        };
        assert_eq!(run(&["xwayland-satellite"], bridge(Some("gimp"))), ["gimp"]);
        let argv = Some(vec!["xwayland-satellite".to_string()]);
        assert_eq!(runnable(argv, 1, "x", &bridge(None)), None);
    }

    #[test]
    fn an_appimage_is_run_by_its_file() {
        let fake = Fake {
            appimage: Some("/home/me/Apps/Tool.AppImage"),
            runs: vec!["/home/me/Apps/Tool.AppImage"],
            ..Default::default()
        };
        assert_eq!(
            run(
                &[
                    "/tmp/.mount_ToolAb1/tool",
                    "/tmp/.mount_ToolAb1/app.asar",
                    "--dark"
                ],
                fake
            ),
            ["/home/me/Apps/Tool.AppImage", "--dark"]
        );
    }

    #[test]
    fn a_nix_wrapper_is_run_rather_than_what_it_wraps() {
        let fake = Fake {
            runs: vec!["/nix/store/abc/bin/zathura"],
            ..Default::default()
        };
        assert_eq!(
            run(&["/nix/store/abc/bin/.zathura-wrapped", "a.pdf"], fake),
            ["/nix/store/abc/bin/zathura", "a.pdf"]
        );
    }

    #[test]
    fn a_program_that_is_not_there_falls_back_to_its_desktop_file() {
        let gone = |desktop| Fake {
            desktop,
            ..Default::default()
        };
        assert_eq!(run(&["/opt/old/app"], gone(Some("app"))), ["app"]);
        assert_eq!(run(&["/opt/old/app"], gone(None)), ["/opt/old/app"]);
        assert_eq!(
            runnable(None, 1, "x", &gone(Some("app"))),
            Some(vec!["app".to_string()])
        );
        assert_eq!(runnable(None, 1, "x", &gone(None)), None);
    }

    #[test]
    fn desktop_files_are_found_by_what_they_say_before_what_they_are_called() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write(
            "code.desktop",
            "[Desktop Entry]\nExec=wrong\n[Desktop Action new]\nExec=worse\n",
        );
        write(
            "vendor-editor.desktop",
            "[Desktop Entry]\nStartupWMClass=Code\nExec=\"/opt/My Editor/code\" --new %F\n",
        );
        write(
            "mpv.desktop",
            "[Desktop Entry]\nExec=mpv --player 100%% -- %U\n",
        );
        let find = |class| desktop_command(class, &[dir.path().to_path_buf()]);
        assert_eq!(find("code").unwrap(), ["/opt/My Editor/code", "--new"]);
        assert_eq!(find("mpv").unwrap(), ["mpv", "--player", "100%", "--"]);
        assert_eq!(find("nothing"), None);
    }
}
