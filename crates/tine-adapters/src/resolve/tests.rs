use super::*;
use std::fs;

fn w(root: &Path, p: &str, s: &str) {
    let f = root.join(p);
    fs::create_dir_all(f.parent().unwrap()).unwrap();
    fs::write(f, s).unwrap();
}
fn gitdir() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::process::Command::new("git")
        .arg("-C")
        .arg(d.path())
        .args(["init", "-q"])
        .output()
        .unwrap();
    d
}
fn ids(s: &Stack) -> Vec<String> {
    s.facets
        .iter()
        .map(|f| format!("{}@{}", f.id, f.root))
        .collect()
}

#[test]
fn uv_project() {
    let d = gitdir();
    w(d.path(), "pyproject.toml", "");
    w(d.path(), "uv.lock", "x");
    let s = resolve(d.path()).unwrap();
    assert_eq!(ids(&s), ["py.python@.", "py.uv@."]);
    let p = s.plan(d.path(), Path::new("/sh"), Phase::OnFork);
    assert!(p.scrub.contains(&".venv".to_string()));
    assert!(p.env.iter().any(|e| e.key == "UV_LINK_MODE"));
}

#[test]
fn pip_only_without_lock() {
    let d = gitdir();
    w(d.path(), "requirements.txt", "requests");
    assert_eq!(
        ids(&resolve(d.path()).unwrap()),
        ["py.python@.", "py.pip@."]
    );
}

#[test]
fn pnpm_workspace_collapses_members_and_next_requires_pm() {
    let d = gitdir();
    w(d.path(), "package.json", "{}");
    w(d.path(), "pnpm-lock.yaml", "");
    w(d.path(), "pnpm-workspace.yaml", "packages:\n  - 'apps/*'\n");
    w(d.path(), "apps/web/package.json", "{}");
    w(d.path(), "apps/web/next.config.js", "");
    let s = resolve(d.path()).unwrap();
    assert_eq!(ids(&s), ["js.node@.", "js.pnpm@.", "js.next@apps/web"]);
    // next alone (no package manager anywhere) is dropped with a warning
    let e = gitdir();
    w(e.path(), "next.config.js", "");
    let s = resolve(e.path()).unwrap();
    assert!(s.facets.is_empty() && !s.warnings.is_empty());
}

#[test]
fn mixed_monorepo_and_go_work() {
    let d = gitdir();
    w(d.path(), "api/go.mod", "module x");
    w(d.path(), "ml/uv.lock", "");
    w(d.path(), "web/package-lock.json", "{}");
    w(d.path(), "web/package.json", "{}");
    let s = resolve(d.path()).unwrap();
    let v = ids(&s);
    for want in ["go.mod@api", "py.uv@ml", "js.npm@web"] {
        assert!(v.contains(&want.to_string()), "{v:?}");
    }
    let g = gitdir();
    w(g.path(), "go.work", "go 1.22\nuse (\n  ./a\n  ./b\n)\n");
    w(g.path(), "a/go.mod", "module a");
    w(g.path(), "b/go.mod", "module b");
    assert_eq!(ids(&resolve(g.path()).unwrap()), ["go.mod@."]);
}

#[test]
fn conflict_and_pin() {
    let d = gitdir();
    w(d.path(), "package.json", "{}");
    w(d.path(), "package-lock.json", "{}");
    w(d.path(), "pnpm-lock.yaml", "");
    assert!(matches!(
        resolve(d.path()),
        Err(AdapterError::Conflict { .. })
    ));
    w(
        d.path(),
        "tine.toml",
        "[adapters]\npin = { \".\" = [\"js.pnpm\"] }\n",
    );
    assert_eq!(ids(&resolve(d.path()).unwrap()), ["js.node@.", "js.pnpm@."]);
    w(d.path(), "tine.toml", "[adapters]\ndisable = [\"nope\"]\n");
    assert!(matches!(
        resolve(d.path()),
        Err(AdapterError::UnknownFacet(_))
    ));
}

#[test]
fn recipe_hash_tracks_lockfile_only() {
    let d = gitdir();
    w(d.path(), "uv.lock", "a");
    let h1 = resolve(d.path()).unwrap().recipe_hash;
    assert_eq!(h1, resolve(d.path()).unwrap().recipe_hash);
    w(d.path(), "README.md", "x");
    assert_eq!(h1, resolve(d.path()).unwrap().recipe_hash);
    w(d.path(), "uv.lock", "b");
    assert_ne!(h1, resolve(d.path()).unwrap().recipe_hash);
}

#[test]
fn uses_git_view_not_directory_names() {
    let d = gitdir();
    w(d.path(), "uv.lock", "");
    w(d.path(), ".gitignore", "generated/\n");
    w(d.path(), "generated/uv.lock", ""); // gitignored -> not scanned
    w(d.path(), "third_party/lib/uv.lock", ""); // a name alone means nothing -> scanned
    w(d.path(), "vendor-x/uv.lock", "");
    w(
        d.path(),
        ".gitattributes",
        "vendor-x/** linguist-vendored\n",
    ); // marked -> skipped
    w(d.path(), "nested/uv.lock", "");
    std::process::Command::new("git")
        .arg("-C")
        .arg(d.path().join("nested"))
        .args(["init", "-q"])
        .output()
        .unwrap(); // nested repo -> skipped
    let s = resolve(d.path()).unwrap();
    assert_eq!(ids(&s), ["py.uv@.", "py.uv@third_party/lib"]);
    let why: Vec<String> = s.skipped.iter().map(|(p, w)| format!("{p}:{w}")).collect();
    assert!(
        why.contains(&"vendor-x:marked vendored/generated in .gitattributes".to_string()),
        "{why:?}"
    );
    assert!(
        why.contains(&"nested:nested git repository".to_string()),
        "{why:?}"
    );
    // tine.toml overrides
    w(
        d.path(),
        "tine.toml",
        "[adapters]\nignore = [\"third_party/**\"]\ninclude = [\"vendor-x\"]\n",
    );
    let s = resolve(d.path()).unwrap();
    assert_eq!(ids(&s), ["py.uv@.", "py.uv@vendor-x"]);
}

#[test]
fn version_specs() {
    use crate::version_satisfies as v;
    assert!(v("0.12.2", "==0.12.2"));
    assert!(!v("0.4.22", "==0.12.2"));
    assert!(v("0.5.1", ">=0.5"));
    assert!(!v("0.4.22", ">=0.5"));
    assert!(v("0.5.1", ">=0.5,<1"));
    assert!(!v("1.0.0", ">=0.5,<1"));
    assert!(v("0.12.9", "==0.12.*"));
    assert!(v("1.4.2", "~=1.4"));
    assert!(!v("2.0", "~=1.4"));
}

#[test]
fn preflight_reports_missing_tool_and_uv_version() {
    let d = gitdir();
    w(d.path(), "svc/uv.lock", "");
    w(
        d.path(),
        "svc/pyproject.toml",
        "[project]\nname='x'\n[tool.uv]\nrequired-version = '==999.0'\n",
    );
    let s = resolve(d.path()).unwrap();
    let probs = s.preflight(d.path(), Path::new("/sh"), Phase::WarmBase);
    let has_uv = std::process::Command::new("uv")
        .arg("--version")
        .output()
        .is_ok();
    if has_uv {
        assert!(
            probs
                .iter()
                .any(|p| p.message.contains("requires uv ==999.0") && p.root == "svc"),
            "{probs:?}"
        );
    } else {
        assert!(
            probs
                .iter()
                .any(|p| p.message.contains("`uv` is not installed")),
            "{probs:?}"
        );
    }
    assert!(probs[0].fix.contains("--skip svc"), "{probs:?}");
}

#[test]
fn skip_flag_skip_file_and_save() {
    let d = gitdir();
    w(d.path(), "uv.lock", "");
    w(d.path(), "svc/uv.lock", "");
    let base = resolve(d.path()).unwrap();
    assert_eq!(ids(&base), ["py.uv@.", "py.uv@svc"]);
    let s = resolve_skipping(d.path(), &["svc/".into()]).unwrap();
    assert_eq!(ids(&s), ["py.uv@."]);
    assert_ne!(
        s.recipe_hash, base.recipe_hash,
        "skips change the base recipe"
    );
    assert!(matches!(
        resolve_skipping(d.path(), &["nope".into()]),
        Err(AdapterError::Config(_))
    ));
    // the per-base skip file (what forks inherit) has the same effect
    w(d.path(), ".tine/skip", "svc\n");
    assert_eq!(ids(&resolve(d.path()).unwrap()), ["py.uv@."]);
    std::fs::remove_file(d.path().join(".tine/skip")).unwrap();
    // --save writes tine.toml, keeping existing content
    w(
        d.path(),
        "tine.toml",
        "# keep me\n[fork]\nscrub = [\"tmp\"]\n",
    );
    let added = crate::config::save_skips(d.path(), &["svc".into()]).unwrap();
    assert_eq!(added, ["svc/**"]);
    assert!(
        crate::config::save_skips(d.path(), &["svc".into()])
            .unwrap()
            .is_empty(),
        "idempotent"
    );
    let t = std::fs::read_to_string(d.path().join("tine.toml")).unwrap();
    assert!(t.contains("# keep me") && t.contains("svc/**"), "{t}");
    assert_eq!(ids(&resolve(d.path()).unwrap()), ["py.uv@."]);
}
