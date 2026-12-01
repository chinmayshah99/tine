//! Runs `Step`s synchronously: clean env, own process group, timeout, output to an op log.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tine_core::plan::{Step, StepCond};
use wait_timeout::ChildExt;

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error("step {step} failed with exit code {code}:\n{tail}")]
    Failed {
        step: String,
        code: i32,
        tail: String,
    },
    #[error("step {step} timed out after {secs}s")]
    Timeout { step: String, secs: u64 },
    #[error("step {step} could not start: {source}")]
    Spawn {
        step: String,
        source: std::io::Error,
    },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Variables every step inherits, if set in the caller.
pub const BASE_INHERIT: &[&str] = &[
    "HOME", "USER", "LOGNAME", "PATH", "LANG", "LC_ALL", "SHELL", "TERM",
];

pub struct Executor<'a> {
    pub root: &'a Path,
    pub log: &'a Path,
    /// Extra env applied to every step (facet env, TMPDIR, ...).
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct StepReport {
    pub id: String,
    pub skipped: bool,
    pub millis: u128,
}

impl Executor<'_> {
    pub fn run(&self, step: &Step) -> Result<StepReport, ExecError> {
        let cwd = self.root.join(&step.cwd);
        if let StepCond::IfMissing(p) = &step.when {
            if cwd.join(p).exists() {
                return Ok(StepReport {
                    id: step.id.clone(),
                    skipped: true,
                    millis: 0,
                });
            }
        }
        if let Some(d) = self.log.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log)?;
        writeln!(
            log,
            "[{}] $ {} (cwd {})",
            step.id,
            step.argv.join(" "),
            cwd.display()
        )?;
        let start = Instant::now();
        let mut cmd = Command::new(&step.argv[0]);
        cmd.args(&step.argv[1..])
            .current_dir(&cwd)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for k in BASE_INHERIT
            .iter()
            .copied()
            .chain(step.inherit_env.iter().map(String::as_str))
        {
            if let Some(v) = std::env::var_os(k) {
                cmd.env(k, v);
            }
        }
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        for e in &step.env {
            cmd.env(&e.key, &e.value);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|source| ExecError::Spawn {
            step: step.id.clone(),
            source,
        })?;
        let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
        let log = Arc::new(Mutex::new(log));
        let mut readers = vec![];
        for stream in [
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let (tail, log, id) = (tail.clone(), log.clone(), step.id.clone());
            readers.push(std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    let _ = writeln!(log.lock().unwrap(), "[{id}] {line}");
                    let mut t = tail.lock().unwrap();
                    t.push_back(line);
                    if t.len() > 50 {
                        t.pop_front();
                    }
                }
            }));
        }
        let status = match child.wait_timeout(step.timeout)? {
            Some(s) => s,
            None => {
                kill_group(child.id());
                let _ = child.wait();
                return Err(ExecError::Timeout {
                    step: step.id.clone(),
                    secs: step.timeout.as_secs(),
                });
            }
        };
        for r in readers {
            let _ = r.join();
        }
        if !status.success() {
            let tail = tail
                .lock()
                .unwrap()
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            return Err(ExecError::Failed {
                step: step.id.clone(),
                code: status.code().unwrap_or(-1),
                tail,
            });
        }
        Ok(StepReport {
            id: step.id.clone(),
            skipped: false,
            millis: start.elapsed().as_millis(),
        })
    }
}

fn kill_group(pid: u32) {
    #[cfg(unix)]
    // SAFETY: signalling our own child's process group.
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGTERM);
        std::thread::sleep(std::time::Duration::from_millis(500));
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn clean_env_logs_and_errors() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("op.log");
        std::env::set_var("TINE_SHOULD_NOT_LEAK", "1");
        let ex = Executor {
            root: d.path(),
            log: &log,
            env: vec![("FROM_FACET".into(), "yes".into())],
        };
        let s = Step::new(
            "env",
            &[
                "sh",
                "-c",
                "echo leak=${TINE_SHOULD_NOT_LEAK:-no} facet=$FROM_FACET step=$S",
            ],
        )
        .env("S", "1");
        ex.run(&s).unwrap();
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains("leak=no facet=yes step=1"), "{text}");

        let e = ex
            .run(&Step::new("bad", &["sh", "-c", "echo boom >&2; exit 3"]))
            .unwrap_err();
        assert!(matches!(e, ExecError::Failed { code: 3, ref tail, .. } if tail.contains("boom")));

        let e = ex
            .run(&Step::new("slow", &["sleep", "5"]).timeout(Duration::from_millis(200)))
            .unwrap_err();
        assert!(matches!(e, ExecError::Timeout { .. }));

        std::fs::write(d.path().join("there"), "").unwrap();
        let r = ex
            .run(&Step::new("skip", &["false"]).when(StepCond::IfMissing("there".into())))
            .unwrap();
        assert!(r.skipped);
    }
}
