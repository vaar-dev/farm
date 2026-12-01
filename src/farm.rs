//! The farm home directory: configuration, repositories, and locked file access.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const DEFAULT_CONFIG: &str = r#"# Where task workspaces are created, one directory per task.
# Defaults to "workspaces" inside the farm home (~/.farm/workspaces).
# workspaces_dir = "~/.farm/workspaces"

# The Claude Code executable, and extra arguments for every session.
# claude_bin = "claude"
# claude_args = ["--permission-mode", "auto"]
"#;

/// The user-edited config.toml.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    workspaces_dir: Option<String>,
    claude_bin: Option<String>,
    #[serde(default)]
    claude_args: Vec<String>,
}

/// A repository tasks can ask for. Its name is also its directory in a workspace.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    pub url: String,
}

/// A handle on one farm home directory.
#[derive(Clone, Debug)]
pub struct Farm {
    pub home: PathBuf,
    pub workspaces: PathBuf,
    pub claude_bin: String,
    pub claude_args: Vec<String>,
}

impl Farm {
    /// Opens the farm at `home`, or ~/.farm, creating it on first use.
    pub fn open(home: Option<&str>) -> Result<Farm> {
        let home = expand(home.filter(|h| !h.is_empty()).unwrap_or("~/.farm"))?;
        fs::create_dir_all(home.join("tasks"))
            .with_context(|| format!("creating {}", home.display()))?;
        let path = home.join("config.toml");
        if !path.exists() {
            fs::write(&path, DEFAULT_CONFIG)?;
        }
        let text = fs::read_to_string(&path).with_context(|| path.display().to_string())?;
        let config: ConfigFile =
            toml::from_str(&text).with_context(|| path.display().to_string())?;
        Ok(Farm {
            workspaces: match &config.workspaces_dir {
                Some(dir) => expand(dir)?,
                None => home.join("workspaces"),
            },
            claude_bin: config.claude_bin.unwrap_or_else(|| "claude".into()),
            claude_args: config.claude_args,
            home,
        })
    }

    fn repos_path(&self) -> PathBuf {
        self.home.join("repos.json")
    }

    /// The registered repositories, sorted by name.
    pub fn repos(&self) -> Result<Vec<Repo>> {
        Ok(read_json(&self.repos_path())?.unwrap_or_default())
    }

    pub fn repo(&self, name: &str) -> Result<Repo> {
        self.repos()?
            .into_iter()
            .find(|r| r.name == name)
            .with_context(|| format!("no repository named {name:?}"))
    }

    /// Registers a repository. Without a name, it's taken from the URL.
    pub fn add_repo(&self, name: Option<&str>, url: &str) -> Result<Repo> {
        let mut url = url.trim().to_string();
        if url.is_empty() {
            bail!("a repository needs a URL");
        }
        if url.starts_with('-') {
            bail!("{url:?} isn't a repository URL");
        }
        // Clones run in the workspace, so a local path must not stay relative.
        if url.starts_with("~/") || url.starts_with('.') {
            url = expand(&url)?.to_string_lossy().into_owned();
        }
        let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => name,
            None => {
                let base = url.trim_end_matches('/');
                let base = base.strip_suffix(".git").unwrap_or(base);
                base.rsplit(['/', ':']).next().unwrap_or(base)
            }
        };
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        if !name.starts_with(word) || !name.chars().all(|c| word(c) || c == '.' || c == '-') {
            bail!("{name:?} can't be used as a repository name");
        }
        let repo = Repo { name: name.into(), url: url.clone() };
        let _lock = self.lock()?;
        let mut repos = self.repos()?;
        if let Some(have) = repos.iter().find(|r| r.name.eq_ignore_ascii_case(name)) {
            bail!("a repository named {:?} already exists", have.name);
        }
        repos.push(repo.clone());
        repos.sort_by(|a, b| a.name.cmp(&b.name));
        write_json(&self.repos_path(), &repos)?;
        Ok(repo)
    }

    /// Unregisters a repository. Workspaces keep their clones.
    pub fn remove_repo(&self, name: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut repos = self.repos()?;
        let before = repos.len();
        repos.retain(|r| r.name != name);
        if repos.len() == before {
            bail!("no repository named {name:?}");
        }
        write_json(&self.repos_path(), &repos)
    }

    /// Serializes writers across farm processes until the result is dropped.
    pub fn lock(&self) -> Result<File> {
        lock(&self.home.join(".lock"))
    }
}

pub fn lock(path: &Path) -> Result<File> {
    let file = File::options().create(true).truncate(false).write(true).open(path)?;
    file.lock()?;
    Ok(file)
}

fn expand(path: &str) -> Result<PathBuf> {
    let path = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => std::env::home_dir()
            .context("can't find your home directory")?
            .join(rest.trim_start_matches('/')),
        _ => PathBuf::from(path),
    };
    Ok(std::path::absolute(path)?)
}

/// Reads a JSON file, or None if it doesn't exist.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(b) => Ok(Some(serde_json::from_slice(&b).with_context(|| path.display().to_string())?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

/// Replaces a JSON file atomically, so readers never see half of one.
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("path has no parent")?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut tmp, value)?;
    tmp.write_all(b"\n")?;
    tmp.persist(path)?;
    Ok(())
}
