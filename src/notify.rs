//! One desktop notification when something unattended happened.
//!
//! A restore at boot prints to nowhere. Its log says what went wrong, but
//! only to someone who already suspects that something did.

/// Show `body` under `title`, if there is anything to show it. Never fails
/// and never waits: whatever it reports on has already happened.
pub fn send(title: &str, body: &str) {
    crate::logging::log(format!("notify: {title}: {body}"));
    #[cfg(not(test))]
    {
        let sent = std::process::Command::new("notify-send")
            .args(["--app-name=hyprwake", "--", title, body])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Err(e) = sent {
            crate::logging::log(format!("notify: notify-send: {e}"));
        }
    }
}
