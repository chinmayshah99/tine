use crate::{
    failpoint, io_at, remove_tree, scrub, write_manifest, ForkError, Manifest, Result, Tine,
};
use serde::Serialize;
use std::path::Path;
use tine_adapters::resolve::Phase;
use tine_core::states::{BaseSource, BaseState};
use tine_platform::LockMode;
use tine_state::{BaseRow, RepoRow};

/// Never copied into a base (so no fork has them): other agents' checkouts nested in the repo.
/// Claude Code keeps its worktrees here; they are gitignored and can hold most of a repo's files.
pub const AGENT_WORKTREE_DIRS: &[&str] = &[".claude/worktrees"];

#[derive(Debug, Default, Clone)]
pub struct BaseOpts {
    pub commit: Option<String>,
    pub pristine: bool,
    pub allow_copy: bool,
    /// Skip adapter warm_base steps (tests, or when the working tree is already warm).
    pub no_warm: bool,
    /// Project folders (repo-relative) to leave out of this base and its forks.
    pub skip: Vec<String>,
    /// Skip projects that fail the tool check or whose setup fails, instead of failing the
    /// whole base. Failures at the repo root still fail. Also enabled by `[base] auto_skip`.
    pub auto_skip: bool,
    /// Pre-chosen operation id (see `NewOpts::op_id`).
    pub op_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BaseOutcome {
    pub base: BaseRow,
    /// true when an existing Ready/Retired base was reused.
    pub reused: bool,
    pub millis: u128,
    /// Projects left out of this base by --auto-skip, and why.
    pub auto_skipped: Vec<SkipNote>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkipNote {
    pub root: String,
    /// "preflight" (tool check, before cloning) or "warm" (a setup command failed)
    pub stage: String,
    pub reason: String,
}

impl Tine {
    /// Build (or reuse) the base for `commit` of `repo`.
    pub fn base_refresh(&self, repo: &RepoRow, opts: &BaseOpts) -> Result<BaseOutcome> {
        let start = std::time::Instant::now();
        let repo_path = Path::new(&repo.path);
        let _gc = self.lock(&self.home.gc_lock(), LockMode::Shared, "gc")?;
        // The repo lock is held only while deciding/registering the base, not while cloning or
        // warming, so `tine new` from existing bases is never blocked by a slow refresh.
        // Concurrent refreshes of the same commit+recipe see the in-progress row (base lock held)
        // and get Busy; the unique index backs that up.
        let rl = self.lock(&self.home.repo_lock(&repo.id), LockMode::Exclusive, "repo")?;
        let git = tine_git::at(repo_path);
        let commit = git.rev_parse(opts.commit.as_deref().unwrap_or("HEAD"))?;
        let cfg = tine_adapters::RepoConfig::load(repo_path)
            .map_err(|e| ForkError::Adapter(tine_adapters::AdapterError::Config(e)))?;
        let auto = opts.auto_skip || cfg.base.auto_skip.unwrap_or(false);
        let mut skip = opts.skip.clone();
        let mut notes: Vec<SkipNote> = vec![];
        let mut stack = tine_adapters::resolve_skipping(repo_path, &skip)?;
        if !opts.no_warm {
            // Catch missing or too-old tools before cloning anything.
            for _ in 0..8 {
                let problems = stack.preflight(repo_path, &self.home.shared(), Phase::WarmBase);
                if problems.is_empty() {
                    break;
                }
                // Without auto-skip, or with a problem at the repo root, stop here.
                if !auto || problems.iter().any(|p| p.root == ".") {
                    return Err(ForkError::Preflight(problems));
                }
                for p in problems {
                    if !skip.contains(&p.root) {
                        skip.push(p.root.clone());
                        notes.push(SkipNote {
                            root: p.root,
                            stage: "preflight".into(),
                            reason: p.message,
                        });
                    }
                }
                stack = tine_adapters::resolve_skipping(repo_path, &skip)?;
            }
        }
        // Auto-skip mode is part of the recipe: a later refresh without it must not silently
        // reuse a base that left projects out after a setup failure.
        let recipe = if auto {
            format!("{}-auto", stack.recipe_hash)
        } else {
            stack.recipe_hash.clone()
        };

        let mut db = self.db()?;
        if let Some(b) = db.find_base_for(&repo.id, &commit, &recipe)? {
            match b.state {
                BaseState::Ready => {
                    return Ok(BaseOutcome {
                        base: b,
                        reused: true,
                        millis: start.elapsed().as_millis(),
                        auto_skipped: notes,
                    })
                }
                BaseState::Retired => {
                    db.transition_base(&b.id, BaseState::Retired, BaseState::Ready, None)?;
                    return Ok(BaseOutcome {
                        base: db.get_base(&b.id)?,
                        reused: true,
                        millis: start.elapsed().as_millis(),
                        auto_skipped: notes,
                    });
                }
                _ => {
                    // Intermediate: in progress elsewhere, or a dead owner (reconcile it first).
                    match self.try_lock(&self.home.base_lock(&b.id), LockMode::Exclusive)? {
                        None => {
                            return Err(ForkError::Busy {
                                what: format!("base {}", &b.id[..8]),
                                lock: "base lock".into(),
                            })
                        }
                        Some(g) => {
                            drop(g);
                            self.recover_base(&b)?;
                        }
                    }
                }
            }
        }

        let store = self.store(repo);
        store.ensure().map_err(io_at(&store.root))?;
        let free =
            tine_platform::DiskInfo::free_bytes(tine_platform::Platform::current(), &store.root)
                .unwrap_or(u64::MAX);
        if free < self.min_free_bytes() {
            return Err(ForkError::InsufficientSpace {
                need_gb: self.min_free_bytes() as f64 / 1e9,
                free_gb: free as f64 / 1e9,
            });
        }
        let driver = tine_files::select_driver(&store.root, opts.allow_copy)?;
        if !driver.kind().is_cow() {
            tracing::warn!(
                "copy-on-write clones unavailable here; bases and forks will be full copies"
            );
        }
        let source = if opts.pristine {
            BaseSource::Pristine
        } else {
            BaseSource::Worktree
        };
        let op = self.begin_op("base.refresh", &repo.slug, opts.op_id.as_deref())?;
        let id = tine_core::new_id();
        let partial = store.base_partial(&id);
        let final_ = store.base(&id);
        // Take the base lock before the row exists, so reconcile never sees an ownerless row.
        let _bl = self.lock(&self.home.base_lock(&id), LockMode::Exclusive, "base")?;
        let base = db.insert_base(
            &id,
            &repo.id,
            &commit,
            &recipe,
            source,
            &final_.to_string_lossy(),
            &op.id,
        )?;
        drop(rl);
        let r = self.build_base(
            repo,
            &base,
            &stack,
            driver.as_ref(),
            source,
            &partial,
            &final_,
            &op.log,
            opts,
            &skip,
            auto,
        );
        if let Err(e) = &r {
            let mut db = self.db()?;
            let cur = db.get_base(&id)?.state;
            if cur.next_allowed().contains(&BaseState::Failed) {
                let _ = db.transition_base(&id, cur, BaseState::Failed, Some(&e.to_string()));
            }
            let _ = remove_tree(&partial);
        }
        op.finish(&r);
        notes.extend(r?);
        // Retire older Ready bases with no forks (skip any that are busy).
        self.retire_old_bases(repo, &id)?;
        Ok(BaseOutcome {
            base: self.db()?.get_base(&id)?,
            reused: false,
            millis: start.elapsed().as_millis(),
            auto_skipped: notes,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build_base(
        &self,
        repo: &RepoRow,
        base: &BaseRow,
        stack: &tine_adapters::Stack,
        driver: &dyn tine_files::Driver,
        source: BaseSource,
        partial: &Path,
        final_: &Path,
        log: &Path,
        opts: &BaseOpts,
        skip: &[String],
        auto: bool,
    ) -> Result<Vec<SkipNote>> {
        let repo_path = Path::new(&repo.path);
        let id = &base.id;
        let mut db = self.db()?;

        db.transition_base(id, BaseState::Pending, BaseState::Cloning, None)?;
        failpoint("base.cloning");
        match source {
            BaseSource::Worktree => {
                tine_files::materialize_excluding(driver, repo_path, partial, AGENT_WORKTREE_DIRS)?
            }
            BaseSource::Pristine => tine_git::clone_local(repo_path, partial)?,
        }

        db.transition_base(id, BaseState::Cloning, BaseState::Preparing, None)?;
        failpoint("base.preparing");
        let g = tine_git::at(partial);
        // Detached at the commit. Tracked edits from a dirty working tree are discarded in the
        // clone only; untracked source is removed but ignored build state (node_modules, .venv) is kept.
        g.run(&[
            "checkout",
            "--quiet",
            "--force",
            "--detach",
            &base.commit_sha,
        ])?;
        if source == BaseSource::Worktree {
            // tine.toml is the user's tine config and often never committed: keep it, so the
            // base and its forks resolve adapters with the same ignores and pins as the repo.
            g.run(&["clean", "-q", "-fd", "-e", ".tine", "-e", "/tine.toml"])?;
        }
        for (k, v) in [
            ("core.trustctime", "false"),
            ("core.checkStat", "minimal"),
            ("core.untrackedCache", "true"),
            ("core.fsmonitor", "false"),
            ("gc.auto", "0"),
        ] {
            g.config_set(k, v)?;
        }
        let _ = g.run(&["remote", "remove", "origin"]);
        g.run(&["remote", "add", "origin", &repo.path])?;
        let _ = std::fs::remove_dir_all(partial.join(".tine"));

        // Path-sensitive outputs cloned from the user's tree point at the user's paths: drop them.
        let plan = stack.plan(partial, &self.home.shared(), Phase::WarmBase);
        scrub(partial, &plan.scrub)?;

        db.transition_base(id, BaseState::Preparing, BaseState::Warming, None)?;
        failpoint("base.warming");
        let mut notes = vec![];
        if !opts.no_warm {
            let mut failed: Vec<String> = vec![];
            for st in &plan.steps {
                if failed.contains(&st.cwd) {
                    continue; // rest of a project that already failed
                }
                match self.run_steps(partial, &plan.env, std::slice::from_ref(st), log) {
                    Ok(()) => {}
                    Err(ForkError::Step { detail, .. }) if auto && st.cwd != "." => {
                        tracing::warn!("auto-skip: {} failed in {}", st.id, st.cwd);
                        failed.push(st.cwd.clone());
                        let first = detail.lines().next().unwrap_or("").to_string();
                        notes.push(SkipNote {
                            root: st.cwd.clone(),
                            stage: "warm".into(),
                            reason: format!("{}: {first}", st.id),
                        });
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        // Record every skipped project in the base; forks clone this file and skip them too.
        let all: Vec<String> = skip
            .iter()
            .cloned()
            .chain(notes.iter().map(|n: &SkipNote| n.root.clone()))
            .collect();
        if !all.is_empty() {
            let f = partial.join(tine_adapters::config::SKIP_FILE);
            std::fs::create_dir_all(f.parent().expect("has parent")).map_err(io_at(&f))?;
            let body: String = all
                .iter()
                .map(|d| format!("{}\n", tine_adapters::config::normalize_dir(d)))
                .collect();
            std::fs::write(&f, body).map_err(io_at(&f))?;
        }
        g.run(&["update-index", "-q", "--refresh"]).ok();

        db.transition_base(id, BaseState::Warming, BaseState::Sealing, None)?;
        write_manifest(
            partial,
            "base.json",
            &Manifest {
                kind: "base".into(),
                id: id.clone(),
                repo_id: repo.id.clone(),
                repo_path: repo.path.clone(),
                name: None,
                base_id: None,
                commit: base.commit_sha.clone(),
                branch: None,
                tine_version: env!("CARGO_PKG_VERSION").into(),
            },
        )?;
        db.set_base_info(
            id,
            driver.kind().as_str(),
            &serde_json::to_string(stack).unwrap_or_default(),
        )?;
        failpoint("base.sealing.before_rename");
        std::fs::rename(partial, final_).map_err(io_at(final_))?;
        failpoint("base.sealing.after_rename");
        db.transition_base(id, BaseState::Sealing, BaseState::Ready, None)?;
        Ok(notes)
    }

    pub(crate) fn run_steps(
        &self,
        tree: &Path,
        env: &[tine_core::plan::EnvVar],
        steps: &[tine_core::plan::Step],
        log: &Path,
    ) -> Result<()> {
        let tmp = tree.join(".tine").join("tmp");
        std::fs::create_dir_all(&tmp).map_err(io_at(&tmp))?;
        let mut all_env: Vec<(String, String)> = env
            .iter()
            .map(|e| (e.key.clone(), e.value.clone()))
            .collect();
        all_env.push(("TMPDIR".into(), tmp.to_string_lossy().into()));
        let ex = tine_exec::Executor {
            root: tree,
            log,
            env: all_env,
        };
        for s in steps {
            if let Err(e) = ex.run(s) {
                // Name the project folder and give a way out, not just the tool's stderr.
                let root = if s.cwd == "." {
                    "the repo root".to_string()
                } else {
                    format!("'{}'", s.cwd)
                };
                let ignore = if s.cwd == "." {
                    String::new()
                } else {
                    format!(", or skip that project: tine base refresh --skip {} (add --save to remember)", s.cwd)
                };
                return Err(ForkError::Step {
                    step: s.id.clone(),
                    root,
                    dir: s.cwd.clone(),
                    detail: e.to_string(),
                    hint: format!("fix the command above{ignore}; full log: {}", log.display()),
                });
            }
        }
        Ok(())
    }

    fn retire_old_bases(&self, repo: &RepoRow, keep: &str) -> Result<()> {
        let mut db = self.db()?;
        let mut olds: Vec<BaseRow> = db
            .list_bases(Some(&repo.id))?
            .into_iter()
            .filter(|b| b.state == BaseState::Ready && b.id != keep)
            .collect();
        olds.sort_by(|a, b| a.id.cmp(&b.id)); // base locks in id order
        for b in olds {
            if let Some(_g) = self.try_lock(&self.home.base_lock(&b.id), LockMode::Exclusive)? {
                if db.fork_count(&b.id)? == 0 {
                    let _ = db.transition_base(&b.id, BaseState::Ready, BaseState::Retired, None);
                }
            }
        }
        Ok(())
    }

    /// Recover a base whose owner died (caller verified its lock is free).
    pub(crate) fn recover_base(&self, b: &BaseRow) -> Result<Option<String>> {
        let store = {
            let r = self.db()?.get_repo(&b.repo_id)?;
            self.store(&r)
        };
        let partial = store.base_partial(&b.id);
        let final_ = Path::new(&b.path);
        let mut db = self.db()?;
        match b.state {
            BaseState::Sealing if final_.join(".tine/base.json").exists() => {
                db.transition_base(&b.id, BaseState::Sealing, BaseState::Ready, None)?;
                Ok(Some("sealed (finished rename)".into()))
            }
            BaseState::Pending
            | BaseState::Cloning
            | BaseState::Preparing
            | BaseState::Warming
            | BaseState::Sealing => {
                remove_tree(&partial)?;
                db.transition_base(&b.id, b.state, BaseState::Failed, Some("interrupted"))?;
                Ok(Some(format!("{} -> Failed (interrupted)", b.state)))
            }
            BaseState::Deleting => {
                remove_tree(final_)?;
                remove_tree(&partial)?;
                db.delete_base_row(&b.id)?;
                Ok(Some("deleted".into()))
            }
            _ => Ok(None),
        }
    }

    pub fn base_rm(&self, key: &str) -> Result<()> {
        let b = self
            .db()?
            .find_base(key)?
            .ok_or_else(|| ForkError::BaseNotFound(key.into()))?;
        let _gc = self.lock(&self.home.gc_lock(), LockMode::Shared, "gc")?;
        let _bl = self.lock(&self.home.base_lock(&b.id), LockMode::Exclusive, "base")?;
        let mut db = self.db()?;
        db.transition_base(&b.id, b.state, BaseState::Deleting, None)?;
        remove_tree(Path::new(&b.path))?;
        db.delete_base_row(&b.id)?;
        Ok(())
    }
}
