---
name: tine-status
description: List Tine forks and read their states. Use when asked what forks exist, whether a fork is ready, or to check other agents' environments before acting.
phase: 1
---

# Fork status

```bash
tine status --json --git
```

Each fork has `name`, `path`, `branch`, `state`, `detail`, `git_dirty`, `ahead`, `behind`.

| state | detail | meaning |
|---|---|---|
| Ready | HooksOk | usable, dependencies set up |
| Ready | HooksSkipped | usable, dependency setup skipped |
| Pending/Cloning/Branching/Scrubbing/Hooking | None | being created right now |
| Broken | HooksFailed / FolderDamaged | needs `tine fork repair` or removal (see `tine-recover`) |
| Failed | Interrupted / FolderMissing | creation failed; `tine gc` cleans it up, the name can be reused |
| Deleting/Trashed | None | being removed |

Only act on your own fork. Never remove another agent's fork.
