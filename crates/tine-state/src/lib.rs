//! SQLite state. One connection per command/request; short transactions; every state change
//! is a compare-and-set that also appends an `events` row.

mod schema;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::Path;
use tine_core::states::{BaseSource, BaseState, ForkDetail, ForkState, OpState, RepoState};
use tine_core::{new_id, now_ms};

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("state database schema v{db} is newer than this tine binary (v{bin}); upgrade tine")]
    SchemaTooNew { db: i64, bin: i64 },
    #[error("{entity} {id} is {actual}, expected one of {expected}")]
    Conflict {
        entity: &'static str,
        id: String,
        actual: String,
        expected: String,
    },
    #[error("illegal transition {entity} {from} -> {to}")]
    IllegalTransition {
        entity: &'static str,
        from: String,
        to: String,
    },
    #[error("invalid detail {detail} for fork state {state}")]
    InvalidDetail { state: String, detail: String },
    #[error("{0} not found")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, StateError>;

#[derive(Debug, Clone, Serialize)]
pub struct RepoRow {
    pub id: String,
    pub path: String,
    pub common_dir: String,
    pub root_commit: String,
    pub slug: String,
    pub store_path: String,
    pub state: RepoState,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BaseRow {
    pub id: String,
    pub repo_id: String,
    pub commit_sha: String,
    pub recipe_hash: String,
    pub source: BaseSource,
    pub path: String,
    pub driver: Option<String>,
    pub state: BaseState,
    pub error: Option<String>,
    pub op_id: Option<String>,
    pub stack_json: Option<String>,
    pub created_at: i64,
    pub ready_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ForkRow {
    pub id: String,
    pub repo_id: String,
    pub name: String,
    pub base_id: String,
    pub path: String,
    pub branch: String,
    pub driver: String,
    pub state: ForkState,
    pub detail: ForkDetail,
    pub git_dirty: Option<bool>,
    pub ahead: Option<i64>,
    pub behind: Option<i64>,
    pub trash_path: Option<String>,
    pub error: Option<String>,
    pub owner_pid: Option<i64>,
    pub op_id: Option<String>,
    pub timings_json: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpRow {
    pub id: String,
    pub kind: String,
    pub target: String,
    pub pid: i64,
    pub state: OpState,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub log_path: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EventRow {
    pub seq: i64,
    pub at: i64,
    pub entity: String,
    pub entity_id: String,
    pub from_state: Option<String>,
    pub to_state: String,
    pub op_id: Option<String>,
}

pub struct Db {
    conn: Connection,
}

fn parse_enum<T>(s: String, f: fn(&str) -> Option<T>) -> rusqlite::Result<T> {
    f(&s).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            format!("bad enum {s}").into(),
        )
    })
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;",
        )?;
        let mut db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&mut self) -> Result<()> {
        let v: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let bin = schema::MIGRATIONS.len() as i64;
        if v > bin {
            return Err(StateError::SchemaTooNew { db: v, bin });
        }
        for (i, m) in schema::MIGRATIONS.iter().enumerate().skip(v as usize) {
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.execute_batch(&m())?;
            tx.execute_batch(&format!("PRAGMA user_version = {}", i + 1))?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    fn event(
        tx: &Connection,
        entity: &str,
        id: &str,
        from: Option<&str>,
        to: &str,
        op: Option<&str>,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO events(at, entity, entity_id, from_state, to_state, op_id) VALUES (?1,?2,?3,?4,?5,?6)",
            params![now_ms(), entity, id, from, to, op],
        )?;
        Ok(())
    }

    // ---------------- repos ----------------

    pub fn insert_repo(
        &mut self,
        path: &str,
        common_dir: &str,
        root_commit: &str,
        slug: &str,
        store_path: &str,
    ) -> Result<RepoRow> {
        let id = new_id();
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO repos(id,path,common_dir,root_commit,slug,store_path,state,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,'Registering',?7,?7)",
            params![id, path, common_dir, root_commit, slug, store_path, now_ms()],
        )?;
        Self::event(&tx, "repo", &id, None, "Registering", None)?;
        tx.commit()?;
        self.get_repo(&id)
    }

    pub fn set_repo_state(&mut self, id: &str, from: RepoState, to: RepoState) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE repos SET state=?3, updated_at=?4 WHERE id=?1 AND state=?2",
            params![id, from.as_str(), to.as_str(), now_ms()],
        )?;
        if n == 0 {
            return Err(StateError::Conflict {
                entity: "repo",
                id: id.into(),
                actual: "?".into(),
                expected: from.as_str().into(),
            });
        }
        Self::event(&tx, "repo", id, Some(from.as_str()), to.as_str(), None)?;
        tx.commit()?;
        Ok(())
    }

    fn map_repo(r: &rusqlite::Row) -> rusqlite::Result<RepoRow> {
        Ok(RepoRow {
            id: r.get(0)?,
            path: r.get(1)?,
            common_dir: r.get(2)?,
            root_commit: r.get(3)?,
            slug: r.get(4)?,
            store_path: r.get(5)?,
            state: parse_enum(r.get(6)?, RepoState::parse)?,
            created_at: r.get(7)?,
        })
    }
    const REPO_COLS: &'static str =
        "id,path,common_dir,root_commit,slug,store_path,state,created_at";

    pub fn get_repo(&self, id: &str) -> Result<RepoRow> {
        self.conn
            .query_row(
                &format!("SELECT {} FROM repos WHERE id=?1", Self::REPO_COLS),
                [id],
                Self::map_repo,
            )
            .optional()?
            .ok_or_else(|| StateError::NotFound(format!("repo {id}")))
    }
    pub fn find_repo_by_path(&self, path: &str) -> Result<Option<RepoRow>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {} FROM repos WHERE path=?1", Self::REPO_COLS),
                [path],
                Self::map_repo,
            )
            .optional()?)
    }
    pub fn find_repo(&self, key: &str) -> Result<Option<RepoRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM repos WHERE id=?1 OR slug=?1 OR path=?1",
                    Self::REPO_COLS
                ),
                [key],
                Self::map_repo,
            )
            .optional()?)
    }
    pub fn list_repos(&self) -> Result<Vec<RepoRow>> {
        let mut s = self.conn.prepare(&format!(
            "SELECT {} FROM repos ORDER BY created_at",
            Self::REPO_COLS
        ))?;
        let v = s
            .query_map([], Self::map_repo)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }
    pub fn slug_taken(&self, slug: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM repos WHERE slug=?1", [slug], |r| {
                r.get::<_, i64>(0)
            })?
            > 0)
    }
    /// Refuses while any base or fork row references the repo.
    pub fn delete_repo(&mut self, id: &str) -> Result<()> {
        let refs: i64 = self.conn.query_row(
            "SELECT (SELECT count(*) FROM bases WHERE repo_id=?1) + (SELECT count(*) FROM forks WHERE repo_id=?1)",
            [id],
            |r| r.get(0),
        )?;
        if refs > 0 {
            return Err(StateError::Conflict {
                entity: "repo",
                id: id.into(),
                actual: format!("{refs} bases/forks"),
                expected: "no references".into(),
            });
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM repos WHERE id=?1", [id])?;
        Self::event(&tx, "repo", id, None, "Removed", None)?;
        tx.commit()?;
        Ok(())
    }

    // ---------------- bases ----------------

    fn map_base(r: &rusqlite::Row) -> rusqlite::Result<BaseRow> {
        Ok(BaseRow {
            id: r.get(0)?,
            repo_id: r.get(1)?,
            commit_sha: r.get(2)?,
            recipe_hash: r.get(3)?,
            source: parse_enum(r.get(4)?, BaseSource::parse)?,
            path: r.get(5)?,
            driver: r.get(6)?,
            state: parse_enum(r.get(7)?, BaseState::parse)?,
            error: r.get(8)?,
            op_id: r.get(9)?,
            stack_json: r.get(10)?,
            created_at: r.get(11)?,
            ready_at: r.get(12)?,
        })
    }
    const BASE_COLS: &'static str = "id,repo_id,commit_sha,recipe_hash,source,path,driver,state,error,op_id,stack_json,created_at,ready_at";

    #[allow(clippy::too_many_arguments)]
    pub fn insert_base(
        &mut self,
        id: &str,
        repo_id: &str,
        commit: &str,
        recipe: &str,
        source: BaseSource,
        path: &str,
        op_id: &str,
    ) -> Result<BaseRow> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO bases(id,repo_id,commit_sha,recipe_hash,source,path,state,op_id,created_at) VALUES (?1,?2,?3,?4,?5,?6,'Pending',?7,?8)",
            params![id, repo_id, commit, recipe, source.as_str(), path, op_id, now_ms()],
        )?;
        Self::event(&tx, "base", id, None, "Pending", Some(op_id))?;
        tx.commit()?;
        self.get_base(id)
    }

    pub fn get_base(&self, id: &str) -> Result<BaseRow> {
        self.conn
            .query_row(
                &format!("SELECT {} FROM bases WHERE id=?1", Self::BASE_COLS),
                [id],
                Self::map_base,
            )
            .optional()?
            .ok_or_else(|| StateError::NotFound(format!("base {id}")))
    }
    pub fn find_base(&self, key: &str) -> Result<Option<BaseRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM bases WHERE id=?1 OR id LIKE ?1 || '%'",
                    Self::BASE_COLS
                ),
                [key],
                Self::map_base,
            )
            .optional()?)
    }
    pub fn list_bases(&self, repo_id: Option<&str>) -> Result<Vec<BaseRow>> {
        let mut s = self.conn.prepare(&format!(
            "SELECT {} FROM bases WHERE (?1 IS NULL OR repo_id=?1) ORDER BY created_at DESC",
            Self::BASE_COLS
        ))?;
        let v = s
            .query_map([repo_id], Self::map_base)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }
    /// Live (not Failed/Deleting) base for exactly this commit+recipe, including Retired.
    pub fn find_base_for(
        &self,
        repo_id: &str,
        commit: &str,
        recipe: &str,
    ) -> Result<Option<BaseRow>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {} FROM bases WHERE repo_id=?1 AND commit_sha=?2 AND recipe_hash=?3 AND state NOT IN ('Failed','Deleting')", Self::BASE_COLS),
                params![repo_id, commit, recipe],
                Self::map_base,
            )
            .optional()?)
    }
    pub fn newest_ready_base(&self, repo_id: &str) -> Result<Option<BaseRow>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {} FROM bases WHERE repo_id=?1 AND state='Ready' ORDER BY ready_at DESC, id DESC LIMIT 1", Self::BASE_COLS),
                [repo_id],
                Self::map_base,
            )
            .optional()?)
    }
    pub fn fork_count(&self, base_id: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM forks WHERE base_id=?1",
            [base_id],
            |r| r.get(0),
        )?)
    }

    /// Compare-and-set base transition, validated against the state machine.
    pub fn transition_base(
        &mut self,
        id: &str,
        from: BaseState,
        to: BaseState,
        error: Option<&str>,
    ) -> Result<()> {
        if !from.next_allowed().contains(&to) {
            return Err(StateError::IllegalTransition {
                entity: "base",
                from: from.as_str().into(),
                to: to.as_str().into(),
            });
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // A base with forks may only move between Ready and Retired.
        if matches!(to, BaseState::Deleting) {
            let c: i64 =
                tx.query_row("SELECT count(*) FROM forks WHERE base_id=?1", [id], |r| {
                    r.get(0)
                })?;
            if c > 0 {
                return Err(StateError::Conflict {
                    entity: "base",
                    id: id.into(),
                    actual: format!("{c} forks"),
                    expected: "0 forks".into(),
                });
            }
        }
        let ready_at = if to == BaseState::Ready {
            Some(now_ms())
        } else {
            None
        };
        let n = tx.execute(
            "UPDATE bases SET state=?3, error=COALESCE(?4,error), ready_at=COALESCE(?5,ready_at) WHERE id=?1 AND state=?2",
            params![id, from.as_str(), to.as_str(), error, ready_at],
        )?;
        if n == 0 {
            let actual: Option<String> = tx
                .query_row("SELECT state FROM bases WHERE id=?1", [id], |r| r.get(0))
                .optional()?;
            return Err(StateError::Conflict {
                entity: "base",
                id: id.into(),
                actual: actual.unwrap_or_else(|| "missing".into()),
                expected: from.as_str().into(),
            });
        }
        Self::event(&tx, "base", id, Some(from.as_str()), to.as_str(), None)?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_base_info(&mut self, id: &str, driver: &str, stack_json: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE bases SET driver=?2, stack_json=?3 WHERE id=?1",
            params![id, driver, stack_json],
        )?;
        Ok(())
    }
    pub fn delete_base_row(&mut self, id: &str) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM bases WHERE id=?1 AND state IN ('Deleting','Failed','Pending')",
            [id],
        )?;
        Self::event(&tx, "base", id, None, "Removed", None)?;
        tx.commit()?;
        Ok(())
    }

    // ---------------- forks ----------------

    fn map_fork(r: &rusqlite::Row) -> rusqlite::Result<ForkRow> {
        Ok(ForkRow {
            id: r.get(0)?,
            repo_id: r.get(1)?,
            name: r.get(2)?,
            base_id: r.get(3)?,
            path: r.get(4)?,
            branch: r.get(5)?,
            driver: r.get(6)?,
            state: parse_enum(r.get(7)?, ForkState::parse)?,
            detail: parse_enum(r.get(8)?, ForkDetail::parse)?,
            git_dirty: r.get::<_, Option<i64>>(9)?.map(|v| v != 0),
            ahead: r.get(10)?,
            behind: r.get(11)?,
            trash_path: r.get(12)?,
            error: r.get(13)?,
            owner_pid: r.get(14)?,
            op_id: r.get(15)?,
            timings_json: r.get(16)?,
            created_at: r.get(17)?,
            updated_at: r.get(18)?,
        })
    }
    const FORK_COLS: &'static str = "id,repo_id,name,base_id,path,branch,driver,state,detail,git_dirty,ahead,behind,trash_path,error,owner_pid,op_id,timings_json,created_at,updated_at";

    #[allow(clippy::too_many_arguments)]
    pub fn insert_fork(
        &mut self,
        repo_id: &str,
        name: &str,
        base_id: &str,
        path: &str,
        branch: &str,
        driver: &str,
        op_id: &str,
    ) -> Result<ForkRow> {
        let id = new_id();
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Base must still be Ready (checked inside the same transaction that pins it via the FK row).
        let st: Option<String> = tx
            .query_row("SELECT state FROM bases WHERE id=?1", [base_id], |r| {
                r.get(0)
            })
            .optional()?;
        if st.as_deref() != Some("Ready") {
            return Err(StateError::Conflict {
                entity: "base",
                id: base_id.into(),
                actual: st.unwrap_or_else(|| "missing".into()),
                expected: "Ready".into(),
            });
        }
        tx.execute(
            "INSERT INTO forks(id,repo_id,name,base_id,path,branch,driver,state,detail,owner_pid,op_id,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,'Pending','None',?8,?9,?10,?10)",
            params![id, repo_id, name, base_id, path, branch, driver, std::process::id() as i64, op_id, now_ms()],
        )?;
        Self::event(&tx, "fork", &id, None, "Pending", Some(op_id))?;
        tx.commit()?;
        self.get_fork(&id)
    }

    pub fn get_fork(&self, id: &str) -> Result<ForkRow> {
        self.conn
            .query_row(
                &format!("SELECT {} FROM forks WHERE id=?1", Self::FORK_COLS),
                [id],
                Self::map_fork,
            )
            .optional()?
            .ok_or_else(|| StateError::NotFound(format!("fork {id}")))
    }
    pub fn find_fork(&self, repo_id: &str, name: &str) -> Result<Option<ForkRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM forks WHERE repo_id=?1 AND name=?2",
                    Self::FORK_COLS
                ),
                params![repo_id, name],
                Self::map_fork,
            )
            .optional()?)
    }
    pub fn list_forks(&self, repo_id: Option<&str>) -> Result<Vec<ForkRow>> {
        let mut s = self.conn.prepare(&format!(
            "SELECT {} FROM forks WHERE (?1 IS NULL OR repo_id=?1) ORDER BY created_at",
            Self::FORK_COLS
        ))?;
        let v = s
            .query_map([repo_id], Self::map_fork)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Compare-and-set fork transition. Validates the edge and the (state, detail) pair.
    pub fn transition_fork(
        &mut self,
        id: &str,
        from: ForkState,
        to: ForkState,
        detail: ForkDetail,
        error: Option<&str>,
    ) -> Result<()> {
        self.transition_fork_with(id, from, to, detail, error, None)
    }

    /// Like `transition_fork` but also records `trash_path` atomically (write-ahead delete).
    pub fn transition_fork_with(
        &mut self,
        id: &str,
        from: ForkState,
        to: ForkState,
        detail: ForkDetail,
        error: Option<&str>,
        trash_path: Option<&str>,
    ) -> Result<()> {
        if !from.next_allowed().contains(&to) {
            return Err(StateError::IllegalTransition {
                entity: "fork",
                from: from.as_str().into(),
                to: to.as_str().into(),
            });
        }
        if !to.valid_detail().contains(&detail) {
            return Err(StateError::InvalidDetail {
                state: to.as_str().into(),
                detail: detail.as_str().into(),
            });
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE forks SET state=?3, detail=?4, error=?5, trash_path=COALESCE(?6,trash_path), updated_at=?7, owner_pid=?8
             WHERE id=?1 AND state=?2",
            params![id, from.as_str(), to.as_str(), detail.as_str(), error, trash_path, now_ms(), std::process::id() as i64],
        )?;
        if n == 0 {
            let actual: Option<String> = tx
                .query_row("SELECT state FROM forks WHERE id=?1", [id], |r| r.get(0))
                .optional()?;
            return Err(StateError::Conflict {
                entity: "fork",
                id: id.into(),
                actual: actual.unwrap_or_else(|| "missing".into()),
                expected: from.as_str().into(),
            });
        }
        Self::event(&tx, "fork", id, Some(from.as_str()), to.as_str(), None)?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_fork_timings(&mut self, id: &str, json: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE forks SET timings_json=?2 WHERE id=?1",
            params![id, json],
        )?;
        Ok(())
    }
    pub fn set_fork_git(&mut self, id: &str, dirty: bool, ahead: i64, behind: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE forks SET git_dirty=?2, ahead=?3, behind=?4, git_checked_at=?5 WHERE id=?1",
            params![id, dirty as i64, ahead, behind, now_ms()],
        )?;
        Ok(())
    }
    /// Reuse a Failed row's name: reset it to Pending under a new op and base.
    pub fn reclaim_failed_fork(
        &mut self,
        id: &str,
        base_id: &str,
        driver: &str,
        op_id: &str,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE forks SET state='Pending', detail='None', error=NULL, trash_path=NULL, base_id=?2, driver=?3, op_id=?4, owner_pid=?5, updated_at=?6
             WHERE id=?1 AND state='Failed'",
            params![id, base_id, driver, op_id, std::process::id() as i64, now_ms()],
        )?;
        if n == 0 {
            return Err(StateError::Conflict {
                entity: "fork",
                id: id.into(),
                actual: "?".into(),
                expected: "Failed".into(),
            });
        }
        Self::event(&tx, "fork", id, Some("Failed"), "Pending", Some(op_id))?;
        tx.commit()?;
        Ok(())
    }
    pub fn delete_fork_row(&mut self, id: &str) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM forks WHERE id=?1 AND state IN ('Trashed','Failed','Deleting')",
            [id],
        )?;
        Self::event(&tx, "fork", id, None, "Removed", None)?;
        tx.commit()?;
        Ok(())
    }

    // ---------------- ops ----------------

    pub fn insert_op(&mut self, id: &str, kind: &str, target: &str, log_path: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ops(id,kind,target,pid,state,started_at,log_path) VALUES (?1,?2,?3,?4,'Running',?5,?6)",
            params![id, kind, target, std::process::id() as i64, now_ms(), log_path],
        )?;
        Ok(())
    }
    pub fn finish_op(&mut self, id: &str, state: OpState, error: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE ops SET state=?2, ended_at=?3, error=?4 WHERE id=?1 AND state='Running'",
            params![id, state.as_str(), now_ms(), error],
        )?;
        Ok(())
    }
    fn map_op(r: &rusqlite::Row) -> rusqlite::Result<OpRow> {
        Ok(OpRow {
            id: r.get(0)?,
            kind: r.get(1)?,
            target: r.get(2)?,
            pid: r.get(3)?,
            state: parse_enum(r.get(4)?, OpState::parse)?,
            started_at: r.get(5)?,
            ended_at: r.get(6)?,
            log_path: r.get(7)?,
            error: r.get(8)?,
        })
    }
    pub fn get_op(&self, id: &str) -> Result<OpRow> {
        self.conn
            .query_row("SELECT id,kind,target,pid,state,started_at,ended_at,log_path,error FROM ops WHERE id=?1", [id], Self::map_op)
            .optional()?
            .ok_or_else(|| StateError::NotFound(format!("op {id}")))
    }
    pub fn running_ops(&self) -> Result<Vec<OpRow>> {
        let mut s = self.conn.prepare("SELECT id,kind,target,pid,state,started_at,ended_at,log_path,error FROM ops WHERE state='Running'")?;
        let v = s
            .query_map([], Self::map_op)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }
    pub fn recent_ops(&self, limit: i64) -> Result<Vec<OpRow>> {
        let mut s = self.conn.prepare("SELECT id,kind,target,pid,state,started_at,ended_at,log_path,error FROM ops ORDER BY started_at DESC LIMIT ?1")?;
        let v = s
            .query_map([limit], Self::map_op)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    // ---------------- events ----------------

    pub fn events_since(&self, seq: i64, limit: i64) -> Result<Vec<EventRow>> {
        let mut s = self.conn.prepare("SELECT seq,at,entity,entity_id,from_state,to_state,op_id FROM events WHERE seq>?1 ORDER BY seq LIMIT ?2")?;
        let v = s
            .query_map(params![seq, limit], |r| {
                Ok(EventRow {
                    seq: r.get(0)?,
                    at: r.get(1)?,
                    entity: r.get(2)?,
                    entity_id: r.get(3)?,
                    from_state: r.get(4)?,
                    to_state: r.get(5)?,
                    op_id: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }
    pub fn last_event_seq(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(max(seq),0) FROM events", [], |r| r.get(0))?)
    }
}

#[cfg(test)]
mod tests;
