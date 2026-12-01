# tine exit codes

With `--json`, failures print `{"v":1,"ok":false,"error":"...","code":N}`.

| code | meaning |
|---|---|
| 0 | success |
| 1 | other error |
| 3 | not a registered repo / not inside a fork / linked worktree |
| 4 | no ready base, base or fork not found |
| 5 | fork name taken or invalid |
| 6 | busy: another tine process holds the lock |
| 7 | not enough free disk (`TINE_MIN_FREE_GB`, default 5) |
| 8 | files driver error (cross-volume, clone unsupported without `--allow-copy`) |
| 9 | adapter resolution error (conflict, bad `tine.toml`) |
| 10 | an adapter or `tine.toml` step failed |
| 11 | fork is in the wrong state for this command |
