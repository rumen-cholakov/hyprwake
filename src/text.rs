//! Words the commands share.

/// `1 window`, `3 windows`.
pub fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// How long something took or has been, in its largest sensible unit.
pub fn age(age: chrono::Duration) -> String {
    let secs = age.num_seconds().max(0);
    match secs {
        s if s < 90 => format!("{s}s"),
        s if s < 5400 => format!("{}m", s / 60),
        s if s < 172_800 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// `4m ago`.
pub fn ago(when: chrono::DateTime<chrono::Utc>) -> String {
    format!("{} ago", age(chrono::Utc::now() - when))
}

/// A time as the clock on the wall shows it.
pub fn local(when: chrono::DateTime<chrono::Utc>) -> String {
    when.with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_are_humanised() {
        assert_eq!(age(chrono::Duration::seconds(30)), "30s");
        assert_eq!(age(chrono::Duration::minutes(20)), "20m");
        assert_eq!(age(chrono::Duration::hours(5)), "5h");
        assert_eq!(age(chrono::Duration::days(3)), "3d");
    }

    #[test]
    fn one_window_is_not_windows() {
        assert_eq!(count(1, "window"), "1 window");
        assert_eq!(count(0, "window"), "0 windows");
    }
}
