mod common;
use common::*;
use std::path::Path;

#[test]
fn base_fork_rm_roundtrip() {
    let e = setup(&[
        ("README.md", "hi\n"),
        ("src/main.go", "package main\n"),
        (".gitignore", "node_modules\n"),
    ]);
    // untracked build state in the working tree must reach the base (warm), tracked edits must not
    std::fs::create_dir_all(e.repo.join("node_modules/x")).unwrap();
    std::fs::write(e.repo.join("node_modules/x/index.js"), "warm").unwrap();
    std::fs::write(e.repo.join("README.md"), "dirty edit\n").unwrap();

    let b = e.ok(&["base", "refresh", "--no-warm"]);
    assert_eq!(b["base"]["state"], "Ready");
    assert_eq!(b["reused"], false);
    assert_eq!(
        e.ok(&["base", "refresh", "--no-warm"])["reused"],
        true,
        "same commit+recipe reuses"
    );

    let n = e.ok(&["new", "agent-one"]);
    let f = &n["fork"];
    assert_eq!(f["state"], "Ready");
    assert_eq!(f["detail"], "HooksOk");
    let p = Path::new(f["path"].as_str().unwrap());
    assert_eq!(git(p, &["branch", "--show-current"]), "tine/agent-one");
    assert_eq!(
        std::fs::read_to_string(p.join("README.md")).unwrap(),
        "hi\n",
        "dirty tracked edit not in fork"
    );
    assert_eq!(
        std::fs::read_to_string(p.join("node_modules/x/index.js")).unwrap(),
        "warm"
    );
    assert!(
        git(p, &["status", "--porcelain"]).is_empty(),
        "fork is clean (.tine excluded)"
    );
    // the user's repo is untouched
    assert_eq!(
        std::fs::read_to_string(e.repo.join("README.md")).unwrap(),
        "dirty edit\n"
    );
    assert_eq!(git(&e.repo, &["branch", "--show-current"]), "main");

    // isolation between forks
    let p2 = std::path::PathBuf::from(
        e.ok(&["new", "agent-two", "--no-hooks"])["fork"]["path"]
            .as_str()
            .unwrap(),
    );
    std::fs::write(p.join("src/main.go"), "package changed\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(p2.join("src/main.go")).unwrap(),
        "package main\n"
    );

    // whoami from inside a subdirectory of the fork
    let who = e
        .tine()
        .current_dir(p.join("src"))
        .args(["whoami", "--json"])
        .output()
        .unwrap();
    let who: serde_json::Value = serde_json::from_slice(&who.stdout).unwrap();
    assert_eq!(who["data"]["name"], "agent-one");

    // commands work from inside a fork (repo found via manifest)
    let st = e
        .tine()
        .current_dir(p)
        .args(["status", "--json", "--git"])
        .output()
        .unwrap();
    let st: serde_json::Value = serde_json::from_slice(&st.stdout).unwrap();
    let me = st["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "agent-one")
        .unwrap()
        .clone();
    assert_eq!(me["git_dirty"], true);

    // commit in fork, pull into main repo
    git(
        p,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qam",
            "work",
        ],
    );
    e.ok(&["pull", "agent-one"]);
    assert!(git(&e.repo, &["log", "--oneline", "tine/agent-one"]).contains("work"));

    // name taken / invalid
    assert_eq!(e.json(&["new", "agent-one"])["code"], 5);
    assert_eq!(e.json(&["new", "Bad_Name"])["code"], 5);

    // rm --wait removes folder and row
    e.ok(&["rm", "agent-one", "agent-two", "--wait"]);
    assert!(!p.exists() && !p2.exists());
    assert!(e.forks().is_empty());
    let d = e.ok(&["doctor"]);
    assert!(d["fixed"].as_array().unwrap().is_empty(), "{d}");
    assert_eq!(
        e.store_entries(),
        vec![format!("bases/{}", b["base"]["id"].as_str().unwrap())]
    );
}

#[test]
fn background_reaper_and_gc() {
    let e = setup(&[("a.txt", "a")]);
    e.ok(&["base", "refresh", "--no-warm"]);
    e.ok(&["new", "aa"]);
    e.ok(&["rm", "aa"]);
    // reaper runs detached; wait for it
    for _ in 0..100 {
        if e.forks().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(e.forks().is_empty());
}

#[test]
fn no_base_and_unregistered() {
    let e = setup(&[("a.txt", "a")]);
    assert_eq!(e.json(&["new", "xx"])["code"], 4);
    let other = tempfile::tempdir().unwrap();
    let r = e
        .tine()
        .current_dir(other.path())
        .args(["status", "--json", "--repo", "nope"])
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(3));
}

#[test]
fn new_base_retires_old_unused_and_keeps_used() {
    let e = setup(&[("a.txt", "1")]);
    let b1 = e.ok(&["base", "refresh", "--no-warm"])["base"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    e.ok(&["new", "keep"]);
    std::fs::write(e.repo.join("a.txt"), "2").unwrap();
    git(
        &e.repo,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qam",
            "2",
        ],
    );
    let b2 = e.ok(&["base", "refresh", "--no-warm"])["base"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let bases = e.ok(&["base", "ls"]);
    let st = |id: &str| {
        bases
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["id"] == id)
            .unwrap()["state"]
            .clone()
    };
    assert_eq!(st(&b1), "Ready", "b1 has a fork, stays Ready");
    assert_eq!(st(&b2), "Ready");
    // new forks use the newest base
    let f = e.ok(&["new", "fresh"]);
    assert_eq!(f["fork"]["base_id"], b2);
    e.ok(&["rm", "keep", "--wait"]);
    std::fs::write(e.repo.join("a.txt"), "3").unwrap();
    git(
        &e.repo,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qam",
            "3",
        ],
    );
    e.ok(&["base", "refresh", "--no-warm"]);
    let bases = e.ok(&["base", "ls"]);
    let b1s = bases
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == b1.as_str())
        .unwrap()["state"]
        .clone();
    assert_eq!(b1s, "Retired");
    let g = e.ok(&["gc"]);
    assert!(g["removed_bases"].as_u64().unwrap() >= 1, "{g}");
}

#[test]
fn hooks_run_and_failures_mark_broken_then_repair() {
    // tine.toml on_fork steps exercise the hook path without needing uv/pnpm.
    let e = setup(&[(
        "tine.toml",
        "[fork]\non_fork = [[\"sh\", \"-c\", \"test -f ok || exit 7; echo done > .hooked\"]]\n",
    )]);
    e.ok(&["base", "refresh", "--no-warm"]);
    let v = e.json(&["new", "hk"]);
    assert_eq!(v["code"], 10, "{v}");
    let f = e.forks().into_iter().find(|f| f["name"] == "hk").unwrap();
    assert_eq!(f["state"], "Broken");
    assert_eq!(f["detail"], "HooksFailed");
    std::fs::write(Path::new(f["path"].as_str().unwrap()).join("ok"), "").unwrap();
    let r = e.ok(&["fork", "repair", "hk"]);
    assert_eq!(r["state"], "Ready");
    assert!(Path::new(f["path"].as_str().unwrap())
        .join(".hooked")
        .exists());
}

#[test]
fn concurrent_forks_from_one_base() {
    let e = setup(&[("a.txt", "a")]);
    e.ok(&["base", "refresh", "--no-warm"]);
    let hs: Vec<_> = (0..8)
        .map(|i| {
            let mut c = e.tine();
            std::thread::spawn(move || {
                c.args(["new", &format!("par-{i}"), "--json"])
                    .output()
                    .unwrap()
            })
        })
        .collect();
    for h in hs {
        let o = h.join().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    }
    let forks = e.forks();
    assert_eq!(forks.len(), 8);
    assert!(forks.iter().all(|f| f["state"] == "Ready"));
}

#[test]
fn gc_never_touches_in_progress_fork() {
    let e = setup(&[("tine.toml", "[fork]\non_fork = [[\"sleep\", \"2\"]]\n")]);
    e.ok(&["base", "refresh", "--no-warm"]);
    let mut c = e.tine();
    let h = std::thread::spawn(move || c.args(["new", "slow", "--json"]).output().unwrap());
    std::thread::sleep(std::time::Duration::from_millis(800));
    let g = e.ok(&["gc"]);
    assert!(
        g["fixed"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["id"] != "slow"),
        "{g}"
    );
    let o = h.join().unwrap();
    assert!(o.status.success());
    assert_eq!(e.forks()[0]["state"], "Ready");
}

#[test]
fn adapter_conflict_reported() {
    let e = setup(&[
        ("package.json", "{}"),
        ("package-lock.json", "{}"),
        ("pnpm-lock.yaml", ""),
    ]);
    assert_eq!(e.json(&["base", "refresh", "--no-warm"])["code"], 9);
    let d = e.json(&["detect"]);
    assert_eq!(d["ok"], false);
}

#[test]
fn slow_base_refresh_does_not_block_new_forks() {
    // warm step sleeps 3 s; forks from the existing base must still be quick meanwhile.
    let e = setup(&[
        ("a.txt", "1"),
        ("tine.toml", "[base]\nwarm = [[\"sleep\", \"3\"]]\n"),
    ]);
    e.ok(&["base", "refresh", "--no-warm"]);
    std::fs::write(e.repo.join("a.txt"), "2").unwrap();
    git(
        &e.repo,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qam",
            "2",
        ],
    );
    let mut c = e.tine();
    let h = std::thread::spawn(move || c.args(["base", "refresh", "--json"]).output().unwrap());
    std::thread::sleep(std::time::Duration::from_millis(700));
    // a second refresh of the same commit is refused as busy, not duplicated
    assert_eq!(e.json(&["base", "refresh"])["code"], 6);
    let t = std::time::Instant::now();
    e.ok(&["new", "during-refresh"]);
    assert!(
        t.elapsed() < std::time::Duration::from_secs(2),
        "blocked {:?}",
        t.elapsed()
    );
    assert!(h.join().unwrap().status.success());
}

#[test]
fn skip_a_failing_project_from_the_cli() {
    if std::process::Command::new("uv")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skip: uv not installed");
        return;
    }
    let e = setup(&[
        ("README.md", "x"),
        ("svc/uv.lock", "version = 1\n"),
        (
            "svc/pyproject.toml",
            "[project]\nname = 'svc'\nversion = '0'\n[tool.uv]\nrequired-version = '==999.0'\n",
        ),
    ]);
    // preflight stops it before cloning and points at --skip
    let v = e.json(&["base", "refresh"]);
    assert_eq!(v["code"], 9, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("tine base refresh --skip svc"),
        "{v}"
    );
    assert!(
        e.ok(&["base", "ls"]).as_array().unwrap().is_empty(),
        "nothing built"
    );
    // detect can preview the skip
    let d = e.ok(&["detect", "--skip", "svc"]);
    assert!(d["facets"].as_array().unwrap().is_empty(), "{d}");
    // --skip builds the base; forks inherit the skip and never run svc's setup
    e.ok(&["base", "refresh", "--skip", "svc"]);
    let f = e.ok(&["new", "skipper"]);
    assert_eq!(f["fork"]["detail"], "HooksOk");
    let p = std::path::PathBuf::from(f["fork"]["path"].as_str().unwrap());
    let inside = e
        .tine()
        .current_dir(&p)
        .args(["detect", "--json"])
        .output()
        .unwrap();
    let inside: serde_json::Value = serde_json::from_slice(&inside.stdout).unwrap();
    assert!(
        inside["data"]["facets"].as_array().unwrap().is_empty(),
        "fork re-detected svc: {inside}"
    );
    assert!(
        !e.repo.join("tine.toml").exists(),
        "--skip alone does not touch the repo"
    );
    // --save remembers it in tine.toml; a bad folder is rejected
    e.ok(&["base", "refresh", "--skip", "svc", "--save"]);
    assert!(std::fs::read_to_string(e.repo.join("tine.toml"))
        .unwrap()
        .contains("svc/**"));
    assert_eq!(e.json(&["base", "refresh", "--skip", "nope"])["ok"], false);
}

#[test]
fn auto_skip_preflight_and_warm_failures() {
    let has = |t: &str| {
        std::process::Command::new(t)
            .arg("--version")
            .output()
            .is_ok()
    };
    if !has("uv") || !has("python3") {
        eprintln!("skip: uv/python3 not installed");
        return;
    }
    let e = setup(&[
        ("README.md", "x"),
        // fails the tool check (impossible uv version)
        ("old/uv.lock", "version = 1\n"),
        (
            "old/pyproject.toml",
            "[project]\nname = 'old'\nversion = '0'\n[tool.uv]\nrequired-version = '==999.0'\n",
        ),
        // passes the check, but its setup fails (package does not exist)
        ("bad/requirements.txt", "tine-no-such-package-xyz==0.0.1\n"),
    ]);
    // without auto-skip: stops at the tool check
    assert_eq!(e.json(&["base", "refresh"])["code"], 9);
    let o = e.ok(&["base", "refresh", "--auto-skip"]);
    let notes = o["auto_skipped"].as_array().unwrap();
    let got: Vec<(String, String)> = notes
        .iter()
        .map(|n| {
            (
                n["root"].as_str().unwrap().into(),
                n["stage"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert!(got.contains(&("old".into(), "preflight".into())), "{got:?}");
    assert!(got.contains(&("bad".into(), "warm".into())), "{got:?}");
    // forks inherit both skips: no hooks run for them, fork is healthy
    let f = e.ok(&["new", "auto"]);
    assert_eq!(f["fork"]["detail"], "HooksOk");
    let p = std::path::PathBuf::from(f["fork"]["path"].as_str().unwrap());
    let skip = std::fs::read_to_string(p.join(".tine/skip")).unwrap();
    assert!(skip.contains("old") && skip.contains("bad"), "{skip}");
    // a later refresh WITHOUT auto-skip does not silently reuse the auto-skipped base
    assert_eq!(e.json(&["base", "refresh"])["code"], 9);
    // tine.toml can turn it on by default
    std::fs::write(e.repo.join("tine.toml"), "[base]\nauto_skip = true\n").unwrap();
    git(&e.repo, &["add", "-A"]);
    git(
        &e.repo,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "cfg",
        ],
    );
    assert_eq!(e.ok(&["base", "refresh"])["base"]["state"], "Ready");
}

#[test]
fn auto_skip_never_skips_the_repo_root() {
    let e = setup(&[(
        "tine.toml",
        "[base]\nwarm = [[\"sh\", \"-c\", \"exit 3\"]]\n",
    )]);
    let v = e.json(&["base", "refresh", "--auto-skip"]);
    assert_eq!(v["code"], 10, "{v}");
}
