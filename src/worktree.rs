//! Git worktrees, so that a template can be opened for a branch.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(project: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(project)
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(why.trim().trim_start_matches("fatal: ").to_string())
}

/// The worktrees there are, the main one first, each with its branch.
fn parse(porcelain: &str) -> Vec<(PathBuf, Option<String>)> {
    let mut out: Vec<(PathBuf, Option<String>)> = Vec::new();
    for line in porcelain.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            out.push((PathBuf::from(path), None));
        } else if let (Some(branch), Some(last)) =
            (line.strip_prefix("branch refs/heads/"), out.last_mut())
        {
            last.1 = Some(branch.to_string());
        }
    }
    out
}

/// Where `branch` of the repository `project` is in is checked out, and
/// whether it had to be: beside the main worktree, as `<name>-<branch>`. With
/// `look_only` nothing is.
pub fn for_branch(
    project: &Path,
    branch: &str,
    look_only: bool,
) -> Result<(PathBuf, bool), String> {
    if branch.is_empty() || branch.starts_with('-') {
        return Err(format!("{branch:?} is not a branch"));
    }
    let all = parse(&git(project, &["worktree", "list", "--porcelain"])?);
    if let Some((path, _)) = all.iter().find(|(_, b)| b.as_deref() == Some(branch)) {
        return Ok((path.clone(), false));
    }
    let main = &all.first().ok_or("git lists no worktree")?.0;
    let name = main.file_name().unwrap_or_default().to_string_lossy();
    let new = main.with_file_name(format!("{name}-{}", branch.replace('/', "-")));
    if !look_only {
        let to = new.to_str().ok_or("the path is not UTF-8")?;
        git(project, &["worktree", "add", "--quiet", to, branch])?;
    }
    Ok((new, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_is_found_where_it_is_or_checked_out_beside() {
        let dir = tempfile::TempDir::new().unwrap();
        let app = dir.path().canonicalize().unwrap().join("app");
        std::fs::create_dir(&app).unwrap();
        let run = |args: &[&str]| git(&app, args).unwrap();
        run(&["init", "--quiet", "-b", "main"]);
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "--allow-empty",
            "--no-verify",
            "-m",
            "x",
        ]);
        run(&["branch", "fix/it"]);
        assert_eq!(
            for_branch(&app, "main", false).unwrap(),
            (app.clone(), false)
        );
        let beside = app.with_file_name("app-fix-it");
        assert_eq!(
            for_branch(&app, "fix/it", true).unwrap(),
            (beside.clone(), true)
        );
        assert!(!beside.exists(), "only looked");
        assert_eq!(
            for_branch(&app, "fix/it", false).unwrap(),
            (beside.clone(), true)
        );
        assert_eq!(
            for_branch(&beside, "fix/it", false).unwrap(),
            (beside, false)
        );
        assert!(for_branch(&app, "nope", false).is_err());
        assert!(for_branch(&app, "--force", false).is_err());
    }
}
