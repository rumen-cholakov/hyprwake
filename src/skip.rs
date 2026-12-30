//! `restore --skip-next`: start clean once.

use std::path::Path;

const FILE: &str = "skip-next-restore";

pub fn set(state_dir: &Path, on: bool) -> std::io::Result<()> {
    let path = state_dir.join(FILE);
    if on {
        crate::storage::private_dir(state_dir)?;
        return crate::storage::replace(&path, b"");
    }
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn is_set(state_dir: &Path) -> bool {
    state_dir.join(FILE).exists()
}

/// Whether this restore is the one to skip. Asking uses it up.
pub fn take(state_dir: &Path) -> bool {
    std::fs::remove_file(state_dir.join(FILE)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_restore_is_skipped_and_the_next_is_not() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!take(dir.path()));
        set(dir.path(), true).unwrap();
        assert!(is_set(dir.path()));
        assert!(take(dir.path()));
        assert!(!take(dir.path()));
        set(dir.path(), true).unwrap();
        set(dir.path(), false).unwrap();
        set(dir.path(), false).unwrap();
        assert!(!take(dir.path()));
    }
}
