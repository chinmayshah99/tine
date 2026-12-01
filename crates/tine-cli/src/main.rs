mod skills;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use tine_core::TineHome;
use tine_fork::{BaseOpts, ForkError, NewOpts, RepoOpts, Tine};

#[derive(Parser)]
#[command(
    name = "tine",
    version,
    about = "Isolated, warm, copy-on-write dev environments for coding agents"
)]
struct Cli {
    /// Tine home (default $TINE_HOME or ~/.tine)
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    /// Repo to act on (path, slug or id). Default: the repo or fork containing the cwd.
    #[arg(long, short = 'r', global = true)]
    repo: Option<String>,
    /// Machine-readable output
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Manage registered repos
    Repo {
        #[command(subcommand)]
        cmd: RepoCmd,
    },
    /// Manage bases (warm, immutable checkouts forks are cloned from)
    Base {
        #[command(subcommand)]
        cmd: BaseCmd,
    },
    /// Create a fork
    New {
        name: String,
        #[arg(long)]
        base: Option<String>,
        /// Skip adapter on_fork hooks (fork is Ready/HooksSkipped)
        #[arg(long)]
        no_hooks: bool,
        #[arg(long)]
        allow_copy: bool,
    },
    /// Remove forks
    Rm {
        names: Vec<String>,
        /// Wait for the files to be deleted instead of reaping in the background
        #[arg(long)]
        wait: bool,
    },
    /// List forks
    #[command(alias = "ls")]
    Status {
        name: Option<String>,
        /// Refresh git dirty/ahead/behind
        #[arg(long)]
        git: bool,
    },
    /// Print a fork's path
    Path { name: String },
    /// Inside a fork: show which fork this is
    Whoami,
    /// Fork maintenance
    Fork {
        #[command(subcommand)]
        cmd: ForkCmd,
    },
    /// In the main repo: fetch a fork's branch tine/<name>
    Pull { name: String },
    /// Show the adapter stack detected for the repo
    Detect {
        path: Option<PathBuf>,
        /// Show the result as if these project folders were skipped (repeatable)
        #[arg(long, value_name = "DIR")]
        skip: Vec<String>,
    },
    /// Reconcile state, finish interrupted operations, delete garbage
    Gc {
        #[arg(long)]
        dry_run: bool,
    },
    /// Check state against disk; --fix applies repairs (without deleting failed items)
    Doctor {
        #[arg(long)]
        fix: bool,
    },
    /// Start the local web UI
    Ui {
        #[arg(long, default_value_t = 7777)]
        port: u16,
        #[arg(long)]
        open: bool,
    },
    /// Install agent skills into .claude/skills
    Skills {
        #[command(subcommand)]
        cmd: SkillsCmd,
    },
    #[command(hide = true, name = "_reap")]
    Reap { fork_id: String },
}

#[derive(Subcommand)]
enum RepoCmd {
    Add { path: Option<PathBuf> },
    Ls,
    Rm { repo: String },
}
#[derive(Subcommand)]
enum BaseCmd {
    /// Build (or reuse) the base for a commit
    Refresh {
        #[arg(long)]
        commit: Option<String>,
        /// Fresh clone without the working tree's build state
        #[arg(long)]
        pristine: bool,
        #[arg(long)]
        allow_copy: bool,
        /// Skip adapter warm_base steps
        #[arg(long)]
        no_warm: bool,
        /// Leave a project folder out of this base and its forks (repeatable)
        #[arg(long, value_name = "DIR")]
        skip: Vec<String>,
        /// Also remember the skipped folders in the repo's tine.toml
        #[arg(long, requires = "skip")]
        save: bool,
        /// Skip projects whose tools are missing or whose setup fails, instead of failing
        /// (failures at the repo root still fail). Default from `[base] auto_skip` in tine.toml
        #[arg(long)]
        auto_skip: bool,
    },
    Ls,
    Rm {
        id: String,
    },
}
#[derive(Subcommand)]
enum ForkCmd {
    /// Re-run scrub + on_fork hooks (Broken -> Ready)
    Repair { name: String },
    /// Run adapter health checks in a fork
    Health { name: String },
}
#[derive(Subcommand)]
enum SkillsCmd {
    Install {
        /// Install into ~/.claude/skills instead of the repo's .claude/skills
        #[arg(long)]
        user: bool,
        #[arg(long)]
        force: bool,
    },
    List,
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_env("TINE_LOG"))
        .with_writer(std::io::stderr)
        .without_time()
        .init();
    let cli = Cli::parse();
    let json = cli.json;
    if let Err(e) = run(cli) {
        let code = exit_code(&e);
        if json {
            println!(
                "{}",
                serde_json::json!({"v":1,"ok":false,"error":format!("{e:#}"),"code":code})
            );
        } else {
            eprintln!("tine: {e:#}");
        }
        std::process::exit(code);
    }
}

/// Stable exit codes (docs/exit-codes.md).
fn exit_code(e: &anyhow::Error) -> i32 {
    match e.downcast_ref::<ForkError>() {
        Some(
            ForkError::RepoNotRegistered(_) | ForkError::NotAFork(_) | ForkError::LinkedWorktree,
        ) => 3,
        Some(ForkError::NoBase | ForkError::BaseNotFound(_) | ForkError::ForkNotFound(_)) => 4,
        Some(ForkError::NameTaken(_) | ForkError::Name(_)) => 5,
        Some(ForkError::Busy { .. }) => 6,
        Some(ForkError::InsufficientSpace { .. }) => 7,
        Some(ForkError::Files(_)) => 8,
        Some(ForkError::Adapter(_) | ForkError::Preflight(_)) => 9,
        Some(ForkError::Step { .. }) => 10,
        Some(ForkError::Exec(_)) => 10,
        Some(ForkError::WrongState { .. }) => 11,
        _ => 1,
    }
}

fn out<T: serde::Serialize>(json: bool, v: &T, human: impl FnOnce()) {
    if json {
        println!("{}", serde_json::json!({"v":1,"ok":true,"data":v}));
    } else {
        human();
    }
}

fn cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn age(ms: i64) -> String {
    let s = (tine_core::now_ms() - ms).max(0) / 1000;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

fn run(cli: Cli) -> Result<()> {
    let home = cli
        .home
        .map(TineHome::new)
        .unwrap_or_else(TineHome::from_env);
    let t = Tine::new(home)?;
    let json = cli.json;
    let repo_of = |auto_add: bool| -> Result<tine_state::RepoRow> {
        if let Some(k) = &cli.repo {
            if Path::new(k).is_dir() {
                return Ok(t.repo_add(Path::new(k), &RepoOpts::default())?);
            }
            return Ok(t.repo_by_key(k)?);
        }
        match t.repo_for(&cwd()) {
            Ok(r) => Ok(r),
            Err(ForkError::RepoNotRegistered(_)) if auto_add => {
                Ok(t.repo_add(&cwd(), &RepoOpts::default())?)
            }
            Err(e) => Err(e.into()),
        }
    };

    match cli.cmd {
        Cmd::Repo { cmd } => match cmd {
            RepoCmd::Add { path } => {
                let r = t.repo_add(&path.unwrap_or_else(cwd), &RepoOpts::default())?;
                out(json, &r, || {
                    println!(
                        "registered {} ({})\n  store: {}",
                        r.slug, r.path, r.store_path
                    )
                });
            }
            RepoCmd::Ls => {
                let v = t.db()?.list_repos()?;
                out(json, &v, || {
                    for r in &v {
                        println!("{:<20} {:<8} {}", r.slug, r.state, r.path);
                    }
                });
            }
            RepoCmd::Rm { repo } => {
                t.repo_rm(&repo)?;
                out(json, &repo, || println!("removed {repo}"));
            }
        },
        Cmd::Base { cmd } => match cmd {
            BaseCmd::Refresh {
                commit,
                pristine,
                allow_copy,
                no_warm,
                skip,
                save,
                auto_skip,
            } => {
                let r = repo_of(true)?;
                if save {
                    let added = tine_adapters::config::save_skips(Path::new(&r.path), &skip)
                        .map_err(anyhow::Error::msg)?;
                    if !json && !added.is_empty() {
                        eprintln!("saved to tine.toml [adapters] ignore: {} (commit tine.toml to share it)", added.join(", "));
                    }
                }
                if !json {
                    eprintln!("building base for {} ...", r.slug);
                    for d in &skip {
                        eprintln!("  skipping {d}");
                    }
                }
                let mut skip = skip;
                let interactive = !json
                    && !auto_skip
                    && std::io::stdin().is_terminal()
                    && std::io::stderr().is_terminal();
                let o = loop {
                    let opts = BaseOpts {
                        commit: commit.clone(),
                        pristine,
                        allow_copy,
                        no_warm,
                        skip: skip.clone(),
                        auto_skip,
                        op_id: None,
                    };
                    match t.base_refresh(&r, &opts) {
                        Ok(o) => break o,
                        Err(e) if interactive => {
                            let Some(projects) = e.skippable_projects() else {
                                return Err(e.into());
                            };
                            eprintln!("tine: {e}\n");
                            match prompt_skip(&projects)? {
                                SkipAnswer::No => return Err(e.into()),
                                answer => {
                                    let dirs: Vec<String> =
                                        projects.into_iter().map(|(d, _)| d).collect();
                                    if answer == SkipAnswer::Save {
                                        let added = tine_adapters::config::save_skips(
                                            Path::new(&r.path),
                                            &dirs,
                                        )
                                        .map_err(anyhow::Error::msg)?;
                                        if !added.is_empty() {
                                            eprintln!("saved to tine.toml: {}", added.join(", "));
                                        }
                                    }
                                    skip.extend(dirs);
                                    eprintln!("retrying with {} skipped ...", skip.join(", "));
                                }
                            }
                        }
                        Err(e) => return Err(e.into()),
                    }
                };
                out(json, &o, || {
                    for n in &o.auto_skipped {
                        eprintln!("auto-skipped {} ({}): {}", n.root, n.stage, n.reason);
                    }
                    if !o.auto_skipped.is_empty() {
                        let dirs: Vec<&str> =
                            o.auto_skipped.iter().map(|n| n.root.as_str()).collect();
                        eprintln!("forks from this base skip them too; to make it permanent: tine base refresh --skip {} --save", dirs.join(" --skip "));
                    }
                    println!(
                        "base {} {} for {} ({}, {} ms)",
                        &o.base.id[..13],
                        if o.reused { "reused" } else { "ready" },
                        &o.base.commit_sha[..12],
                        o.base.driver.as_deref().unwrap_or("?"),
                        o.millis
                    )
                });
            }
            BaseCmd::Ls => {
                let r = if cli.repo.is_some() {
                    Some(repo_of(false)?)
                } else {
                    repo_of(false).ok()
                };
                let v = t.db()?.list_bases(r.as_ref().map(|r| r.id.as_str()))?;
                out(json, &v, || {
                    println!(
                        "{:<14} {:<9} {:<13} {:<6} {:>5}  AGE",
                        "BASE", "STATE", "COMMIT", "DRIVER", "FORKS"
                    );
                    let db = t.db().expect("db");
                    for b in &v {
                        println!(
                            "{:<14} {:<9} {:<13} {:<6} {:>5}  {}",
                            &b.id[..13],
                            b.state,
                            &b.commit_sha[..12],
                            b.driver.as_deref().unwrap_or("-"),
                            db.fork_count(&b.id).unwrap_or(0),
                            age(b.created_at)
                        );
                    }
                });
            }
            BaseCmd::Rm { id } => {
                t.base_rm(&id)?;
                out(json, &id, || println!("removed base {id}"));
            }
        },
        Cmd::New {
            name,
            base,
            no_hooks,
            allow_copy,
        } => {
            let r = repo_of(true)?;
            let o = t.fork_new(
                &r,
                &name,
                &NewOpts {
                    base,
                    no_hooks,
                    allow_copy,
                    op_id: None,
                },
            )?;
            out(json, &o, || {
                println!("{}", o.fork.path);
                eprintln!(
                    "fork {} {}/{} via {} in {} ms (clone {} · git {} · scrub {} · hooks {})",
                    o.fork.name,
                    o.fork.state,
                    o.fork.detail,
                    o.fork.driver,
                    o.timings.total_ms,
                    o.timings.clone_ms,
                    o.timings.git_ms,
                    o.timings.scrub_ms,
                    o.timings.hooks_ms
                );
            });
        }
        Cmd::Rm { names, wait } => {
            let r = repo_of(false)?;
            let mut ids = vec![];
            for n in &names {
                ids.push(t.fork_rm(&r, n).with_context(|| format!("removing {n}"))?);
            }
            for id in &ids {
                if wait {
                    t.reap(id)?;
                } else {
                    spawn_reaper(id, t.home.root())?;
                }
            }
            out(json, &names, || {
                for n in &names {
                    println!("removed {n}");
                }
            });
        }
        Cmd::Status { name, git } => {
            let r = if cli.repo.is_some() {
                Some(repo_of(false)?)
            } else {
                repo_of(false).ok()
            };
            let mut v = t.fork_list(r.as_ref(), git)?;
            if let Some(n) = &name {
                v.retain(|f| &f.name == n);
            }
            out(json, &v, || {
                println!(
                    "{:<20} {:<9} {:<13} {:<6} {:<12} {:>5}  PATH",
                    "NAME", "STATE", "DETAIL", "DRIVER", "GIT", "AGE"
                );
                for f in &v {
                    let git = match (f.git_dirty, f.ahead) {
                        (Some(d), Some(a)) => format!(
                            "{}{}",
                            if d { "dirty " } else { "" },
                            if a > 0 {
                                format!("+{a}")
                            } else {
                                "clean".into()
                            }
                        ),
                        _ => "-".into(),
                    };
                    println!(
                        "{:<20} {:<9} {:<13} {:<6} {:<12} {:>5}  {}",
                        f.name,
                        f.state,
                        f.detail,
                        f.driver,
                        git,
                        age(f.created_at),
                        f.path
                    );
                }
            });
        }
        Cmd::Path { name } => {
            let r = repo_of(false)?;
            let f = t.fork_get(&r, &name)?;
            out(json, &f.path, || println!("{}", f.path));
        }
        Cmd::Whoami => {
            let i = t.whoami(&cwd())?;
            out(json, &i, || {
                println!(
                    "fork {} on branch {} (repo {}, base {})\n{}",
                    i.name,
                    i.branch,
                    i.repo_path,
                    &i.base_id[..13.min(i.base_id.len())],
                    i.path.display()
                )
            });
        }
        Cmd::Fork {
            cmd: ForkCmd::Health { name },
        } => {
            let r = repo_of(false)?;
            let v = t.fork_health(&r, &name)?;
            out(json, &v, || {
                println!("healthy ({} checks: {})", v.len(), v.join(", "))
            });
        }
        Cmd::Fork {
            cmd: ForkCmd::Repair { name },
        } => {
            let r = repo_of(false)?;
            let f = t.fork_repair(&r, &name)?;
            out(json, &f, || println!("{} {}/{}", f.name, f.state, f.detail));
        }
        Cmd::Pull { name } => {
            let r = repo_of(false)?;
            let b = t.pull(&r, &name)?;
            out(json, &b, || println!("fetched {b} into {}", r.path));
        }
        Cmd::Detect { path, skip } => {
            let p = path.unwrap_or_else(cwd);
            let s = tine_adapters::resolve_skipping(&p, &skip)?;
            out(json, &s, || {
                println!(
                    "{:<14} {:<15} {:<16} {:<10} CAPABILITIES / EVIDENCE",
                    "ADAPTER", "LAYER", "ROOT", "CONF"
                );
                for f in &s.facets {
                    println!(
                        "{:<14} {:<15} {:<16} {:<10} {} / {}",
                        f.id,
                        format!("{:?}", f.layer),
                        f.root,
                        format!("{:?}", f.detection.confidence),
                        f.capabilities.join(","),
                        f.detection.evidence.join(",")
                    );
                }
                for w in &s.warnings {
                    println!("warning: {w}");
                }
                for (p, why) in &s.skipped {
                    println!("skipped {p}: {why}");
                }
                for p in s.preflight(
                    &p,
                    &t.home.shared(),
                    tine_adapters::resolve::Phase::WarmBase,
                ) {
                    println!(
                        "problem: {} ({} at '{}')\n  fix: {}",
                        p.message, p.facet, p.root, p.fix
                    );
                }
                println!("recipe {}", s.recipe_hash);
            });
        }
        Cmd::Gc { dry_run } => {
            let rep = t.gc(dry_run)?;
            report(json, &rep);
        }
        Cmd::Doctor { fix } => {
            let rep = t.doctor(fix)?;
            report(json, &rep);
        }
        Cmd::Ui { port, open } => {
            let addr = tine_ui::bind(port)?;
            let url = format!("http://127.0.0.1:{}/", addr.local_addr()?.port());
            eprintln!("tine ui on {url}  (Ctrl-C to stop)");
            if open {
                let _ = std::process::Command::new("open").arg(&url).status();
            }
            tine_ui::serve(t, addr)?;
        }
        Cmd::Skills { cmd } => match cmd {
            SkillsCmd::Install { user, force } => {
                let dest = if user {
                    PathBuf::from(std::env::var("HOME")?).join(".claude/skills")
                } else {
                    let r = repo_of(false)
                        .map(|r| PathBuf::from(r.path))
                        .unwrap_or_else(|_| cwd());
                    r.join(".claude/skills")
                };
                let written = skills::install(&dest, force)?;
                out(json, &written, || {
                    for w in &written {
                        println!("{w}");
                    }
                });
            }
            SkillsCmd::List => {
                let v: Vec<&str> = skills::SKILLS.iter().map(|s| s.0).collect();
                out(json, &v, || v.iter().for_each(|s| println!("{s}")));
            }
        },
        Cmd::Reap { fork_id } => t.reap(&fork_id)?,
    }
    Ok(())
}

#[derive(PartialEq)]
enum SkipAnswer {
    No,
    Yes,
    Save,
}

/// Ask whether to skip the projects that blocked the base. Default is No.
fn prompt_skip(projects: &[(String, String)]) -> Result<SkipAnswer> {
    use std::io::Write;
    eprintln!("These projects blocked the base:");
    for (d, why) in projects {
        eprintln!("  {d}  ({why})");
    }
    eprint!("Skip them? [y]es for this base / [s]kip and save to tine.toml / [N]o: ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(match line.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => SkipAnswer::Yes,
        "s" | "save" => SkipAnswer::Save,
        _ => SkipAnswer::No,
    })
}

fn report(json: bool, rep: &tine_fork::GcReport) {
    out(json, rep, || {
        if rep.fixed.is_empty() && rep.in_progress.is_empty() {
            println!("all clean");
        }
        for i in &rep.fixed {
            println!(
                "{}{:<6} {:<40} {:<28} -> {}",
                if rep.dry_run { "[dry] " } else { "" },
                i.entity,
                i.id,
                i.found,
                i.action
            );
        }
        for i in &rep.in_progress {
            println!(
                "busy   {:<6} {:<40} {:<28} {}",
                i.entity, i.id, i.found, i.action
            );
        }
        if rep.removed_forks + rep.removed_bases > 0 {
            println!(
                "removed {} forks, {} bases",
                rep.removed_forks, rep.removed_bases
            );
        }
    });
}

/// Detached `tine _reap` so `rm` returns immediately.
fn spawn_reaper(fork_id: &str, home: &Path) -> Result<()> {
    let exe = std::env::current_exe()?;
    std::process::Command::new(exe)
        .args(["--home", &home.to_string_lossy(), "_reap", fork_id])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}
