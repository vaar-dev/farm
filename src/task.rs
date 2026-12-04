//! Tasks and their status on disk.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::farm::{self, Farm, read_json, write_json};
use crate::rex;

/// Where the user has put a task. [`Phase`] is what its session is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Todo,
    Active,
    Done,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", content = "detail")]
pub enum Phase {
    /// Never started.
    #[default]
    #[serde(rename = "")]
    None,
    /// Setting up, with the repository being cloned once there is one.
    #[serde(rename = "cloning")]
    Cloning(Option<String>),
    /// Claude was launched and hasn't accepted a prompt yet.
    #[serde(rename = "starting")]
    Starting,
    #[serde(rename = "working")]
    Working,
    /// Claude is waiting on a permission prompt or question.
    #[serde(rename = "needs you")]
    Blocked,
    /// Claude finished its turn.
    #[serde(rename = "your turn")]
    Idle,
    #[serde(rename = "stopped")]
    Stopped,
    #[serde(rename = "failed")]
    Failed(String),
}

impl Phase {
    pub fn label(&self) -> &'static str {
        match self {
            Phase::None => "",
            Phase::Cloning(_) => "cloning",
            Phase::Starting => "starting",
            Phase::Working => "working",
            Phase::Blocked => "needs you",
            Phase::Idle => "your turn",
            Phase::Stopped => "stopped",
            Phase::Failed(_) => "failed",
        }
    }

    /// Whether this phase means something is running in the task's pane.
    pub fn is_running(&self) -> bool {
        match self {
            Phase::None | Phase::Stopped | Phase::Failed(_) => false,
            Phase::Cloning(_) | Phase::Starting | Phase::Working | Phase::Blocked | Phase::Idle => {
                true
            }
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Status {
    #[serde(flatten)]
    pub phase: Phase,
    /// The conversation to resume, once Claude has accepted a prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_session: Option<String>,
    #[serde(default)]
    pub updated: Timestamp,
}

/// The pane a task runs in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane {
    #[serde(rename = "rex_session")]
    pub session: String,
    #[serde(rename = "rex_block")]
    pub block: String,
}

/// A task. Its file is written only by the CLI and TUI. Processes inside the
/// session write the status file instead, so neither overwrites the other.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Task {
    pub id: u32,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub repos: Vec<String>,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
    #[serde(flatten)]
    pub pane: Option<Pane>,
    pub created: Timestamp,
    /// When the task was last marked done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<Timestamp>,

    #[serde(skip)]
    pub status: Status,
    /// Whether the task's pane is open in Rex. Filled in by [`Farm::snapshot`].
    #[serde(skip)]
    pub live: bool,
}

impl Task {
    /// The short summary shown in lists.
    pub fn label(&self) -> &'static str {
        match (self.state, &self.status.phase) {
            (State::Done, _) => "done",
            (State::Todo, Phase::Failed(_)) => "failed",
            (State::Todo, _) | (State::Active, Phase::None) => "todo",
            (State::Active, phase) => phase.label(),
        }
    }

    /// When a done task was finished. Tasks marked done before farm recorded
    /// that use their last activity instead.
    pub fn finished_at(&self) -> Option<Timestamp> {
        (self.state == State::Done)
            .then(|| self.finished.unwrap_or(self.created.max(self.status.updated)))
    }

    /// Whether this is a done task that was finished before `cutoff`.
    pub fn finished_before(&self, cutoff: Timestamp) -> bool {
        self.finished_at().is_some_and(|at| at < cutoff)
    }

    /// The name of the task's session in Rex.
    pub fn session_label(&self) -> String {
        format!("farm {}: {}", self.id, self.title)
    }
}

/// What the user fills in.
#[derive(Clone, Debug, Default)]
pub struct Draft {
    pub title: String,
    pub body: String,
    pub repos: Vec<String>,
}

impl Draft {
    pub fn new(title: &str, body: &str, repos: Vec<String>) -> Draft {
        Draft { title: title.trim().into(), body: body.trim().into(), repos }
    }

    fn check(&self, farm: &Farm) -> Result<()> {
        if self.title.is_empty() {
            bail!("a task needs a title");
        }
        if self.title.contains(['\n', '\r']) {
            bail!("a title must be one line");
        }
        self.repos.iter().try_for_each(|r| farm.repo(r).map(drop))
    }
}

pub struct Snapshot {
    pub tasks: Vec<Task>,
    /// Set if Rex couldn't be reached, which leaves the last known phases.
    pub rex_error: Option<String>,
}

impl Farm {
    pub fn task_dir(&self, id: u32) -> PathBuf {
        self.home.join("tasks").join(id.to_string())
    }

    fn task_path(&self, id: u32) -> PathBuf {
        self.task_dir(id).join("task.json")
    }

    fn status_path(&self, id: u32) -> PathBuf {
        self.task_dir(id).join("status.json")
    }

    fn find(&self, id: u32) -> Result<Option<Task>> {
        let Some(mut task) = read_json::<Task>(&self.task_path(id))? else {
            return Ok(None);
        };
        task.status = read_json(&self.status_path(id))?.unwrap_or_default();
        Ok(Some(task))
    }

    pub fn task(&self, id: u32) -> Result<Task> {
        self.find(id)?.with_context(|| format!("no task {id}"))
    }

    fn task_ids(&self) -> Result<Vec<u32>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(self.home.join("tasks"))? {
            if let Some(Ok(id)) = entry?.file_name().to_str().map(str::parse) {
                ids.push(id);
            }
        }
        ids.sort();
        Ok(ids)
    }

    pub fn tasks(&self) -> Result<Vec<Task>> {
        // A directory without a task in it is being created or removed.
        self.task_ids()?.into_iter().filter_map(|id| self.find(id).transpose()).collect()
    }

    pub fn add_task(&self, draft: Draft) -> Result<Task> {
        draft.check(self)?;
        let _lock = self.lock()?;
        // next.json keeps IDs from being reused after the newest is removed.
        let next_path = self.home.join("next.json");
        let next: u32 = read_json(&next_path)?.unwrap_or(1);
        let id = self.task_ids()?.last().map_or(next, |last| next.max(last + 1));
        let task = Task {
            id,
            title: draft.title,
            body: draft.body,
            repos: draft.repos,
            state: State::Todo,
            workspace: None,
            pane: None,
            created: Timestamp::now(),
            finished: None,
            status: Status::default(),
            live: false,
        };
        fs::create_dir(self.task_dir(id))?;
        write_json(&next_path, &(id + 1))?;
        self.save(&task)?;
        Ok(task)
    }

    /// Saves a task. The caller holds the lock.
    pub fn save(&self, task: &Task) -> Result<()> {
        write_json(&self.task_path(task.id), task)
    }

    /// Rereads a task under the lock, applies `change`, and saves it.
    pub fn update(&self, id: u32, change: impl FnOnce(&mut Task) -> Result<()>) -> Result<()> {
        let _lock = self.lock()?;
        let mut task = self.task(id)?;
        change(&mut task)?;
        self.save(&task)
    }

    pub fn edit_task(&self, id: u32, draft: Draft) -> Result<()> {
        draft.check(self)?;
        self.update(id, |t| {
            (t.title, t.body, t.repos) = (draft.title, draft.body, draft.repos);
            Ok(())
        })
    }

    /// Changes a task's status. Hooks can fire in parallel, so this locks it.
    pub fn update_status(&self, id: u32, change: impl FnOnce(&mut Status)) -> Result<()> {
        // A late hook must not write into a removed task.
        if !self.task_path(id).exists() {
            bail!("no task {id}");
        }
        let _lock = farm::lock(&self.task_dir(id).join(".lock"))?;
        let mut status: Status = read_json(&self.status_path(id))?.unwrap_or_default();
        change(&mut status);
        status.updated = Timestamp::now();
        write_json(&self.status_path(id), &status)
    }

    pub fn set_phase(&self, id: u32, phase: Phase) -> Result<()> {
        self.update_status(id, |s| s.phase = phase)
    }

    /// All tasks with what their sessions are doing.
    pub fn snapshot(&self) -> Result<Snapshot> {
        let mut tasks = self.tasks()?;
        let sessions: HashSet<String> = match rex::sessions() {
            Ok(sessions) => sessions,
            Err(e) => return Ok(Snapshot { tasks, rex_error: Some(format!("{e:#}")) }),
        };
        for task in &mut tasks {
            task.live = task.pane.as_ref().is_some_and(|p| rex::is_live(p, &sessions));
            if task.status.phase.is_running() && !task.live {
                task.status.phase = Phase::Stopped;
            }
        }
        Ok(Snapshot { tasks, rex_error: None })
    }
}

/// A directory name made from a title.
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    out.trim_end_matches('-').into()
}

/// How long ago `at` was, in the largest whole unit: "3 days ago".
pub fn ago(at: Timestamp) -> String {
    let secs = Timestamp::now().duration_since(at).as_secs().max(0);
    let (n, unit) = match secs {
        0..60 => return "just now".into(),
        60..3600 => (secs / 60, "minute"),
        3600..86400 => (secs / 3600, "hour"),
        _ => (secs / 86400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}
