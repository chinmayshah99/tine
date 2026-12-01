//! Adapter contract tests (design §7.6), run against every fixture in testdata/.
//! A fixture whose tool is missing is skipped with a message, unless TINE_REQUIRE_TOOLS=1.

use std::path::{Path, PathBuf};
use tine_core::TineHome;
use tine_fork::{BaseOpts, NewOpts, RepoOpts, Tine};

struct Case {
    fixture: &'static str,
    facets: &'static [&'static str],
    tools: &'static [&'static str],
    lockfile: Option<&'static str>,
}

const CASES: &[Case] = &[
    Case {
        fixture: "py-uv",
        facets: &["py.python@.", "py.uv@."],
        tools: &["uv", "python3"],
        lockfile: Some("uv.lock"),
    },
    Case {
        fixture: "py-pip",
        facets: &["py.python@.", "py.pip@."],
        tools: &["python3"],
        lockfile: Some("requirements.txt"),
    },
    Case {
        fixture: "js-npm",
        facets: &["js.node@.", "js.npm@."],
        tools: &["npm", "node"],
        lockfile: Some("package-lock.json"),
    },
    Case {
        fixture: "js-pnpm-next",
        facets: &["js.node@.", "js.pnpm@.", "js.next@apps/web"],
        tools: &["pnpm", "node"],
        lockfile: Some("pnpm-lock.yaml"),
    },
    Case {
        fixture: "go-mod",
        facets: &["go.toolchain@.", "go.mod@."],
        tools: &["go"],
        lockfile: Some("go.mod"),
    },
    Case {
        fixture: "swift-spm",
        facets: &["swift.toolchain@.", "swift.spm@."],
        tools: &["swift"],
        lockfile: Some("Package.swift"),
    },
    Case {
        fixture: "mixed-monorepo",
        facets: &[
            "go.toolchain@api",
            "py.python@ml",
            "js.node@web",
            "go.mod@api",
            "py.uv@ml",
            "js.npm@web",
        ],
        tools: &["go", "uv", "npm"],
        lockfile: None,
    },
];

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
}

fn have(tool: &str) -> bool {
    std::process::Command::new("sh")
        .args(["-c", &format!("command -v {tool}")])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn git(dir: &Path, args: &[&str]) {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

fn commit_all(dir: &Path) {
    git(dir, &["add", "-A"]);
    git(
        dir,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    );
}

/// Copy a fixture into a fresh git repo.
fn repo_from(fixture: &str, into: &Path) -> PathBuf {
    let dst = into.join(fixture);
    tine_files::copy_tree(&fixtures().join(fixture), &dst).unwrap();
    git(&dst, &["init", "-q", "-b", "main"]);
    commit_all(&dst);
    dst.canonicalize().unwrap()
}

fn ids(s: &tine_adapters::Stack) -> Vec<String> {
    s.facets
        .iter()
        .map(|f| format!("{}@{}", f.id, f.root))
        .collect()
}

#[test]
fn detection_is_exact_and_deterministic() {
    for c in CASES {
        let s = tine_adapters::resolve(&fixtures().join(c.fixture)).unwrap();
        assert_eq!(ids(&s), c.facets, "{}", c.fixture);
        for _ in 0..2 {
            assert_eq!(
                tine_adapters::resolve(&fixtures().join(c.fixture))
                    .unwrap()
                    .recipe_hash,
                s.recipe_hash,
                "{} not deterministic",
                c.fixture
            );
        }
    }
    assert!(tine_adapters::resolve(&fixtures().join("conflict")).is_err());
}

#[test]
fn every_facet_is_covered_by_a_fixture() {
    let covered: Vec<&str> = CASES
        .iter()
        .flat_map(|c| c.facets.iter().map(|f| f.split('@').next().unwrap()))
        .collect();
    for f in tine_adapters::facets::registry() {
        assert!(
            covered.contains(&f.meta().id),
            "facet {} has no fixture",
            f.meta().id
        );
    }
}

#[test]
fn recipe_changes_with_lockfile_only() {
    let d = tempfile::tempdir().unwrap();
    for c in CASES {
        let Some(lock) = c.lockfile else { continue };
        let r = repo_from(c.fixture, d.path());
        let h0 = tine_adapters::resolve(&r).unwrap().recipe_hash;
        std::fs::write(r.join("NOTES.md"), "unrelated").unwrap();
        assert_eq!(
            tine_adapters::resolve(&r).unwrap().recipe_hash,
            h0,
            "{}: unrelated file changed the recipe",
            c.fixture
        );
        let mut bytes = std::fs::read(r.join(lock)).unwrap();
        bytes.extend_from_slice(b"\n");
        std::fs::write(r.join(lock), bytes).unwrap();
        assert_ne!(
            tine_adapters::resolve(&r).unwrap().recipe_hash,
            h0,
            "{}: lockfile change ignored",
            c.fixture
        );
    }
}

#[test]
fn base_then_fork_at_another_path_is_healthy_and_hooks_are_idempotent() {
    let require = std::env::var("TINE_REQUIRE_TOOLS").as_deref() == Ok("1");
    // Env that would break tools if it leaked into steps (clean-env contract).
    std::env::set_var("NODE_OPTIONS", "--require /nonexistent/tine-poison.js");
    std::env::set_var("VIRTUAL_ENV", "/nonexistent/venv");
    std::env::set_var("GOFLAGS", "-mod=bogus");
    std::env::set_var("TINE_MIN_FREE_GB", "0");
    for c in CASES {
        if let Some(t) = c.tools.iter().find(|t| !have(t)) {
            assert!(!require, "{}: tool {t} missing", c.fixture);
            eprintln!("skip {}: {t} not installed", c.fixture);
            continue;
        }
        let d = tempfile::tempdir().unwrap();
        let tine = Tine::new(TineHome::new(d.path().join("home"))).unwrap();
        let repo_dir = repo_from(c.fixture, d.path());
        let repo = tine.repo_add(&repo_dir, &RepoOpts::default()).unwrap();
        let base = tine
            .base_refresh(&repo, &BaseOpts::default())
            .unwrap_or_else(|e| panic!("{}: base: {e}", c.fixture));
        let fork = tine
            .fork_new(&repo, "contract", &NewOpts::default())
            .unwrap_or_else(|e| panic!("{}: fork: {e}", c.fixture));
        assert_ne!(fork.fork.path, base.base.path);
        assert_eq!(fork.fork.detail.as_str(), "HooksOk", "{}", c.fixture);
        // Health must pass in the fork, whose absolute path differs from the base's.
        let checks = tine
            .fork_health(&repo, "contract")
            .unwrap_or_else(|e| panic!("{}: health: {e}", c.fixture));
        // Every lifecycle-capable facet contributed a health check.
        let expected = tine_adapters::resolve(Path::new(&fork.fork.path))
            .unwrap()
            .facets
            .iter()
            .filter(|f| f.facet.lifecycle().is_some())
            .count();
        assert!(checks.len() >= expected, "{}: {checks:?}", c.fixture);
        // Re-running on_fork (repair) is idempotent and leaves it healthy.
        let again = tine
            .fork_repair(&repo, "contract")
            .unwrap_or_else(|e| panic!("{}: repair: {e}", c.fixture));
        assert_eq!(again.state.as_str(), "Ready");
        tine.fork_health(&repo, "contract").unwrap();
        // Path-sensitive outputs must not point at the base.
        if let Ok(cfg) =
            std::fs::read_to_string(Path::new(&fork.fork.path).join(".venv/pyvenv.cfg"))
        {
            assert!(
                !cfg.contains(&base.base.path),
                "{}: venv points at base",
                c.fixture
            );
        }
        let id = tine.fork_rm(&repo, "contract").unwrap();
        tine.reap(&id).unwrap();
    }
}

#[test]
fn agent_worktrees_are_left_out_of_base_and_forks() {
    std::env::set_var("TINE_MIN_FREE_GB", "0");
    let d = tempfile::tempdir().unwrap();
    let tine = Tine::new(TineHome::new(d.path().join("home"))).unwrap();
    let repo_dir = d.path().join("repo");
    std::fs::create_dir_all(repo_dir.join(".claude/worktrees/old/src")).unwrap();
    std::fs::create_dir_all(repo_dir.join(".claude/skills/s")).unwrap();
    std::fs::write(repo_dir.join(".gitignore"), ".claude/worktrees/\n").unwrap();
    std::fs::write(repo_dir.join("README.md"), "hi\n").unwrap();
    std::fs::write(repo_dir.join(".claude/skills/s/SKILL.md"), "s\n").unwrap();
    std::fs::write(repo_dir.join(".claude/worktrees/old/src/a.txt"), "x\n").unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    commit_all(&repo_dir);
    let repo = tine.repo_add(&repo_dir, &RepoOpts::default()).unwrap();
    let base = tine.base_refresh(&repo, &BaseOpts::default()).unwrap();
    let fork = tine
        .fork_new(&repo, "wt-test", &NewOpts::default())
        .unwrap();
    for root in [&base.base.path, &fork.fork.path] {
        let root = Path::new(root);
        assert!(!root.join(".claude/worktrees").exists(), "{root:?}");
        assert!(root.join(".claude/skills/s/SKILL.md").exists(), "{root:?}");
    }
    // The user's own repo is untouched.
    assert!(repo_dir.join(".claude/worktrees/old/src/a.txt").exists());
}

#[test]
fn swift_fork_of_a_built_base_builds() {
    if !have("swift") {
        assert!(
            std::env::var("TINE_REQUIRE_TOOLS").as_deref() != Ok("1"),
            "swift missing"
        );
        eprintln!("skip: swift not installed");
        return;
    }
    std::env::set_var("TINE_MIN_FREE_GB", "0");
    let d = tempfile::tempdir().unwrap();
    let tine = Tine::new(TineHome::new(d.path().join("home"))).unwrap();
    let repo_dir = repo_from("swift-spm", d.path());
    let build = |dir: &Path| {
        std::process::Command::new("swift")
            .arg("build")
            .current_dir(dir)
            .output()
            .unwrap()
    };
    // The user's tree has a finished build; its module cache records the user's path.
    assert!(build(&repo_dir).status.success());
    let repo = tine.repo_add(&repo_dir, &RepoOpts::default()).unwrap();
    tine.base_refresh(&repo, &BaseOpts::default()).unwrap();
    let fork = tine
        .fork_new(&repo, "swift-build", &NewOpts::default())
        .unwrap();
    let o = build(Path::new(&fork.fork.path));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn untracked_tine_toml_reaches_base_and_forks() {
    std::env::set_var("TINE_MIN_FREE_GB", "0");
    let d = tempfile::tempdir().unwrap();
    let tine = Tine::new(TineHome::new(d.path().join("home"))).unwrap();
    let repo_dir = d.path().join("repo");
    std::fs::create_dir_all(repo_dir.join("broken")).unwrap();
    std::fs::write(repo_dir.join("README.md"), "hi\n").unwrap();
    // A project whose lockfile fails preflight; the uncommitted tine.toml ignores it.
    std::fs::write(repo_dir.join("broken/package.json"), "{}\n").unwrap();
    std::fs::write(repo_dir.join("broken/package-lock.json"), "{}\n").unwrap();
    std::fs::write(repo_dir.join("broken/pnpm-lock.yaml"), "\n").unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    commit_all(&repo_dir);
    let toml = "[adapters]\nignore = [\"broken/**\"]\n";
    std::fs::write(repo_dir.join("tine.toml"), toml).unwrap();
    let repo = tine.repo_add(&repo_dir, &RepoOpts::default()).unwrap();
    let base = tine.base_refresh(&repo, &BaseOpts::default()).unwrap();
    let fork = tine
        .fork_new(&repo, "toml-check", &NewOpts::default())
        .unwrap();
    for root in [&base.base.path, &fork.fork.path] {
        let got = std::fs::read_to_string(Path::new(root).join("tine.toml")).unwrap();
        assert_eq!(got, toml, "{root}");
    }
}
