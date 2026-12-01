#![allow(dead_code)]
use assert_cmd::Command;
use std::path::{Path, PathBuf};

pub struct Env {
    pub _dir: tempfile::TempDir,
    pub home: PathBuf,
    pub repo: PathBuf,
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// A temp TineHome + a git repo with `files` committed. Both on the same (APFS) volume.
pub fn setup(files: &[(&str, &str)]) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for (p, c) in files {
        let f = repo.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, c).unwrap();
    }
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    Env {
        _dir: dir,
        home,
        repo: repo.canonicalize().unwrap(),
    }
}

impl Env {
    pub fn tine(&self) -> Command {
        let mut c = Command::cargo_bin("tine").unwrap();
        c.current_dir(&self.repo)
            .env("TINE_HOME", &self.home)
            .env("TINE_MIN_FREE_GB", "0")
            .env_remove("TINE_FAILPOINT");
        c
    }
    pub fn json(&self, args: &[&str]) -> serde_json::Value {
        let out = self.tine().args(args).arg("--json").output().unwrap();
        let s = String::from_utf8_lossy(&out.stdout);
        serde_json::from_str(s.lines().last().unwrap_or("{}"))
            .unwrap_or_else(|_| panic!("{args:?}: {s} / {}", String::from_utf8_lossy(&out.stderr)))
    }
    pub fn ok(&self, args: &[&str]) -> serde_json::Value {
        let v = self.json(args);
        assert_eq!(v["ok"], true, "{args:?}: {v}");
        v["data"].clone()
    }
    pub fn forks(&self) -> Vec<serde_json::Value> {
        self.ok(&["status"]).as_array().unwrap().clone()
    }
    /// Directories in the repo's store (forks/, bases/, trash/), for orphan checks.
    pub fn store_entries(&self) -> Vec<String> {
        let repos = self.ok(&["repo", "ls"]);
        let store = PathBuf::from(repos[0]["store_path"].as_str().unwrap());
        let mut v = vec![];
        for d in ["forks", "bases", "trash"] {
            for e in std::fs::read_dir(store.join(d))
                .into_iter()
                .flatten()
                .flatten()
            {
                v.push(format!("{d}/{}", e.file_name().to_string_lossy()));
            }
        }
        v.sort();
        v
    }
}
