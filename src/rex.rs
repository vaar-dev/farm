//! The Rex commands farm uses.
//!
//! Commands that take a session are always given -s. Without it Rex uses the
//! session that farm itself happens to be running in.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::task::Pane;

fn rex<S: AsRef<OsStr>>(args: impl IntoIterator<Item = S>) -> Result<Vec<u8>> {
    let out = Command::new("rex").args(args).output().context("running rex")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        match err.strip_prefix("Error: ").unwrap_or(err) {
            "" => bail!("rex failed with {}", out.status),
            err => bail!("{err}"),
        }
    }
    Ok(out.stdout)
}

/// The IDs of all sessions on the Rex server.
pub fn sessions() -> Result<HashSet<String>> {
    #[derive(Deserialize)]
    struct Reply {
        sessions: Vec<Session>,
    }
    #[derive(Deserialize)]
    struct Session {
        session_id: String,
    }
    let reply: Reply = serde_json::from_slice(&rex(["ls", "--json"])?)?;
    Ok(reply.sessions.into_iter().map(|s| s.session_id).collect())
}

/// The IDs of the panes in a session.
pub fn blocks(session: &str) -> Result<HashSet<String>> {
    #[derive(Deserialize)]
    struct Reply {
        blocks: Vec<Block>,
    }
    #[derive(Deserialize)]
    struct Block {
        block_id: String,
    }
    let reply: Reply = serde_json::from_slice(&rex(["block", "ls", "-s", session, "--json"])?)?;
    Ok(reply.blocks.into_iter().map(|b| b.block_id).collect())
}

/// Whether a pane is open. Its session existing isn't enough: Rex keeps an
/// empty session while an app shows it, and the user can open tabs in it.
pub fn is_live(pane: &Pane, sessions: &HashSet<String>) -> bool {
    // An error means the session closed since it was listed.
    sessions.contains(&pane.session)
        && blocks(&pane.session).is_ok_and(|ids| ids.contains(&pane.block))
}

pub fn new_session(label: &str, cwd: &Path, command: &[&OsStr]) -> Result<Pane> {
    #[derive(Deserialize)]
    struct Reply {
        session_id: String,
        initial_windows: Vec<Window>,
    }
    #[derive(Deserialize)]
    struct Window {
        block_ids: Vec<String>,
    }
    let mut args: Vec<&OsStr> = vec!["new".as_ref(), label.as_ref(), "-c".as_ref()];
    args.extend([cwd.as_os_str(), "--json".as_ref(), "--".as_ref()]);
    args.extend(command);
    let reply: Reply = serde_json::from_slice(&rex(args)?)?;
    let block = reply.initial_windows.into_iter().flat_map(|w| w.block_ids).next();
    Ok(Pane { session: reply.session_id, block: block.context("rex created no pane")? })
}

pub fn kill(session: &str) -> Result<()> {
    rex(["kill", session]).map(drop)
}

/// The text of a pane's terminal.
pub fn capture(pane: &Pane) -> Result<String> {
    let out = rex(["capture", "-s", &pane.session, "-b", &pane.block, "--trim"])?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Asks the Rex app to display a session. It refuses unless the user has
/// turned on Remote Control.
pub fn show(pane: &Pane) -> Result<()> {
    rex(["do", "session.select", &format!("session_id={}", pane.session)]).map(drop)
}
