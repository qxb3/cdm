//! Persistence: `$XDG_CONFIG_HOME/cdm/paths.json`
//! (`~/.config/cdm/paths.json` when the variable is unset or relative).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Root {
    /// Absolute, canonicalized directory.
    pub path: PathBuf,
    /// How many levels below `path` to include. 0 = just the directory itself,
    /// 1 = it plus its immediate subdirectories, and so on.
    pub depth: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    pub version: u32,
    #[serde(default)]
    pub roots: Vec<Root>,
}

impl Config {
    pub fn new() -> Self {
        Self {
            version: 1,
            roots: Vec::new(),
        }
    }

    /// Insert or replace the entry for `path`. Returns true if it was new.
    pub fn upsert(&mut self, path: &Path, depth: u32) -> bool {
        if let Some(root) = self.roots.iter_mut().find(|r| r.path == path) {
            root.depth = depth;
            false
        } else {
            self.roots.push(Root {
                path: path.to_path_buf(),
                depth,
            });
            self.roots.sort_by(|a, b| a.path.cmp(&b.path));
            true
        }
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        let before = self.roots.len();
        self.roots.retain(|r| r.path != path);
        self.roots.len() != before
    }
}

pub fn config_dir() -> Result<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let path = PathBuf::from(xdg);
        if path.is_absolute() {
            return Ok(path.join("cdm"));
        }
    }
    let home =
        std::env::var_os("HOME").context("$HOME is not set and XDG_CONFIG_HOME is not absolute")?;
    Ok(PathBuf::from(home).join(".config").join("cdm"))
}

pub fn config_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("paths.json"))
}

pub fn load() -> Result<Config> {
    let path = config_path()?;
    if !path.exists() {
        return Ok(Config::new());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("could not read {}", path.display()))?;
    let config: Config = serde_json::from_str(&text).with_context(|| {
        format!(
            "{} is not a valid cdm config; fix it or delete it",
            path.display()
        )
    })?;
    Ok(config)
}

/// Write atomically: a temp file in the same directory, then rename over.
pub fn save(config: &Config) -> Result<()> {
    let dir = config_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
    let path = dir.join("paths.json");
    let mut text = serde_json::to_string_pretty(config)?;
    text.push('\n');
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("could not write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

/// Expand a leading `~` (`~` or `~/...`). `~user` is rejected rather than guessed.
pub fn expand_tilde(input: &str) -> Result<PathBuf> {
    if input == "~" || input.starts_with("~/") {
        let home = std::env::var_os("HOME").context("$HOME is not set")?;
        let rest = input.strip_prefix('~').unwrap_or("");
        return Ok(PathBuf::from(home).join(rest.trim_start_matches('/')));
    }
    if input.starts_with('~') {
        bail!("~user expansion is not supported: {input}");
    }
    Ok(PathBuf::from(input))
}

/// Lexical normalization of `.`/`..` without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve user input to the absolute path stored for it: `~` expanded,
/// relative paths taken from the current directory, symlinks resolved when
/// the path exists. Falls back to lexical normalization so a root whose
/// directory was deleted can still be removed.
pub fn resolve(input: &str) -> Result<PathBuf> {
    let expanded = expand_tilde(input)?;
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()
            .context("could not determine the current directory")?
            .join(expanded)
    };
    Ok(std::fs::canonicalize(&absolute).unwrap_or_else(|_| normalize(&absolute)))
}

/// Resolve a path that must be an existing directory (used by `add`).
pub fn resolve_existing_dir(input: &str) -> Result<PathBuf> {
    let expanded = expand_tilde(input)?;
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()
            .context("could not determine the current directory")?
            .join(expanded)
    };
    let canonical =
        std::fs::canonicalize(&absolute).with_context(|| format!("no such directory: {input}"))?;
    if !canonical.is_dir() {
        bail!("not a directory: {input}");
    }
    Ok(canonical)
}

/// `~/Dev` instead of `/home/you/Dev`; paths outside $HOME are unchanged.
pub fn display_path(path: &Path) -> String {
    if let Ok(home) = std::env::var("HOME") {
        let home = Path::new(&home);
        if let Ok(stripped) = path.strip_prefix(home) {
            if stripped.as_os_str().is_empty() {
                return "~".to_string();
            }
            return format!("~/{}", stripped.display());
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // HOME-dependent tests must not race each other.
    static HOME_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cdm-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn upsert_replaces_depth_and_reports_new() {
        let mut config = Config::new();
        assert!(config.upsert(Path::new("/a/b"), 1));
        assert!(!config.upsert(Path::new("/a/b"), 3));
        assert_eq!(config.roots.len(), 1);
        assert_eq!(config.roots[0].depth, 3);
        assert!(config.upsert(Path::new("/a"), 0));
        // kept sorted by path
        assert_eq!(config.roots[0].path, PathBuf::from("/a"));
    }

    #[test]
    fn normalize_resolves_dotdot_lexically() {
        assert_eq!(
            normalize(Path::new("/a/b/../c/./d")),
            PathBuf::from("/a/c/d")
        );
        assert_eq!(normalize(Path::new("/a/../../b")), PathBuf::from("/b"));
    }

    #[test]
    fn tilde_display_uses_home() {
        let _guard = HOME_LOCK.lock().unwrap();
        let previous = std::env::var_os("HOME");
        std::env::set_var("HOME", "/home/someone");
        assert_eq!(display_path(Path::new("/home/someone/Dev/x")), "~/Dev/x");
        assert_eq!(display_path(Path::new("/home/someone")), "~");
        assert_eq!(display_path(Path::new("/games")), "/games");
        match previous {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
    }

    #[test]
    fn expand_tilde_and_reject_tilde_user() {
        let _guard = HOME_LOCK.lock().unwrap();
        let previous = std::env::var_os("HOME");
        std::env::set_var("HOME", "/home/someone");
        assert_eq!(
            expand_tilde("~/Dev").unwrap(),
            PathBuf::from("/home/someone/Dev")
        );
        assert_eq!(expand_tilde("~").unwrap(), PathBuf::from("/home/someone"));
        assert!(expand_tilde("~root/x").is_err());
        match previous {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
    }

    #[test]
    fn resolve_existing_dir_relative_and_errors() {
        let dir = temp_dir("resolve");
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let previous = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let resolved = resolve_existing_dir("sub").unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&sub).unwrap());
        assert!(resolve_existing_dir("missing").is_err());
        assert!(resolve_existing_dir(&dir.join("sub/../sub").to_string_lossy()).is_ok());
        std::env::set_current_dir(previous).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
