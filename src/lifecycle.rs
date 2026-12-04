//! Starting, stopping, finishing and removing tasks.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use jiff::{SignedDuration, Timestamp};

use crate::farm::{Configured, Farm};
use crate::rex;
use crate::task::{Phase, State, Task, slug};

impl Configured {
    /// Opens a Rex session that prepares the task's workspace and runs Claude
    /// in it. A task that ran before resumes its conversation.
    pub fn start(&self, id: u32) -> Result<()> {
        let exe = std::env::current_exe()?;
        let sessions = rex::sessions().context("can't reach Rex")?;
        self.update(id, |t| {
            if let Some(pane) = t.pane.as_ref().filter(|p| sessions.contains(&p.session)) {
                let open = rex::blocks(&pane.session).unwrap_or_default();
                let live = open.contains(&pane.block);
                if live && t.status.phase.is_running() {
                    bail!("task {id} already has a session");
                }
                // What's left is an empty session, or a failure waiting to be
                // read. Close it, unless the user has other panes open there.
                if open.len() == usize::from(live) {
                    let _ = rex::kill(&pane.session);
                }
            }
            for name in &t.repos {
                self.repo(name)?;
            }
            let workspace = match &t.workspace {
                Some(dir) => dir.clone(),
                None => {
                    let name = format!("{id}-{}", slug(&t.title));
                    let dir = self.workspaces()?.join(name.trim_end_matches('-'));
                    // A new task must not adopt a directory it didn't create.
                    if fs::symlink_metadata(&dir).is_ok() {
                        bail!("{} already exists", dir.display());
                    }
                    dir
                }
            };
            fs::create_dir_all(&workspace)
                .with_context(|| format!("creating {}", workspace.display()))?;
            t.workspace = Some(workspace.clone());
            // The runner reads the workspace as soon as the session starts.
            self.save(t)?;
            self.set_phase(id, Phase::Cloning(None))?;

            let id_arg = id.to_string();
            let command: [&OsStr; 5] = [
                exe.as_os_str(),
                "--home".as_ref(),
                self.home.as_os_str(),
                "__run".as_ref(),
                id_arg.as_ref(),
            ];
            match rex::new_session(&t.session_label(), &workspace, &command) {
                Ok(pane) => t.pane = Some(pane),
                Err(e) => {
                    self.set_phase(id, Phase::Failed(format!("{e:#}")))?;
                    return Err(e);
                }
            }
            t.state = State::Active;
            Ok(())
        })
    }
}

/// What [`Configured::clean`] did.
#[derive(Debug, Default)]
pub struct Cleaned {
    pub removed: Vec<u32>,
    /// Tasks left alone, with the reason.
    pub kept: Vec<(u32, String)>,
}

impl Configured {
    /// Done tasks finished more than `days` ago, or than the cleanup setting
    /// allows if that's None.
    pub fn stale<'a>(&self, tasks: &'a [Task], days: Option<u32>) -> Vec<&'a Task> {
        let days = days.unwrap_or(self.config.cleanup.days);
        let cutoff = Timestamp::now() - SignedDuration::from_hours(24 * i64::from(days));
        tasks.iter().filter(|t| t.finished_before(cutoff)).collect()
    }

    /// Removes the given tasks and their workspaces. Unless `force` is set, a
    /// task whose removal would lose work is kept.
    pub fn clean(&self, ids: &[u32], force: bool) -> Cleaned {
        let mut cleaned = Cleaned::default();
        for &id in ids {
            match self.remove(id, force) {
                Ok(()) => cleaned.removed.push(id),
                Err(e) => cleaned.kept.push((id, format!("{e:#}"))),
            }
        }
        cleaned
    }
}

impl Farm {
    /// Closes a task's session, and with it Claude. The workspace stays.
    pub fn stop(&self, id: u32) -> Result<()> {
        let task = self.task(id)?;
        let Some(pane) = task.pane else { return Ok(()) };
        if rex::sessions().context("can't reach Rex")?.contains(&pane.session) {
            rex::kill(&pane.session)?;
            self.set_phase(id, Phase::Stopped)?;
        }
        Ok(())
    }

    /// Marks a task done and closes its session. The workspace stays until the
    /// task is removed.
    pub fn finish(&self, id: u32) -> Result<()> {
        self.stop(id)?;
        self.update(id, |t| {
            t.state = State::Done;
            t.finished = Some(Timestamp::now());
            Ok(())
        })
    }

    /// Undoes [`Farm::finish`].
    pub fn reopen(&self, id: u32) -> Result<()> {
        self.update(id, |t| {
            t.state = if t.workspace.is_some() { State::Active } else { State::Todo };
            t.finished = None;
            Ok(())
        })
    }

    /// Lists what deleting a task's workspace would lose: jj changes that
    /// aren't on the remote, and files outside the clones. Anything that can't
    /// be checked is listed too. Like any jj command, this snapshots the
    /// working copy.
    pub fn unsaved(&self, task: &Task) -> Vec<String> {
        let Some(workspace) = &task.workspace else { return Vec::new() };
        let entries = match fs::read_dir(workspace) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => return vec![e.to_string()],
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    found.push(e.to_string());
                    continue;
                }
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().join(".jj").exists() {
                found.extend(unpushed(&entry.path()).into_iter().map(|l| format!("{name}: {l}")));
            } else if name != ".DS_Store" {
                found.push(format!("{name}: not a jj repository"));
            }
        }
        found.sort();
        found
    }

    /// Closes a task's session and deletes its workspace and record. Unless
    /// `force` is set, it refuses if that would lose work.
    pub fn remove(&self, id: u32, force: bool) -> Result<()> {
        let task = self.task(id)?;
        let check = || {
            let lost = if force { Vec::new() } else { self.unsaved(&task) };
            if !lost.is_empty() {
                bail!("removing task {id} would lose work:\n  {}", lost.join("\n  "));
            }
            Ok(())
        };
        check()?;
        self.stop(id)?;
        // Claude may have written more before it was stopped.
        check()?;
        if let Some(workspace) = &task.workspace {
            let base = workspace.file_name().unwrap_or_default().to_string_lossy();
            let ours = base == id.to_string() || base.starts_with(&format!("{id}-"));
            if !ours || !workspace.is_absolute() {
                bail!("refusing to delete unexpected workspace {}", workspace.display());
            }
            match fs::remove_dir_all(workspace) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("deleting {}", workspace.display()));
                }
                _ => {}
            }
        }
        let _lock = self.lock()?;
        Ok(fs::remove_dir_all(self.task_dir(id))?)
    }
}

fn unpushed(repo: &Path) -> Vec<String> {
    let out = Command::new("jj")
        .args(["log", "--no-pager", "--color=never", "--no-graph"])
        .args(["-r", r#"remote_bookmarks(remote=exact:"origin").. & ~empty()"#])
        .args([
            "-T",
            r#"change_id.short(8) ++ " " ++ if(description, description.first_line(), "(no description)") ++ "\n""#,
        ])
        .current_dir(repo)
        .output();
    let out = match out {
        Ok(out) => out,
        Err(e) => return vec![format!("couldn't check ({e})")],
    };
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return vec![format!(
            "couldn't check ({})",
            err.trim().lines().next().unwrap_or("jj failed")
        )];
    }
    let mut found: Vec<String> =
        String::from_utf8_lossy(&out.stdout).lines().map(|l| format!("unpushed {l}")).collect();
    // jj leaves oversized new files out of its snapshot and only warns.
    if err.contains("Refused to snapshot") {
        found.push("has files too large for jj to track".into());
    }
    found
}
