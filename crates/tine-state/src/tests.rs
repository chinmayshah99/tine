use super::*;

fn db() -> (tempfile::TempDir, Db) {
    let d = tempfile::tempdir().unwrap();
    let db = Db::open(&d.path().join("state.db")).unwrap();
    (d, db)
}

fn ready_base(db: &mut Db) -> (RepoRow, BaseRow) {
    let r = db
        .insert_repo("/r", "/r/.git", "abc", "r", "/store")
        .unwrap();
    db.set_repo_state(&r.id, RepoState::Registering, RepoState::Active)
        .unwrap();
    let b = db
        .insert_base(
            &new_id(),
            &r.id,
            "c1",
            "h1",
            BaseSource::Worktree,
            "/store/bases/x",
            "op",
        )
        .unwrap();
    use BaseState::*;
    for (f, t) in [
        (Pending, Cloning),
        (Cloning, Preparing),
        (Preparing, Warming),
        (Warming, Sealing),
        (Sealing, Ready),
    ] {
        db.transition_base(&b.id, f, t, None).unwrap();
    }
    (r, db.get_base(&b.id).unwrap())
}

#[test]
fn migrations_idempotent_and_version_guard() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("s.db");
    drop(Db::open(&p).unwrap());
    drop(Db::open(&p).unwrap());
    let c = Connection::open(&p).unwrap();
    c.execute_batch("PRAGMA user_version = 99").unwrap();
    drop(c);
    assert!(matches!(Db::open(&p), Err(StateError::SchemaTooNew { .. })));
}

#[test]
fn every_fork_edge_is_enforced() {
    // Exhaustive edge table: for each (from,to) pair, the DB accepts iff the state machine allows it.
    for from in ForkState::ALL {
        for to in ForkState::ALL {
            let (_d, mut db) = db();
            let (r, b) = ready_base(&mut db);
            let f = db
                .insert_fork(&r.id, "f", &b.id, "/p", "tine/f", "apfs", "op")
                .unwrap();
            // Force `from` directly (bypassing the machine) to set up the scenario.
            let det = from.valid_detail()[0];
            db.conn()
                .execute(
                    "UPDATE forks SET state=?2, detail=?3 WHERE id=?1",
                    params![f.id, from.as_str(), det.as_str()],
                )
                .unwrap();
            let res = db.transition_fork(&f.id, *from, *to, to.valid_detail()[0], None);
            assert_eq!(
                res.is_ok(),
                from.next_allowed().contains(to),
                "{from} -> {to}: {res:?}"
            );
        }
    }
}

#[test]
fn invalid_detail_rejected_by_code_and_db() {
    let (_d, mut db) = db();
    let (r, b) = ready_base(&mut db);
    let f = db
        .insert_fork(&r.id, "f", &b.id, "/p", "tine/f", "apfs", "op")
        .unwrap();
    assert!(matches!(
        db.transition_fork(
            &f.id,
            ForkState::Pending,
            ForkState::Cloning,
            ForkDetail::HooksOk,
            None
        ),
        Err(StateError::InvalidDetail { .. })
    ));
    // DB CHECK as a second line of defence.
    let r = db.conn().execute(
        "UPDATE forks SET state='Ready', detail='HooksFailed' WHERE id=?1",
        [&f.id],
    );
    assert!(r.is_err());
}

#[test]
fn stale_cas_conflicts() {
    let (_d, mut db) = db();
    let (r, b) = ready_base(&mut db);
    let f = db
        .insert_fork(&r.id, "f", &b.id, "/p", "tine/f", "apfs", "op")
        .unwrap();
    db.transition_fork(
        &f.id,
        ForkState::Pending,
        ForkState::Cloning,
        ForkDetail::None,
        None,
    )
    .unwrap();
    let e = db
        .transition_fork(
            &f.id,
            ForkState::Pending,
            ForkState::Cloning,
            ForkDetail::None,
            None,
        )
        .unwrap_err();
    assert!(matches!(e, StateError::Conflict { .. }));
}

#[test]
fn base_with_forks_cannot_be_deleted_and_fork_needs_ready_base() {
    let (_d, mut db) = db();
    let (r, b) = ready_base(&mut db);
    db.insert_fork(&r.id, "f", &b.id, "/p", "tine/f", "apfs", "op")
        .unwrap();
    assert!(db
        .transition_base(&b.id, BaseState::Ready, BaseState::Deleting, None)
        .is_err());
    db.transition_base(&b.id, BaseState::Ready, BaseState::Retired, None)
        .unwrap();
    assert!(db
        .insert_fork(&r.id, "g", &b.id, "/q", "tine/g", "apfs", "op")
        .is_err());
    db.transition_base(&b.id, BaseState::Retired, BaseState::Ready, None)
        .unwrap();
    assert!(db
        .insert_fork(&r.id, "g", &b.id, "/q", "tine/g", "apfs", "op")
        .is_ok());
}

#[test]
fn unique_names_and_reclaim_failed() {
    let (_d, mut db) = db();
    let (r, b) = ready_base(&mut db);
    let f = db
        .insert_fork(&r.id, "f", &b.id, "/p", "tine/f", "apfs", "op")
        .unwrap();
    assert!(db
        .insert_fork(&r.id, "f", &b.id, "/p", "tine/f", "apfs", "op")
        .is_err());
    db.transition_fork(
        &f.id,
        ForkState::Pending,
        ForkState::Failed,
        ForkDetail::Interrupted,
        Some("x"),
    )
    .unwrap();
    db.reclaim_failed_fork(&f.id, &b.id, "apfs", "op2").unwrap();
    assert_eq!(db.get_fork(&f.id).unwrap().state, ForkState::Pending);
}

#[test]
fn repo_delete_refused_with_refs_and_events_logged() {
    let (_d, mut db) = db();
    let (r, _b) = ready_base(&mut db);
    assert!(db.delete_repo(&r.id).is_err());
    assert!(db.events_since(0, 100).unwrap().len() >= 7);
}
