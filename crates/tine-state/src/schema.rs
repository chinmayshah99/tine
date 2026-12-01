use tine_core::states::ForkState;

/// The CHECK clause listing every valid (state, detail) pair for forks.
fn fork_detail_check() -> String {
    let pairs: Vec<String> = ForkState::ALL
        .iter()
        .flat_map(|s| {
            s.valid_detail()
                .iter()
                .map(move |d| format!("(state='{}' AND detail='{}')", s.as_str(), d.as_str()))
        })
        .collect();
    pairs.join(" OR ")
}

fn v1() -> String {
    format!(
        r#"
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE repos(
  id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, common_dir TEXT NOT NULL,
  root_commit TEXT NOT NULL, slug TEXT NOT NULL UNIQUE, store_path TEXT NOT NULL,
  state TEXT NOT NULL CHECK(state IN ('Registering','Active')),
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE bases(
  id TEXT PRIMARY KEY, repo_id TEXT NOT NULL REFERENCES repos(id),
  commit_sha TEXT NOT NULL, recipe_hash TEXT NOT NULL,
  source TEXT NOT NULL CHECK(source IN ('Worktree','Pristine')),
  path TEXT NOT NULL, driver TEXT,
  state TEXT NOT NULL CHECK(state IN ('Pending','Cloning','Preparing','Warming','Sealing','Ready','Retired','Deleting','Failed')),
  error TEXT, op_id TEXT, stack_json TEXT,
  created_at INTEGER NOT NULL, ready_at INTEGER);
CREATE UNIQUE INDEX bases_live ON bases(repo_id, commit_sha, recipe_hash) WHERE state NOT IN ('Failed','Deleting');
CREATE TABLE forks(
  id TEXT PRIMARY KEY, repo_id TEXT NOT NULL REFERENCES repos(id),
  name TEXT NOT NULL, base_id TEXT NOT NULL REFERENCES bases(id),
  path TEXT NOT NULL, branch TEXT NOT NULL, driver TEXT NOT NULL,
  state TEXT NOT NULL, detail TEXT NOT NULL DEFAULT 'None',
  git_dirty INTEGER, ahead INTEGER, behind INTEGER, git_checked_at INTEGER,
  trash_path TEXT, error TEXT, owner_pid INTEGER, op_id TEXT, timings_json TEXT,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  UNIQUE(repo_id, name),
  CHECK({check}));
CREATE TABLE ops(
  id TEXT PRIMARY KEY, kind TEXT NOT NULL, target TEXT NOT NULL, pid INTEGER NOT NULL,
  state TEXT NOT NULL CHECK(state IN ('Running','Succeeded','Failed','Cancelled','Abandoned')),
  started_at INTEGER NOT NULL, ended_at INTEGER, log_path TEXT NOT NULL, error TEXT);
CREATE TABLE events(
  seq INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, entity TEXT NOT NULL,
  entity_id TEXT NOT NULL, from_state TEXT, to_state TEXT NOT NULL, op_id TEXT);
"#,
        check = fork_detail_check()
    )
}

pub const MIGRATIONS: &[fn() -> String] = &[v1];
