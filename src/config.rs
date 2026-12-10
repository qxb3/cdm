//! Persistence under `$XDG_CONFIG_HOME/cdm/` (i.e. `~/.config/cdm/` when
//! the variable is unset or relative): `paths.json` (roots),
//! `stats.json` (per-directory usage counts), and `config.yaml`
//! (UI preferences).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().context("config path has no parent")?;
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("could not write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

pub fn save(config: &Config) -> Result<()> {
    let mut text = serde_json::to_string_pretty(config)?;
    text.push('\n');
    write_atomic(&config_dir()?.join("paths.json"), &text)
}

/// Per-directory usage: how often a directory was picked, and when last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub count: u64,
    /// Seconds since the Unix epoch.
    pub last_used: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Stats {
    pub version: u32,
    #[serde(default)]
    pub counts: BTreeMap<PathBuf, Usage>,
}

impl Stats {
    pub fn new() -> Self {
        Self {
            version: 1,
            counts: BTreeMap::new(),
        }
    }

    pub fn count(&self, path: &Path) -> u64 {
        self.counts.get(path).map(|u| u.count).unwrap_or(0)
    }

    pub fn last_used(&self, path: &Path) -> u64 {
        self.counts.get(path).map(|u| u.last_used).unwrap_or(0)
    }

    /// Record one pick of `path` at the current time.
    pub fn record(&mut self, path: &Path) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.record_at(path, now);
    }

    pub fn record_at(&mut self, path: &Path, ts: u64) {
        let usage = self.counts.entry(path.to_path_buf()).or_insert(Usage {
            count: 0,
            last_used: 0,
        });
        usage.count = usage.count.saturating_add(1);
        usage.last_used = ts;
    }

    /// Drop entries for paths that no longer exist. Returns true if changed.
    pub fn retain_existing(&mut self) -> bool {
        let before = self.counts.len();
        self.counts.retain(|path, _| path.is_dir());
        self.counts.len() != before
    }
}

pub fn stats_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("stats.json"))
}

/// Load usage stats. Missing file = no history yet. A corrupt file warns
/// and yields empty stats rather than blocking the picker — ranking is a
/// nicety, never a reason `cdm` itself should fail to open.
pub fn load_stats() -> Stats {
    let Ok(path) = stats_path() else {
        return Stats::new();
    };
    if !path.exists() {
        return Stats::new();
    }
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Stats>(&text) {
            Ok(mut stats) => {
                if stats.version == 0 {
                    stats.version = 1;
                }
                stats
            }
            Err(err) => {
                eprintln!(
                    "cdm: warning: ignoring invalid {} ({err}); delete it to reset usage stats",
                    path.display()
                );
                Stats::new()
            }
        },
        Err(err) => {
            eprintln!(
                "cdm: warning: could not read {} ({err}); starting with empty usage stats",
                path.display()
            );
            Stats::new()
        }
    }
}

pub fn save_stats(stats: &Stats) -> Result<()> {
    let mut text = serde_json::to_string_pretty(stats)?;
    text.push('\n');
    write_atomic(&stats_path()?, &text)
}

/// How much of the tree is unfolded while browsing (not searching):
/// - `expand_all_the_time`: everything expanded (manual ←/→ folds apply).
/// - `expand_once_search`: collapsed to the top-level roots while the
///   search input is empty; typing expands everything needed to show
///   matches, and clearing the input collapses back.
/// - `expand_current_only`: only the selected row and its ancestors are
///   expanded; every other branch stays collapsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExpandBehavior {
    #[default]
    #[serde(rename = "expand_all_the_time")]
    AllTheTime,
    #[serde(rename = "expand_once_search")]
    OnceSearch,
    #[serde(rename = "expand_current_only")]
    CurrentOnly,
}

impl ExpandBehavior {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AllTheTime => "expand_all_the_time",
            Self::OnceSearch => "expand_once_search",
            Self::CurrentOnly => "expand_current_only",
        }
    }
}

/// Where the search prompt sits in the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchLoc {
    #[default]
    Top,
    Bottom,
}

impl SearchLoc {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }
}

/// UI preferences from `config.yaml`. Missing file or fields = defaults,
/// which reproduce the original look and behavior.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub expand_behavior: ExpandBehavior,
    /// Extra horizontal margin in terminal cells, on top of the built-in
    /// 2-cell padding. 0 = flush to the usual padding.
    pub margin: u16,
    #[serde(default, alias = "search_loc")]
    pub search_location: SearchLoc,
}

pub fn config_yaml_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("config.yaml"))
}

/// Load UI preferences. Missing file = defaults. A file that can't be read
/// or parsed warns and falls back to defaults — a typo in a cosmetic
/// setting must never stop the picker from opening.
pub fn load_ui_config() -> UiConfig {
    let Ok(path) = config_yaml_path() else {
        return UiConfig::default();
    };
    if !path.exists() {
        return UiConfig::default();
    }
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_yaml::from_str::<UiConfig>(&text) {
            Ok(config) => config,
            Err(err) => {
                eprintln!(
                    "cdm: warning: ignoring invalid {} ({err}); using defaults",
                    path.display()
                );
                UiConfig::default()
            }
        },
        Err(err) => {
            eprintln!(
                "cdm: warning: could not read {} ({err}); using defaults",
                path.display()
            );
            UiConfig::default()
        }
    }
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

    #[test]
    fn ui_config_defaults_partial_and_invalid() {
        let _guard = HOME_LOCK.lock().unwrap();
        let dir = temp_dir("uiconfig");
        let previous_xdg = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);

        // Missing file: all defaults (current behavior).
        assert_eq!(load_ui_config(), UiConfig::default());

        // Partial file: only the named fields change.
        let path = dir.join("cdm/config.yaml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "margin: 6\nsearch_location: bottom\n").unwrap();
        let cfg = load_ui_config();
        assert_eq!(cfg.margin, 6);
        assert_eq!(cfg.search_location, SearchLoc::Bottom);
        assert_eq!(cfg.expand_behavior, ExpandBehavior::AllTheTime);

        // The old key name still works as an alias.
        std::fs::write(&path, "search_loc: bottom\n").unwrap();
        assert_eq!(load_ui_config().search_location, SearchLoc::Bottom);

        std::fs::write(&path, "expand_behavior: expand_once_search\n").unwrap();
        assert_eq!(load_ui_config().expand_behavior, ExpandBehavior::OnceSearch);

        // Invalid value: fall back to defaults instead of failing.
        std::fs::write(&path, "expand_behavior: whenever\n").unwrap();
        assert_eq!(load_ui_config(), UiConfig::default());

        match previous_xdg {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stats_record_and_roundtrip() {
        let _guard = HOME_LOCK.lock().unwrap();
        let dir = temp_dir("stats");
        let previous_xdg = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        assert_eq!(stats_path().unwrap(), dir.join("cdm/stats.json"));
        assert_eq!(load_stats().count(Path::new("/a/b")), 0);

        let mut stats = Stats::new();
        stats.record_at(Path::new("/a/b"), 111);
        stats.record_at(Path::new("/a/b"), 222);
        stats.record_at(Path::new("/a/c"), 333);
        assert_eq!(stats.count(Path::new("/a/b")), 2);
        assert_eq!(stats.last_used(Path::new("/a/b")), 222);
        save_stats(&stats).unwrap();

        let loaded = load_stats();
        assert_eq!(loaded.counts, stats.counts);
        // record() stamps roughly-now.
        let mut stats2 = loaded;
        stats2.record(Path::new("/a/b"));
        assert_eq!(stats2.count(Path::new("/a/b")), 3);
        assert!(stats2.last_used(Path::new("/a/b")) > 222);

        // retain_existing drops entries for paths that don't exist.
        assert!(stats2.retain_existing());
        assert!(stats2.counts.is_empty());

        match previous_xdg {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
