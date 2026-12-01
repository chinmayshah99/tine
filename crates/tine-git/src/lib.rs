//! Thin wrapper over the `git` CLI. Every call runs with a fixed, minimal environment.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("`git {cmd}` failed ({code}): {stderr}")]
    Failed {
        cmd: String,
        code: i32,
        stderr: String,
    },
    #[error("could not run git: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("{0} is not inside a git repository")]
    NotARepo(PathBuf),
}

pub type Result<T> = std::result::Result<T, GitError>;

pub struct Git<'a> {
    dir: &'a Path,
}

pub fn at(dir: &Path) -> Git<'_> {
    Git { dir }
}

impl Git<'_> {
    pub fn run(&self, args: &[&str]) -> Result<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()?;
        if !out.status.success() {
            return Err(GitError::Failed {
                cmd: args.join(" "),
                code: out.status.code().unwrap_or(-1),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }

    pub fn toplevel(&self) -> Result<PathBuf> {
        self.run(&["rev-parse", "--show-toplevel"])
            .map(PathBuf::from)
            .map_err(|_| GitError::NotARepo(self.dir.into()))
    }
    pub fn common_dir(&self) -> Result<PathBuf> {
        let p = PathBuf::from(self.run(&["rev-parse", "--git-common-dir"])?);
        Ok(if p.is_absolute() { p } else { self.dir.join(p) })
    }
    /// True when `.git` is a file (linked worktree or submodule).
    pub fn is_linked_worktree(&self) -> Result<bool> {
        Ok(self.toplevel()?.join(".git").is_file())
    }
    pub fn rev_parse(&self, rev: &str) -> Result<String> {
        self.run(&["rev-parse", "--verify", &format!("{rev}^{{commit}}")])
    }
    pub fn root_commit(&self) -> Result<String> {
        let all = self.run(&["rev-list", "--max-parents=0", "HEAD"])?;
        Ok(all.lines().last().unwrap_or_default().to_string())
    }
    /// Tracked changes only (ignores untracked files).
    pub fn is_dirty_tracked(&self) -> Result<bool> {
        Ok(!self
            .run(&["status", "--porcelain", "--untracked-files=no"])?
            .is_empty())
    }
    pub fn config_set(&self, key: &str, val: &str) -> Result<()> {
        self.run(&["config", key, val]).map(|_| ())
    }
    pub fn branch_exists(&self, b: &str) -> Result<bool> {
        Ok(self
            .run(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{b}"),
            ])
            .is_ok())
    }
    /// (dirty, ahead, behind) of HEAD relative to `upstream_commit`.
    pub fn status_vs(&self, base_commit: &str) -> Result<(bool, i64, i64)> {
        let dirty = !self.run(&["status", "--porcelain"])?.is_empty();
        let counts = self.run(&[
            "rev-list",
            "--left-right",
            "--count",
            &format!("HEAD...{base_commit}"),
        ])?;
        let mut it = counts
            .split_whitespace()
            .map(|s| s.parse::<i64>().unwrap_or(0));
        Ok((dirty, it.next().unwrap_or(0), it.next().unwrap_or(0)))
    }
    pub fn current_branch(&self) -> Result<Option<String>> {
        let b = self
            .run(&["symbolic-ref", "--quiet", "--short", "HEAD"])
            .ok();
        Ok(b)
    }
}

/// Clone without checkout using local hardlinks for objects (`git clone --local`).
pub fn clone_local(src: &Path, dst: &Path) -> Result<()> {
    let out = Command::new("git")
        .args(["clone", "--quiet", "--local", "--no-checkout"])
        .arg(src)
        .arg(dst)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()?;
    if !out.status.success() {
        return Err(GitError::Failed {
            cmd: "clone".into(),
            code: out.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&out.stderr).into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn basics() {
        let d = tempfile::tempdir().unwrap();
        let g = at(d.path());
        g.run(&["init", "-q", "-b", "main"]).unwrap();
        g.run(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ])
        .unwrap();
        let head = g.rev_parse("HEAD").unwrap();
        assert_eq!(head.len(), 40);
        assert_eq!(g.root_commit().unwrap(), head);
        assert!(!g.is_dirty_tracked().unwrap());
        assert_eq!(g.current_branch().unwrap().as_deref(), Some("main"));
        assert!(!g.is_linked_worktree().unwrap());
        assert!(at(Path::new("/")).toplevel().is_err());
    }
}
