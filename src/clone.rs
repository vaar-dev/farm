//! Cloning a repository in whichever hash format its remote uses.

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// Clones a Git repository with jj. Progress and prompts go to the terminal.
pub fn clone(url: &str, dest: &Path) -> Result<()> {
    // jj doesn't detect the format, and cloning in the wrong one fails. Naming
    // it every time also keeps farm independent of jj's configured default.
    let format = remote_format(url)?;
    let status = Command::new("jj")
        .args(["git", "clone", "--object-hash", &format, "--", url])
        .arg(dest)
        .status()
        .context("running jj")?;
    if !status.success() {
        bail!("jj git clone failed: {status}");
    }
    Ok(())
}

/// The hash format of a remote, as both git and jj spell it.
fn remote_format(url: &str) -> Result<String> {
    let branches = git(&["ls-remote", "--heads", "--", url])?;
    if let Some(hash) = branches.split_whitespace().next() {
        return match hash.len() {
            40 => Ok("sha1".into()),
            64 => Ok("sha256".into()),
            n => bail!("the remote uses an unknown hash format, {n} digits long"),
        };
    }
    // Nothing shows an empty remote's format, and jj would clone it in the wrong
    // one without complaint, only to fail on push. git does negotiate it.
    let probe = tempfile::tempdir()?;
    let path = probe.path().to_str().context("the temporary directory isn't UTF-8")?;
    git(&["clone", "--quiet", "--bare", "--", url, path])?;
    let format = git(&["-C", path, "rev-parse", "--show-object-format"])?;
    Ok(format.trim().into())
}

fn git(args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit())
        .output()
        .context("running git")?;
    if !out.status.success() {
        // Name the subcommand only; a URL can hold credentials.
        bail!("git {} failed: {}", args[0], out.status);
    }
    Ok(String::from_utf8(out.stdout)?)
}
