---
name: tine-whoami
description: Find out whether you are inside a Tine fork, and which one (name, branch, base, repo). Use when you are unsure which checkout you are in, before committing, or when a task refers to "your fork".
phase: 1
---

# Which fork am I in?

```bash
tine whoami --json
```

- Inside a fork: `{"ok":true,"data":{"name":"...","branch":"tine/...","repo_path":"...","base_id":"...","commit":"...","path":"..."}}`.
- Not in a fork: exit code 3, `"ok":false`. You are in the main checkout. Create a fork first
  (`tine-fork` skill) instead of editing the main checkout when other agents are active.

The same information is in `.tine/fork.json` at the fork root. Read it; never edit it.
