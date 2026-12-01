# ADR 0002: Layered adapters ("facets") with capability traits

- Status: accepted
- Date: 2026-11-30

## Context

The design doc had one adapter per ecosystem (uv, Go, Next, Swift). Real repos mix tools at
different layers: Python can be uv, pip+venv or poetry; JS can be npm, pnpm, yarn or bun, with Next
or Vite on top; monorepos hold several of these and own workspace members. Each tool differs in its
lockfile, shared cache, what breaks when a tree moves to another path, and how to rebuild it.

## Decision

1. **A facet is one tool at one layer for one project root.** Layers: `Toolchain`, `PackageManager`,
   `BuildSystem`, `TestRunner`, `Linter`, `Service` (`#[non_exhaustive]`). Families (`py`, `js`,
   `go`, ...) are an open newtype, not an enum. One package-manager facet per lockfile format.
2. **`Facet` is identity + detection only.** Behaviour is in small capability traits reached through
   accessors that default to `None`: `KeyProvider`, `EnvProvider`, `Lifecycle` (warm_base, on_fork,
   health), `PathPolicy` (fork_scrub, path_sensitive), `WorkspaceProvider`. Later: `BuildSystem`,
   `TestRunner`, `Service`. Capability traits are not subtraits of `Facet`, and all are object-safe.
3. **Facets return data, never run anything.** They emit `Step` and `KeySpec` values (in
   `tine-core::plan`); `tine-exec` runs steps with a cleared environment. The same plan feeds the
   CLI, the UI, dry runs and (Phase 3) the action cache.
4. **Resolution** finds candidate roots, detects, collapses workspace members into their workspace
   root, keeps one facet per (root, layer, family), errors on equal-confidence conflicts unless
   `tine.toml` pins one, drops facets whose `requires` are unmet, orders by the `requires` graph,
   and hashes ids, roots and evidence-file bytes into the base's `recipe_hash`.
5. **Shared behaviour by composition:** helpers such as `VenvPolicy`, `LockfileKeys` and
   `ToolVersion` are embedded by facets; there is no inheritance hierarchy.
6. **Facets are Rust code in the binary.** `tine.toml` covers per-repo overrides (pin, disable,
   scrub paths, extra warm/on_fork commands) without new code.

## Consequences

- New ecosystems or build systems (Cargo, Gradle, Bazel, bundler, ...) are a new type, a registry
  line and a fixture; nothing existing changes. Build systems with their own cache (Bazel) can
  declare it and Tine defers to it.
- Every facet must pass the contract tests in `crates/tine-fork/tests/contract.rs` against a
  fixture in `testdata/`: exact detection, deterministic recipe, lockfile-only recipe changes,
  healthy fork at a different absolute path, idempotent `on_fork`, no env leakage.
- Adding a capability later is purely additive (new accessor with a `None` default).
