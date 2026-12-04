//! Farm manages a list of tasks and runs each one in its own Claude session.

mod clone;
mod config;
mod farm;
mod lifecycle;
mod rex;
mod runner;
mod task;
#[cfg(test)]
mod tests;
mod tui;

use std::io::{self, Read};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use crate::farm::{Configured, Farm};
use crate::runner::Report;
use crate::task::Draft;

/// Manages tasks that each run in their own Claude session.
///
/// Without a command, farm opens the task board.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The farm directory [default: ~/.farm]
    #[arg(long, env = "FARM_HOME", value_name = "DIR")]
    home: Option<String>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Add a task
    Add {
        #[arg(required = true)]
        title: Vec<String>,
        /// A repository to clone; repeat for more
        #[arg(short, long = "repo", value_name = "REPO")]
        repos: Vec<String>,
        /// Details for Claude, or - to read them from stdin
        #[arg(
            short = 'm',
            long,
            default_value = "",
            hide_default_value = true,
            allow_hyphen_values = true
        )]
        body: String,
    },
    /// List tasks
    Ls,
    /// Start a task, or resume a stopped one
    Start { id: u32 },
    /// Close a task's session, keeping its workspace
    Stop { id: u32 },
    /// Mark a task done and close its session
    Done { id: u32 },
    /// Delete a task and its workspace
    Rm {
        id: u32,
        /// Delete it even if that loses work
        #[arg(short, long)]
        force: bool,
    },
    /// Remove done tasks that were finished a while ago, and their workspaces
    ///
    /// Tasks whose workspaces hold unpushed changes or stray files are kept.
    Clean {
        /// Remove tasks finished more than this many days ago [default: cleanup.days in config.pkl]
        #[arg(long, value_name = "N")]
        days: Option<u32>,
        /// List what would be removed without removing it
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// Remove them even if that loses work
        #[arg(short, long)]
        force: bool,
    },
    /// Manage repositories
    #[command(subcommand)]
    Repo(RepoCmd),
    #[command(name = "__run", hide = true)]
    Run { id: u32 },
    #[command(name = "__hook", hide = true)]
    Hook { id: u32, report: Report },
}

#[derive(Subcommand)]
enum RepoCmd {
    /// Register a repository
    Add { url: String, name: Option<String> },
    /// List repositories
    Ls,
    /// Unregister a repository
    Rm { name: String },
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    if let Some(Cmd::Hook { id, report }) = cli.command {
        // A failing hook would show up in the user's Claude session.
        let _ = Farm::at(cli.home.as_deref()).and_then(|f| f.hook(id, report, io::stdin()));
        return 0.into();
    }
    match run(cli) {
        Ok(()) => 0.into(),
        Err(e) => {
            eprintln!("farm: {e:#}");
            1.into()
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let farm = Farm::open(cli.home.as_deref())?;
    match cli.command {
        None => tui::run(farm),
        Some(Cmd::Add { title, repos, mut body }) => {
            if body == "-" {
                body.clear();
                io::stdin().read_to_string(&mut body)?;
            }
            let task = farm.add_task(Draft::new(&title.join(" "), &body, repos))?;
            println!("added task {}", task.id);
            Ok(())
        }
        Some(Cmd::Ls) => list(&farm),
        Some(Cmd::Start { id }) => farm.start(id),
        Some(Cmd::Stop { id }) => farm.stop(id),
        Some(Cmd::Done { id }) => farm.finish(id),
        Some(Cmd::Rm { id, force }) => farm.remove(id, force).context(if force {
            "couldn't remove it"
        } else {
            "not removed (--force overrides)"
        }),
        Some(Cmd::Clean { days, dry_run, force }) => clean(&farm, days, dry_run, force),
        Some(Cmd::Repo(RepoCmd::Add { url, name })) => {
            let repo = farm.add_repo(name.as_deref(), &url)?;
            println!("added {}", repo.name);
            Ok(())
        }
        Some(Cmd::Repo(RepoCmd::Ls)) => {
            for r in farm.repos()? {
                println!("{:<20} {}", r.name, r.url);
            }
            Ok(())
        }
        Some(Cmd::Repo(RepoCmd::Rm { name })) => farm.remove_repo(&name),
        Some(Cmd::Run { id }) => farm.run(id),
        Some(Cmd::Hook { .. }) => unreachable!("handled in main"),
    }
}

fn list(farm: &Configured) -> Result<()> {
    let snapshot = farm.snapshot()?;
    for t in &snapshot.tasks {
        let repos = match &t.repos[..] {
            [] => String::new(),
            repos => format!("  [{}]", repos.join(", ")),
        };
        println!("{:<4} {:<10} {}{repos}", t.id, t.label(), t.title);
    }
    if let Some(e) = snapshot.rex_error {
        eprintln!("farm: can't reach Rex, showing the last known status: {e}");
    }
    let stale = farm.stale(&snapshot.tasks, None).len();
    if stale > 0 {
        let days = farm.config.cleanup.days;
        let tasks = if stale == 1 { "task was" } else { "tasks were" };
        eprintln!(
            "farm: {stale} {tasks} done over {days} days ago; run farm clean to remove old tasks"
        );
    }
    Ok(())
}

fn clean(farm: &Configured, days: Option<u32>, dry_run: bool, force: bool) -> Result<()> {
    let tasks = farm.tasks()?;
    let stale = farm.stale(&tasks, days);
    if stale.is_empty() {
        let days = days.unwrap_or(farm.config.cleanup.days);
        println!("no tasks were done over {days} days ago");
        return Ok(());
    }
    if dry_run {
        for t in &stale {
            println!(
                "{:<4} done {}  {}",
                t.id,
                t.finished_at().map_or_else(String::new, task::ago),
                t.title
            );
        }
        return Ok(());
    }
    let ids: Vec<u32> = stale.iter().map(|t| t.id).collect();
    let cleaned = farm.clean(&ids, force);
    for t in stale.iter().filter(|t| cleaned.removed.contains(&t.id)) {
        println!("removed {:<4} {}", t.id, t.title);
    }
    for (id, why) in &cleaned.kept {
        eprintln!("farm: kept task {id}: {}", why.replace('\n', "\n  "));
    }
    if !cleaned.kept.is_empty() {
        anyhow::bail!("{} not removed (--force overrides)", cleaned.kept.len());
    }
    Ok(())
}
