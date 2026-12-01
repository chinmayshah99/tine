# ADR 0003: Explicit state machines, lock-based ownership, reconcile

- Status: accepted
- Date: 2026-11-30

## Decision

- Every entity (repo, base, fork, op) has a finite state machine declared as data in
  `tine-core::states` (`next_allowed`, and for forks the valid `(state, detail)` pairs). SQLite
  `CHECK` constraints enforce the same pairs.
- Every change is a compare-and-set `UPDATE ... WHERE state = ?` inside a `BEGIN IMMEDIATE`
  transaction that also appends an `events` row. Transactions never span a clone or a subprocess.
- **Record before act:** the row (and its lock) exists before any folder is created. Deletes write
  the trash path into the row before renaming the folder into `trash/`.
- **Ownership is decided by file locks, never PIDs.** Lock order: gc -> repo -> base (by id) -> fork.
  A row in an intermediate state whose lock can be taken has a dead owner.
- `tine gc` reconciles DB rows, folders, trash and ops, finishing or rolling back every
  interrupted operation (two passes, so interrupted items are also collected). `tine doctor`
  reports the same without deleting.
- Debug builds have failpoints at every state and at the edges between a rename and its DB update;
  the crash-matrix tests abort at each one and assert that `gc` leaves nothing behind.

## Consequences

- No hidden states: anything on disk is explained by a row, or removed by `gc` as an orphan.
- The repo lock is held only while registering a base, so slow base warm-ups never block forks.
