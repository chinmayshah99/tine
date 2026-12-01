//! Crash matrix: abort at every failpoint, then `tine gc` must leave no orphans and the
//! fork name must be reusable.
mod common;
use common::*;

#[test]
fn fork_crash_matrix() {
    let fork_points = [
        "fork.pending",
        "fork.cloning",
        "fork.after_clone",
        "fork.branching.before_rename",
        "fork.branching.after_rename",
        "fork.scrubbing",
        "fork.hooking",
    ];
    let e = setup(&[
        ("a.txt", "a"),
        ("tine.toml", "[fork]\non_fork = [[\"true\"]]\n"),
    ]);
    let base = e.ok(&["base", "refresh", "--no-warm"])["base"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    for fp in fork_points {
        let o = e
            .tine()
            .env("TINE_FAILPOINT", fp)
            .args(["new", "crash", "--json"])
            .output()
            .unwrap();
        assert!(!o.status.success(), "{fp} should abort");
        let g = e.ok(&["gc"]);
        assert!(g["in_progress"].as_array().unwrap().is_empty(), "{fp}: {g}");
        // whatever state it was left in, gc or rm must clean it, and the name must be reusable
        let left: Vec<_> = e
            .forks()
            .into_iter()
            .filter(|f| f["name"] == "crash")
            .collect();
        if let Some(f) = left.first() {
            assert!(
                matches!(f["state"].as_str().unwrap(), "Broken"),
                "{fp}: {f}"
            );
            e.ok(&["rm", "crash", "--wait"]);
        }
        assert!(e.forks().is_empty(), "{fp}");
        assert_eq!(
            e.store_entries(),
            vec![format!("bases/{base}")],
            "{fp}: orphans left"
        );
        e.ok(&["new", "crash"]);
        e.ok(&["rm", "crash", "--wait"]);
        let d = e.ok(&["doctor"]);
        assert!(d["fixed"].as_array().unwrap().is_empty(), "{fp}: {d}");
    }
}

#[test]
fn rm_crash_points() {
    for fp in ["fork.rm.after_db_before_rename", "fork.rm.after_rename"] {
        let e = setup(&[("a.txt", "a")]);
        let base = e.ok(&["base", "refresh", "--no-warm"])["base"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        e.ok(&["new", "victim"]);
        let o = e
            .tine()
            .env("TINE_FAILPOINT", fp)
            .args(["rm", "victim", "--json"])
            .output()
            .unwrap();
        assert!(!o.status.success());
        e.ok(&["gc"]);
        assert!(e.forks().is_empty(), "{fp}");
        assert_eq!(e.store_entries(), vec![format!("bases/{base}")], "{fp}");
    }
}

#[test]
fn base_crash_matrix() {
    for fp in [
        "base.cloning",
        "base.preparing",
        "base.warming",
        "base.sealing.before_rename",
        "base.sealing.after_rename",
    ] {
        let e = setup(&[("a.txt", "a")]);
        let o = e
            .tine()
            .env("TINE_FAILPOINT", fp)
            .args(["base", "refresh", "--no-warm", "--json"])
            .output()
            .unwrap();
        assert!(!o.status.success(), "{fp}");
        e.ok(&["gc"]);
        let bases = e.ok(&["base", "ls"]);
        let bases = bases.as_array().unwrap();
        if fp == "base.sealing.after_rename" {
            // rename happened: recovery completes it
            assert_eq!(bases.len(), 1, "{fp}");
            assert_eq!(bases[0]["state"], "Ready", "{fp}");
        } else {
            assert!(bases.is_empty(), "{fp}: {bases:?}");
            assert!(
                e.store_entries().is_empty(),
                "{fp}: {:?}",
                e.store_entries()
            );
        }
        // a refresh works afterwards
        assert_eq!(
            e.ok(&["base", "refresh", "--no-warm"])["base"]["state"],
            "Ready"
        );
    }
}
