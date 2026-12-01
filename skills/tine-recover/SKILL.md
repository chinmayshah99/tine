---
name: tine-recover
description: Fix a Tine fork whose environment is broken - state Broken, HooksFailed, missing .venv or node_modules, or "tine new" exited with code 10. Use when dependency setup in a fork failed or the fork's environment stopped working.
phase: 1
---

# Recovering a broken fork

1. Look at the state:

```bash
tine status <name> --json
```

   - `state: "Broken", detail: "HooksFailed"`: dependency setup (on_fork) failed or was interrupted.
   - `state: "Broken", detail: "FolderDamaged"`: the folder is gone or damaged. Go to step 4.
   - `state: "Ready", detail: "HooksSkipped"`: created with `--no-hooks`; run step 2 to set up deps.

2. Re-run setup:

```bash
tine fork repair <name>
```

3. If it fails again, read the error tail in the JSON output. Typical causes: a package missing from
   the shared offline cache (the base needs `tine base refresh` after a lockfile change), or a tool
   (uv, pnpm, go) not on PATH. Report it to the human with the error text; do not hand-edit `.venv` or `node_modules`.

4. Start over with a fresh fork (your committed work stays on the old branch until you remove it):

```bash
tine rm <name>
tine new <name>-2
```
