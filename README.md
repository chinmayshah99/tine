# tine

Tine gives every coding agent its own isolated, warm copy of a repo. Each fork is a
copy-on-write clone of a prepared **base** (dependencies installed, builds done) on its own
git branch `tine/<name>`. A fork takes almost no extra disk space and is ready in seconds.

## Build

```bash
cargo build --release
```

The binary is at `target/release/tine`. Copy-on-write cloning uses the macOS platform driver
(`crates/tine-platform/src/macos.rs`). Pass `--allow-copy` to fall back to a full copy.

## Quick start

```bash
tine repo add .            # register the repo
tine base refresh          # build a warm base for HEAD
tine new my-task           # create a fork on branch tine/my-task
cd "$(tine path my-task)"
tine whoami                # inside a fork: which fork is this
tine pull my-task          # in the main repo: fetch tine/my-task
tine rm my-task
```

## Commands

| command | purpose |
|---|---|
| `repo add/ls/rm` | manage registered repos |
| `base refresh/ls/rm` | build or reuse the warm base forks are cloned from |
| `new <name>` | create a fork |
| `rm <names…>` | remove forks |
| `status` / `ls` | list forks (`--git` refreshes dirty/ahead/behind) |
| `path <name>` | print a fork's path |
| `whoami` | show the current fork |
| `pull <name>` | fetch a fork's branch into the main repo |
| `fork repair/health` | re-run hooks, run adapter health checks |
| `detect` | show the adapter stack detected for the repo |
| `gc`, `doctor` | reconcile state, check and repair against disk |
| `ui` | start the local web UI (default port 7777) |
| `skills install/list` | install agent skills into `.claude/skills` |

Global flags: `-r/--repo` picks the repo, and `--json` gives machine-readable output.
For exit codes, see [docs/exit-codes.md](docs/exit-codes.md).

## Adapters

Language adapters (JS, Python, Go) detect projects, warm the base and run per-fork hooks.
Per-repo settings live in `tine.toml`. See [docs/adr](docs/adr) for the design.

## Agent skills

`skills/` holds Claude Code skills (`tine-fork`, `tine-handoff`, `tine-recover`, `tine-status`,
`tine-whoami`). Install them with `tine skills install`, or add `--user` to put them in `~/.claude/skills`.

## License

[MIT](LICENSE)
