//! The program inside a task's Rex session, and the hooks Claude calls from it.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::farm::{Farm, write_json};
use crate::task::{Phase, Task};

/// What a hook reports.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Report {
    Working,
    Blocked,
    Idle,
}

impl Farm {
    /// Clones whatever is missing, then runs Claude until it exits.
    pub fn run(&self, id: u32) -> Result<()> {
        let task = self.task(id)?;
        // Ctrl-C belongs to the child. A handler, unlike ignoring the signal,
        // isn't inherited.
        for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGQUIT] {
            signal_hook::flag::register(signal, Arc::new(AtomicBool::new(false)))?;
        }
        if let Err(e) = self.prepare_and_run(&task) {
            let reason = format!("{e:#}");
            self.set_phase(id, Phase::Failed(reason.clone()))?;
            println!("\nfarm: {reason}\n");
            println!("Press Return to close this session. Start the task again to retry.");
            io::stdin().read_line(&mut String::new())?;
            return Err(e);
        }
        self.set_phase(id, Phase::Stopped)
    }

    fn prepare_and_run(&self, task: &Task) -> Result<()> {
        let workspace = task.workspace.as_deref().context("the task has no workspace")?;
        println!("farm: preparing task {} in {}", task.id, workspace.display());
        for name in &task.repos {
            self.clone_repo(task, workspace, name)?;
        }
        let settings = self.task_dir(task.id).join("claude-settings.json");
        write_json(&settings, &self.claude_settings(task.id)?)?;
        self.set_phase(task.id, Phase::Starting)?;

        let mut claude = Command::new(&self.claude_bin);
        claude
            .args(&self.claude_args)
            .arg("--settings")
            .arg(&settings)
            .arg(format!("--name={}", task.title))
            .current_dir(claude_dir(task, workspace));
        match &task.status.claude_session {
            Some(session) => claude.args(["--resume", session]),
            None => {
                let session = uuid::Uuid::new_v4().to_string();
                claude.args(["--session-id", &session, "--", &prompt(task)])
            }
        };
        let started = Instant::now();
        let status = claude.status().with_context(|| format!("running {}", self.claude_bin))?;
        // After a while it ran, and how it was ended doesn't matter.
        if !status.success() && started.elapsed() < Duration::from_secs(10) {
            bail!("{} failed: {status}", self.claude_bin);
        }
        Ok(())
    }

    /// Makes one repository available in the workspace. A marker records
    /// finished clones, so an interrupted one is redone and a finished one kept.
    fn clone_repo(&self, task: &Task, workspace: &Path, name: &str) -> Result<()> {
        let marker = self.task_dir(task.id).join(format!("cloned-{name}"));
        if marker.exists() {
            return Ok(());
        }
        let repo = self.repo(name)?;
        let dest = workspace.join(name);
        if fs::symlink_metadata(&dest).is_ok() {
            // Until Claude has run, only an interrupted clone can have put it there.
            if task.status.claude_session.is_some() {
                bail!("{} already exists, so {name} can't be cloned there", dest.display());
            }
            fs::remove_dir_all(&dest)?;
        }
        self.set_phase(task.id, Phase::Cloning(Some(name.into())))?;
        println!("farm: cloning {name} from {}", repo.url);
        let status = Command::new("jj")
            .args(["git", "clone", "--", &repo.url])
            .arg(&dest)
            .current_dir(workspace)
            .status()
            .context("running jj")?;
        if !status.success() {
            bail!("cloning {name} failed: {status}");
        }
        Ok(fs::write(marker, "")?)
    }

    /// Hooks that report Claude's progress. They add to the user's settings
    /// rather than replacing them.
    fn claude_settings(&self, id: u32) -> Result<Value> {
        let exe = std::env::current_exe()?;
        let on = |matcher: &str, report: Report| {
            let report = report.to_possible_value().expect("no skipped variants");
            let command = format!(
                "{} --home {} __hook {id} {}",
                shell_quote(&exe.to_string_lossy()),
                shell_quote(&self.home.to_string_lossy()),
                report.get_name(),
            );
            let mut entry =
                json!({"hooks": [{"type": "command", "command": command, "timeout": 5}]});
            if !matcher.is_empty() {
                entry["matcher"] = matcher.into();
            }
            entry
        };
        Ok(json!({"hooks": {
            // A resumed conversation waits for the user. A new one is given a prompt.
            "SessionStart": [on("resume", Report::Idle)],
            "UserPromptSubmit": [on("", Report::Working)],
            "PreToolUse": [on("AskUserQuestion|ExitPlanMode", Report::Blocked)],
            "PostToolUse": [on("", Report::Working)],
            "Notification": [
                on("permission_prompt|elicitation_dialog", Report::Blocked),
                // Interrupting a turn doesn't fire Stop.
                on("idle_prompt", Report::Idle),
            ],
            "Stop": [on("", Report::Idle)],
        }}))
    }

    /// Records what Claude reported. Prints nothing, because Claude would read it.
    pub fn hook(&self, id: u32, report: Report, input: impl Read) -> Result<()> {
        #[derive(Deserialize)]
        struct Event {
            session_id: Option<String>,
            hook_event_name: Option<String>,
        }
        let event: Event = serde_json::from_reader(input)?;
        self.update_status(id, |s| {
            s.phase = match report {
                Report::Working => Phase::Working,
                Report::Blocked => Phase::Blocked,
                Report::Idle => Phase::Idle,
            };
            // A conversation can be resumed once it has had a prompt. /clear
            // changes the ID, so keep the latest.
            if event.hook_event_name.as_deref() == Some("UserPromptSubmit") {
                s.claude_session = event.session_id.or(s.claude_session.take());
            }
        })
    }
}

/// The repository when there's only one, so that Claude loads its CLAUDE.md and
/// settings, and otherwise the workspace holding all of them.
fn claude_dir(task: &Task, workspace: &Path) -> PathBuf {
    match &task.repos[..] {
        [only] => workspace.join(only),
        _ => workspace.into(),
    }
}

/// What Claude is told when a task first starts. It never begins with the
/// task's own text, which could otherwise read as a slash command.
fn prompt(task: &Task) -> String {
    let mut out = format!("Task: {}\n", task.title);
    if !task.body.is_empty() {
        out += &format!("\n{}\n", task.body);
    }
    out += "\n";
    out += &match &task.repos[..] {
        [] => "You are in an empty workspace created for this task.\n".into(),
        [_] => "You are in a fresh clone made for this task. It is a Jujutsu repository, so use jj for version control.\n".into(),
        many => format!(
            "You are in a workspace created for this task. These directories are fresh clones: {}. They are Jujutsu repositories, so use jj for version control.\n",
            many.join(", ")
        ),
    };
    out
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}
