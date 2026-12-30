//! Web apps: a site in a window of its own, drawn by a Chromium browser.
//!
//! Their windows belong to the browser's one process, whose command line says
//! nothing about them. What it calls the window does: the site or the id of
//! the installed app, and the profile. The browser does not bring them back
//! with its session, and one opened before the browser costs it that session:
//! the browser is then running already and starts with a new tab. (Measured
//! with Chromium 157.)

/// What a window's class says about the web app in it.
#[derive(Debug, Clone, PartialEq)]
pub struct WebApp {
    what: What,
    profile: String,
}

#[derive(Debug, Clone, PartialEq)]
enum What {
    Installed(String),
    /// The address, the way [`as_class`] writes it.
    Site(String),
}

/// `chrome-<app>-<profile>`, whichever browser it is.
pub fn parse(class: &str) -> Option<WebApp> {
    let (browser, rest) = class.split_once('-')?;
    if !matches!(
        browser,
        "chrome" | "chromium" | "brave" | "msedge" | "vivaldi"
    ) {
        return None;
    }
    let (what, profile) = rest.rsplit_once('-')?;
    let numbered = profile
        .strip_prefix("Profile_")
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let profile = match numbered {
        Some(n) => format!("Profile {n}"),
        None if profile == "Default" => profile.to_string(),
        None => return None,
    };
    let is_id = what.len() == 32 && what.bytes().all(|b| (b'a'..=b'p').contains(&b));
    let what = if is_id {
        What::Installed(what.to_string())
    } else if what.contains("__") {
        What::Site(what.to_string())
    } else {
        return None;
    };
    Some(WebApp { what, profile })
}

/// An address the way it appears in a class: `https://a.b:80/c/d?e` is
/// `a.b__c_d`.
fn as_class(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    let (host, path) = rest[..end].split_once('/').unwrap_or((&rest[..end], ""));
    let host = host.rsplit('@').next()?.split(':').next()?;
    Some(format!("{host}__{}", path.replace('/', "_")))
}

impl WebApp {
    /// What opens it again: the command of its running `browser` without what
    /// that was started for, and the app. The class has lost some of an
    /// address, so one of the `launchers` on this machine that would give the
    /// same class knows better.
    pub fn command(&self, browser: Vec<String>, launchers: &[Vec<String>]) -> Vec<String> {
        const ELSE: &[&str] = &[
            "--app",
            "--app-id",
            "--profile-directory",
            "--new-window",
            "--restore-last-session",
            "--incognito",
        ];
        let mut out: Vec<String> = browser
            .iter()
            .enumerate()
            .filter(|(n, arg)| {
                let flag = arg.split('=').next().unwrap_or(arg);
                // `flatpak run org.x.Y` is all program.
                *n == 0 || browser[0] == "flatpak" || arg.starts_with("--") && !ELSE.contains(&flag)
            })
            .map(|(_, arg)| arg.clone())
            .collect();
        out.push(format!("--profile-directory={}", self.profile));
        out.push(match &self.what {
            What::Installed(id) => format!("--app-id={id}"),
            What::Site(site) => {
                let known = launchers
                    .iter()
                    .flatten()
                    .map(|arg| arg.strip_prefix("--app=").unwrap_or(arg))
                    .find(|url| as_class(url).as_ref() == Some(site));
                format!("--app={}", known.map_or_else(|| guess(site), String::from))
            }
        });
        out
    }
}

/// The likeliest address for a class.
fn guess(site: &str) -> String {
    let (host, path) = site.split_once("__").unwrap_or((site, ""));
    let scheme = if host == "localhost" { "http" } else { "https" };
    format!("{scheme}://{host}/{}", path.replace('_', "/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn opened(class: &str, launchers: &[Vec<String>]) -> String {
        let browser = argv(&[
            "/usr/bin/chromium",
            "--ozone-platform=wayland",
            "--new-window",
            "x.org",
        ]);
        parse(class).unwrap().command(browser, launchers).join(" ")
    }

    #[test]
    fn the_class_says_which_app_and_profile_it_is() {
        // Both as Chromium 157 names them.
        assert_eq!(
            opened("chrome-mail.example.test__mail_u_x_0-Default", &[]),
            "/usr/bin/chromium --ozone-platform=wayland --profile-directory=Default \
             --app=https://mail.example.test/mail/u/x/0"
        );
        assert_eq!(
            opened("chrome-localhost__-Profile_1", &[]),
            "/usr/bin/chromium --ozone-platform=wayland --profile-directory=Profile 1 \
             --app=http://localhost/"
        );
        let id = "cinhimbnkkaeohfgghhklpknlkffjgod";
        assert!(opened(&format!("chrome-{id}-Default"), &[]).ends_with(&format!("--app-id={id}")));
    }

    #[test]
    fn a_launcher_knows_what_the_class_has_lost() {
        let launchers = [
            argv(&[
                "omarchy-launch-webapp",
                "https://mail.example.test/mail/u_x/0?q=1",
            ]),
            argv(&["chromium", "--app=http://localhost:8080"]),
        ];
        assert!(
            opened("chrome-mail.example.test__mail_u_x_0-Default", &launchers)
                .ends_with("--app=https://mail.example.test/mail/u_x/0?q=1")
        );
        assert!(opened("chrome-localhost__-Default", &launchers)
            .ends_with("--app=http://localhost:8080"));
    }

    #[test]
    fn other_windows_are_not_web_apps() {
        for class in [
            "google-chrome",
            "chromium",
            "chrome-x-Default",
            "foot-a__b-Default",
            "chrome-a__b-Work",
        ] {
            assert_eq!(parse(class), None, "{class}");
        }
    }
}
