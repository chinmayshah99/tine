---
name: tine-handoff
description: Hand finished work from a Tine fork back to the main repo. Use when your task in a fork is done and the branch needs to reach the main checkout or a reviewer.
phase: 1
---

# Handing work back

1. Commit everything on your fork branch (`tine whoami` shows it).
2. Tell the human the branch name. From the **main checkout** they (or you, if asked) fetch it:

```bash
tine pull <name>
```

   This creates or updates `tine/<name>` in the main repo. It does not merge.
3. Merging, rebasing onto main and running the full test suite happen in the integration fork
   (a later Tine phase). Until then, leave merging to the human unless told otherwise.
4. Once the branch is fetched, remove your fork:

```bash
tine rm <name>
```
