//! The user's config.pkl, and the schema it amends.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

const SCHEMA: &str = include_str!("FarmConfig.pkl");

const DEFAULT: &str = r#"amends "FarmConfig.pkl"

// Uncomment to change a setting. FarmConfig.pkl describes them all.

// workspaces {
//   dir = "~/.farm/workspaces"
// }

// claude {
//   args { "--permission-mode"; "auto" }
// }

// cleanup {
//   days = 14
// }
"#;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub workspaces: Workspaces,
    pub claude: Claude,
    pub cleanup: Cleanup,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspaces {
    pub dir: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Claude {
    pub bin: String,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cleanup {
    pub days: u32,
}

impl Config {
    /// Loads config.pkl from the farm home, creating it on first use.
    pub fn load(home: &Path) -> Result<Config> {
        write_schema(&home.join("FarmConfig.pkl"))?;
        let path = home.join("config.pkl");
        if !path.exists() {
            fs::write(&path, DEFAULT).with_context(|| format!("writing {}", path.display()))?;
        }
        let json = pklr::eval_to_json(&path).map_err(|e| explain(&path, e))?;
        // A file that doesn't amend the schema gets this far unchecked.
        let config: Config = serde_json::from_value(json).map_err(|e| {
            anyhow!("{}: {e} (does it start with amends \"FarmConfig.pkl\"?)", path.display())
        })?;
        config.check().with_context(|| path.display().to_string())?;
        Ok(config)
    }

    /// Repeats the schema's constraints, which pklr doesn't always apply.
    fn check(&self) -> Result<()> {
        if let Some(dir) = &self.workspaces.dir
            && !dir.starts_with('/')
            && !dir.starts_with("~/")
        {
            bail!("workspaces.dir must start with / or ~/, and is {dir:?}");
        }
        if self.claude.bin.trim().is_empty() {
            bail!("claude.bin is blank");
        }
        if self.cleanup.days == 0 {
            bail!("cleanup.days must be at least 1");
        }
        Ok(())
    }
}

/// Puts the schema where config.pkl, editors and the pkl command can find it.
fn write_schema(path: &PathBuf) -> Result<()> {
    if fs::read_to_string(path).is_ok_and(|have| have == SCHEMA) {
        return Ok(());
    }
    crate::farm::write_atomically(path, SCHEMA.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

/// Says where an error is, as far as pklr knows.
fn explain(path: &Path, error: pklr::Error) -> anyhow::Error {
    match &error {
        pklr::Error::Lex { source_name, offset, message }
        | pklr::Error::Parse { source_name, offset, message } => match fs::read(source_name) {
            Ok(source) => {
                let before = &source[..(*offset).min(source.len())];
                let line = 1 + before.iter().filter(|&&b| b == b'\n').count();
                anyhow!("{source_name}:{line}: {message}")
            }
            Err(_) => anyhow!("{source_name}: {message}"),
        },
        pklr::Error::Eval(message) => anyhow!("{}: {message}", path.display()),
        _ => anyhow!("{}: {error}", path.display()),
    }
}
