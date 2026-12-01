//! Agent skills shipped inside the binary.

use anyhow::{bail, Result};
use std::path::Path;

pub const SKILLS: &[(&str, &str)] = &[
    (
        "tine-fork",
        include_str!("../../../skills/tine-fork/SKILL.md"),
    ),
    (
        "tine-whoami",
        include_str!("../../../skills/tine-whoami/SKILL.md"),
    ),
    (
        "tine-recover",
        include_str!("../../../skills/tine-recover/SKILL.md"),
    ),
    (
        "tine-status",
        include_str!("../../../skills/tine-status/SKILL.md"),
    ),
    (
        "tine-handoff",
        include_str!("../../../skills/tine-handoff/SKILL.md"),
    ),
];

/// Write each skill to `<dest>/<name>/SKILL.md`. Refuses to overwrite a modified file unless `force`.
pub fn install(dest: &Path, force: bool) -> Result<Vec<String>> {
    let mut written = vec![];
    for (name, body) in SKILLS {
        let p = dest.join(name).join("SKILL.md");
        if let Ok(cur) = std::fs::read_to_string(&p) {
            if cur == *body {
                continue;
            }
            if !force {
                bail!("{} was modified; pass --force to overwrite", p.display());
            }
        }
        std::fs::create_dir_all(p.parent().expect("has parent"))?;
        std::fs::write(&p, body)?;
        written.push(p.display().to_string());
    }
    Ok(written)
}
