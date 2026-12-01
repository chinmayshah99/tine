mod common;
use common::*;
use std::time::Duration;

#[test]
fn ui_security_and_api() {
    let e = setup(&[("a.txt", "a")]);
    e.ok(&["base", "refresh", "--no-warm"]);
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("tine"))
        .args(["ui", "--port", &port.to_string()])
        .env("TINE_HOME", &e.home)
        .env("TINE_MIN_FREE_GB", "0")
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let c = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    for _ in 0..100 {
        if c.get(&base).send().is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let html = c.get(&base).send().unwrap().text().unwrap();
    let token = html
        .split("name=\"tine-token\" content=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_string();
    assert!(token.len() >= 32);

    let repos: serde_json::Value = c
        .get(format!("{base}/api/v1/repos"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    let repo = repos["data"][0]["id"].as_str().unwrap().to_string();

    // DNS rebinding: wrong Host is refused
    let r = c
        .get(format!("{base}/api/v1/repos"))
        .header("host", "evil.example:80")
        .send()
        .unwrap();
    assert_eq!(r.status(), 403);
    // CSRF: missing token / wrong origin refused
    let body = serde_json::json!({"repo": repo, "name": "ui-fork"});
    let r = c
        .post(format!("{base}/api/v1/forks"))
        .json(&body)
        .header("origin", &base)
        .send()
        .unwrap();
    assert_eq!(r.status(), 403);
    let r = c
        .post(format!("{base}/api/v1/forks"))
        .json(&body)
        .header("origin", "http://evil.example")
        .header("x-tine-token", &token)
        .send()
        .unwrap();
    assert_eq!(r.status(), 403);
    // valid
    let r = c
        .post(format!("{base}/api/v1/forks"))
        .json(&body)
        .header("origin", &base)
        .header("x-tine-token", &token)
        .send()
        .unwrap();
    assert_eq!(r.status(), 202);
    let accepted: serde_json::Value = r.json().unwrap();
    let op_id = accepted["data"]["op_id"].as_str().unwrap().to_string();
    let mut ready = false;
    for _ in 0..100 {
        let f: serde_json::Value = c
            .get(format!("{base}/api/v1/forks?repo={repo}"))
            .send()
            .unwrap()
            .json()
            .unwrap();
        if f["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "ui-fork" && f["state"] == "Ready")
        {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(ready);
    let log: serde_json::Value = c
        .get(format!("{base}/api/v1/ops/{op_id}/log"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(log["data"]["state"], "Succeeded", "{log}");
    let ev: serde_json::Value = c
        .get(format!("{base}/api/v1/events?since=0"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert!(ev["data"]["last"].as_i64().unwrap() > 0);
    let d: serde_json::Value = c
        .get(format!("{base}/api/v1/detect?repo={repo}"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(d["ok"], true);
    let r = c
        .delete(format!("{base}/api/v1/forks/{repo}/ui-fork"))
        .header("origin", &base)
        .header("x-tine-token", &token)
        .send()
        .unwrap();
    assert_eq!(r.status(), 200);
    child.kill().unwrap();
    let _ = child.wait();
}

#[test]
fn skills_install_and_mention_only_real_commands() {
    let e = setup(&[("a.txt", "a")]);
    let d = tempfile::tempdir().unwrap();
    let w = e.ok(&["skills", "install"]);
    assert_eq!(w.as_array().unwrap().len(), 5);
    assert!(e.repo.join(".claude/skills/tine-fork/SKILL.md").exists());
    // idempotent; refuses to clobber edits without --force
    assert!(e.ok(&["skills", "install"]).as_array().unwrap().is_empty());
    std::fs::write(e.repo.join(".claude/skills/tine-fork/SKILL.md"), "edited").unwrap();
    assert_eq!(e.json(&["skills", "install"])["ok"], false);
    e.ok(&["skills", "install", "--force"]);
    drop(d);

    // every `tine <sub>` in a bash block of a phase-1 skill exists in the CLI
    let help = String::from_utf8(e.tine().arg("--help").output().unwrap().stdout).unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    for entry in std::fs::read_dir(root).unwrap().flatten() {
        let s = std::fs::read_to_string(entry.path().join("SKILL.md")).unwrap();
        let phase: u32 = s
            .lines()
            .find_map(|l| l.strip_prefix("phase: "))
            .and_then(|p| p.trim().parse().ok())
            .unwrap_or(1);
        if phase > 1 {
            continue;
        }
        let mut in_bash = false;
        for line in s.lines() {
            if line.trim_start().starts_with("```bash") {
                in_bash = true;
            } else if line.trim_start().starts_with("```") {
                in_bash = false;
            } else if in_bash {
                for part in line.split("tine ").skip(1) {
                    let sub = part.split_whitespace().next().unwrap_or("");
                    let sub = sub.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
                    assert!(
                        help.contains(&format!("  {sub} ")) || help.contains(&format!("  {sub}\n")),
                        "{:?} mentions unknown `tine {sub}`",
                        entry.path()
                    );
                }
            }
        }
    }
}
