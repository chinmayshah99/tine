//! Converge DB rows, folders, locks and ops. Owner liveness is decided by locks only.

use crate::{remove_tree, Result, Tine};
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tine_core::states::{BaseState, ForkDetail, ForkState, OpState};
use tine_core::ForkName;
use tine_platform::LockMode;
use tine_state::ForkRow;

#[derive(Debug, Clone, Serialize)]
pub struct Issue {
    pub entity: String,
    pub id: String,
    pub found: String,
    pub action: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GcReport {
    pub fixed: Vec<Issue>,
    pub in_progress: Vec<Issue>,
    pub removed_forks: usize,
    pub removed_bases: usize,
    pub dry_run: bool,
}

impl GcReport {
    fn fix(&mut self, entity: &str, id: &str, found: impl Into<String>, action: impl Into<String>) {
        self.fixed.push(Issue {
            entity: entity.into(),
            id: id.into(),
            found: found.into(),
            action: action.into(),
        });
    }
}

impl Tine {
    /// `tine gc`: reconcile everything, reap trash, drop Failed rows and unused Retired bases.
    pub fn gc(&self, dry_run: bool) -> Result<GcReport> {
        let mut rep = GcReport {
            dry_run,
            ..Default::default()
        };
        let _gc = self.lock(&self.home.gc_lock(), LockMode::Exclusive, "gc")?;
        self.reconcile_locked(&mut rep, true)?;
        if !dry_run {
            // Pass 1 may turn interrupted items into Failed; pass 2 collects them.
            let mut second = GcReport {
                dry_run,
                ..Default::default()
            };
            self.reconcile_locked(&mut second, true)?;
            rep.fixed.extend(second.fixed);
            rep.removed_forks += second.removed_forks;
            rep.removed_bases += second.removed_bases;
        }
        Ok(rep)
    }

    /// `tine doctor`: same checks as gc, but only reports unless `fix`.
    pub fn doctor(&self, fix: bool) -> Result<GcReport> {
        let mut rep = GcReport {
            dry_run: !fix,
            ..Default::default()
        };
        let _gc = self.lock(&self.home.gc_lock(), LockMode::Exclusive, "gc")?;
        self.reconcile_locked(&mut rep, false)?;
        Ok(rep)
    }

    fn reconcile_locked(&self, rep: &mut GcReport, collect: bool) -> Result<()> {
        let dry = rep.dry_run;
        let mut db = self.db()?;

        // ---- ops: Running with a free op lock => Abandoned
        for op in db.running_ops()? {
            if let Some(_g) = self.try_lock(&self.home.op_lock(&op.id), LockMode::Exclusive)? {
                rep.fix("op", &op.id, "Running, owner gone", "Abandoned");
                if !dry {
                    db.finish_op(&op.id, OpState::Abandoned, Some("owner exited"))?;
                    let _ = std::fs::remove_file(self.home.op_lock(&op.id));
                }
            }
        }

        for repo in db.list_repos()? {
            let store = self.store(&repo);
            // ---- forks
            for f in db.list_forks(Some(&repo.id))? {
                let Some(_fl) =
                    self.try_lock(&self.home.fork_lock(&repo.id, &f.name), LockMode::Exclusive)?
                else {
                    if f.state.is_intermediate() {
                        rep.in_progress.push(Issue {
                            entity: "fork".into(),
                            id: f.name.clone(),
                            found: f.state.to_string(),
                            action: "left alone (owner alive)".into(),
                        });
                    }
                    continue;
                };
                self.reconcile_fork(&f, rep, collect)?;
            }
            // ---- bases
            for b in db.list_bases(Some(&repo.id))? {
                let Some(_bl) = self.try_lock(&self.home.base_lock(&b.id), LockMode::Exclusive)?
                else {
                    if b.state.is_intermediate() {
                        rep.in_progress.push(Issue {
                            entity: "base".into(),
                            id: b.id.clone(),
                            found: b.state.to_string(),
                            action: "left alone (owner alive)".into(),
                        });
                    }
                    continue;
                };
                if b.state.is_intermediate() {
                    rep.fix("base", &b.id, b.state.to_string(), "recover");
                    if !dry {
                        self.recover_base(&b)?;
                    }
                } else if collect && matches!(b.state, BaseState::Failed)
                    || (collect && b.state == BaseState::Retired && db.fork_count(&b.id)? == 0)
                {
                    rep.fix("base", &b.id, b.state.to_string(), "delete");
                    if !dry {
                        db.transition_base(&b.id, b.state, BaseState::Deleting, None)?;
                        remove_tree(Path::new(&b.path))?;
                        remove_tree(&store.base_partial(&b.id))?;
                        db.delete_base_row(&b.id)?;
                        rep.removed_bases += 1;
                    }
                } else if matches!(b.state, BaseState::Ready | BaseState::Retired)
                    && !Path::new(&b.path).exists()
                {
                    rep.fix(
                        "base",
                        &b.id,
                        "folder missing",
                        "forks keep working; refresh the base",
                    );
                    if !dry && db.fork_count(&b.id)? == 0 {
                        db.transition_base(&b.id, b.state, BaseState::Deleting, None)?;
                        db.delete_base_row(&b.id)?;
                    }
                }
            }
            // ---- orphans on disk (rows re-read after the fixes above)
            let forks = db.list_forks(Some(&repo.id))?;
            let bases = db.list_bases(Some(&repo.id))?;
            let known_paths: HashSet<PathBuf> = forks
                .iter()
                .map(|f| PathBuf::from(&f.path))
                .chain(bases.iter().map(|b| PathBuf::from(&b.path)))
                .collect();
            let known_trash: HashSet<PathBuf> = forks
                .iter()
                .filter_map(|f| f.trash_path.as_ref().map(PathBuf::from))
                .collect();
            let live_partials: HashSet<PathBuf> = forks
                .iter()
                .filter(|f| f.state.is_intermediate())
                .map(|f| store.fork_partial(&f.name))
                .chain(
                    bases
                        .iter()
                        .filter(|b| b.state.is_intermediate())
                        .map(|b| store.base_partial(&b.id)),
                )
                .collect();
            for dir in [store.forks(), store.bases()] {
                for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                    let p = e.path();
                    if known_paths.contains(&p) || live_partials.contains(&p) {
                        continue;
                    }
                    rep.fix("folder", &p.display().to_string(), "no state row", "delete");
                    if !dry {
                        remove_tree(&p)?;
                    }
                }
            }
            for e in std::fs::read_dir(store.trash())
                .into_iter()
                .flatten()
                .flatten()
            {
                let p = e.path();
                if known_trash.contains(&p) {
                    continue;
                }
                rep.fix("trash", &p.display().to_string(), "unreferenced", "delete");
                if !dry {
                    remove_tree(&p)?;
                }
            }
        }
        Ok(())
    }

    /// Caller holds the fork lock exclusively (so the owner, if any, is dead).
    fn reconcile_fork(&self, f: &ForkRow, rep: &mut GcReport, collect: bool) -> Result<()> {
        let dry = rep.dry_run;
        let mut db = self.db()?;
        let repo = db.get_repo(&f.repo_id)?;
        let store = self.store(&repo);
        let final_ = PathBuf::from(&f.path);
        let partial = store.fork_partial(&f.name);
        let id = &f.id;
        use ForkState::*;
        match f.state {
            Pending | Cloning => {
                rep.fix("fork", &f.name, f.state.to_string(), "Failed (interrupted)");
                if !dry {
                    remove_tree(&partial)?;
                    db.transition_fork(
                        id,
                        f.state,
                        Failed,
                        ForkDetail::Interrupted,
                        Some("interrupted"),
                    )?;
                }
            }
            Branching => {
                if !final_.exists() && partial.exists() && !dry {
                    std::fs::rename(&partial, &final_).map_err(crate::io_at(&final_))?;
                }
                if final_.exists() {
                    rep.fix(
                        "fork",
                        &f.name,
                        "Branching",
                        "finish branch; Broken until `tine fork repair`",
                    );
                    if !dry {
                        let base = db.get_base(&f.base_id)?;
                        self.branch_fork(&repo, &base, id, &ForkName::parse(&f.name)?, &final_)?;
                        db.transition_fork(
                            id,
                            Branching,
                            Broken,
                            ForkDetail::HooksFailed,
                            Some("interrupted; run `tine fork repair`"),
                        )?;
                    }
                } else {
                    rep.fix("fork", &f.name, "Branching, no folder", "Failed");
                    if !dry {
                        db.transition_fork(
                            id,
                            Branching,
                            Failed,
                            ForkDetail::FolderMissing,
                            Some("interrupted"),
                        )?;
                    }
                }
            }
            Scrubbing | Hooking => {
                let det = if final_.exists() {
                    ForkDetail::HooksFailed
                } else {
                    ForkDetail::FolderDamaged
                };
                rep.fix(
                    "fork",
                    &f.name,
                    f.state.to_string(),
                    format!("Broken ({det})"),
                );
                if !dry {
                    db.transition_fork(
                        id,
                        f.state,
                        Broken,
                        det,
                        Some("interrupted; run `tine fork repair`"),
                    )?;
                }
            }
            Ready | Broken if !final_.exists() => {
                rep.fix("fork", &f.name, "folder missing", "Broken (FolderDamaged)");
                if !dry && f.detail != ForkDetail::FolderDamaged {
                    db.transition_fork(
                        id,
                        f.state,
                        Broken,
                        ForkDetail::FolderDamaged,
                        Some("folder missing"),
                    )?;
                }
            }
            Deleting | Trashed => {
                rep.fix("fork", &f.name, f.state.to_string(), "finish delete");
                if !dry {
                    let t = f.trash_path.clone().unwrap_or_else(|| {
                        store
                            .trash_entry(&tine_core::new_id())
                            .to_string_lossy()
                            .into_owned()
                    });
                    self.finish_trash(f, &t)?;
                    let cur = db.get_fork(id)?;
                    if let Some(t) = &cur.trash_path {
                        remove_tree(Path::new(t))?;
                    }
                    db.delete_fork_row(id)?;
                    rep.removed_forks += 1;
                }
            }
            Failed if collect => {
                rep.fix("fork", &f.name, "Failed", "delete row");
                if !dry {
                    remove_tree(&partial)?;
                    let t = store
                        .trash_entry(&tine_core::new_id())
                        .to_string_lossy()
                        .into_owned();
                    db.transition_fork_with(
                        id,
                        Failed,
                        Deleting,
                        ForkDetail::None,
                        None,
                        Some(&t),
                    )?;
                    self.finish_trash(f, &t)?;
                    remove_tree(Path::new(&t))?;
                    db.delete_fork_row(id)?;
                    rep.removed_forks += 1;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
