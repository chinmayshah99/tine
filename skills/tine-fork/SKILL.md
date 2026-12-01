---
name: tine-fork
description: Get your own isolated, warm copy of the repo with Tine before you change code. Use when starting a coding task in a repo that other agents also work in, when asked to "work in a fork", "use tine", "get your own environment", or when parallel agents could collide on files, ports or builds.
phase: 1
---

# Working in your own Tine fork

Tine gives every agent its own copy-on-write clone of a warm base: dependencies installed, builds done,
its own git branch `tine/<name>`. A fork costs almost no disk and is ready in seconds.

## Start a task

```bash
tine new <task-slug> --json
```

- `<task-slug>`: 2-40 chars, lowercase letters, digits and `-`, starting with a letter (e.g. `fix-login-redirect`).
- Output: `{"v":1,"ok":true,"data":{"fork":{"name":..., "path":..., "state":"Ready", "detail":"HooksOk"}, "timings":{...}}}`.
- Then work **only** inside `data.fork.path`:

```bash
cd "$(tine path <task-slug>)"
```

If it fails with exit code 4 ("no ready base"), build one first, then retry `tine new`:

```bash
tine base refresh
```

## While working

- Commit on the fork's branch (`tine/<name>`); it is already checked out.
- Never edit the base (`.../bases/...`) or another agent's fork.
- Never delete `.tine/` in the fork; it identifies the fork (`tine whoami`).
- Dependencies are already installed. Re-run installs only if you changed a lockfile.

## Finish

Hand the branch back (see the `tine-handoff` skill), then remove the fork:

```bash
tine rm <task-slug>
```

## Exit codes

| code | meaning | what to do |
|---|---|---|
| 3 | not a registered repo / not in a fork | run from the repo, or `tine repo add` |
| 4 | no base / fork not found | `tine base refresh`, check the name with `tine status` |
| 5 | name taken or invalid | pick another name |
| 6 | busy (another tine process) | wait a few seconds and retry |
| 7 | low disk | tell the human; do not delete other forks |
| 9 | a project's tool is missing or too old (found before starting) | read the `fix:` line; if that project is not part of your task, tell the human it can be skipped with `tine base refresh --skip <dir>` |
| 10 | an adapter hook failed | see the `tine-recover` skill |
