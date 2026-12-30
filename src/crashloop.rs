//! Not restoring forever what may be ending the session.
//!
//! If a program in the session, or the restore itself, brings the compositor
//! down, a login that restores by itself crashes again, and again. After a
//! few restores in a few minutes the next one is left to you.

use chrono::{DateTime, Duration, Utc};
use std::path::Path;

const FILE: &str = "unattended-restores";
const TOO_MANY: usize = 3;

fn within() -> Duration {
    Duration::minutes(5)
}

fn recent(text: &str, now: DateTime<Utc>) -> Vec<DateTime<Utc>> {
    text.lines()
        .filter_map(|line| line.parse::<DateTime<Utc>>().ok())
        .filter(|at| *at <= now && now - *at < within())
        .collect()
}

/// Whether to go ahead with an unattended restore, which is then counted;
/// or why not.
pub fn check(state_dir: &Path, now: DateTime<Utc>) -> Result<(), String> {
    let path = state_dir.join(FILE);
    let mut times = recent(&std::fs::read_to_string(&path).unwrap_or_default(), now);
    if times.len() >= TOO_MANY {
        return Err(format!(
            "Not restored: this would be restore number {} in {} minutes, so something in it may \
             be ending the session. `hyprwake restore` opens it anyway.",
            times.len() + 1,
            within().num_minutes()
        ));
    }
    times.push(now);
    let lines: Vec<String> = times.iter().map(DateTime::to_rfc3339).collect();
    let kept = crate::storage::private_dir(state_dir)
        .and_then(|()| crate::storage::replace(&path, lines.join("\n").as_bytes()));
    if let Err(e) = kept {
        crate::logging::log(format!("restores could not be counted: {e}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fourth_restore_in_minutes_is_left_to_you_for_a_while() {
        let dir = tempfile::TempDir::new().unwrap();
        let start = Utc::now();
        let at = |seconds| check(dir.path(), start + Duration::seconds(seconds));
        assert!(at(0).is_ok() && at(40).is_ok() && at(80).is_ok());
        assert!(at(120).unwrap_err().contains("number 4"));
        assert!(at(130).is_err(), "asking does not count");
        assert!(at(301).is_ok(), "the first is long ago by then");
    }
}
