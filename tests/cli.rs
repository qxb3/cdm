//! End-to-end tests driving the real binary with an isolated
//! XDG_CONFIG_HOME and HOME.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

struct Sandbox {
    root: PathBuf, // contains fake HOME and the project tree
    home: PathBuf,
    config_home: PathBuf, // $XDG_CONFIG_HOME (cdm/ goes inside)
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("cdm-it-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let dev = home.join("Dev");
        for dir in [
            "Dev/projects/cdm/src",
            "Dev/projects/other",
            "Dev/tests/ai_stuff/llama",
            ".config/hypr",
            ".config/nvim",
        ] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
        }
        std::fs::create_dir_all(&dev).unwrap();
        let config_home = root.join("xdg-config");
        Self {
            root,
            home,
            config_home,
        }
    }

    fn config_file(&self) -> PathBuf {
        self.config_home.join("cdm/paths.json")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.home, args)
    }

    fn run_in(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_cdm"))
            .args(args)
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env_remove("VISUAL")
            .env_remove("EDITOR")
            .output()
            .expect("failed to run cdm")
    }

    fn stdout(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn add_saves_config_and_list_shows_tree() {
    let sb = Sandbox::new("add");
    let dev = sb.home.join("Dev");

    let out = sb.stdout(&["add", "~/Dev", "-d", "2"]);
    assert!(out.contains("added ~/Dev (depth 2)"), "{out}");

    let config = std::fs::read_to_string(sb.config_file()).unwrap();
    let json: serde_json::Value = serde_json::from_str(&config).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["roots"][0]["depth"], 2);
    assert_eq!(
        PathBuf::from(json["roots"][0]["path"].as_str().unwrap()),
        std::fs::canonicalize(&dev).unwrap()
    );

    // Re-adding updates the depth instead of duplicating.
    let out = sb.stdout(&["add", "~/Dev", "--depth", "1"]);
    assert!(out.contains("updated ~/Dev (depth 1)"), "{out}");
    let list = sb.stdout(&["list"]);
    assert!(list.contains("projects"), "{list}");
    assert!(
        !list.contains("llama"),
        "depth 1 must not reach tests/ai_stuff/llama:\n{list}"
    );
}

#[test]
fn default_depth_is_one_and_relative_paths_work() {
    let sb = Sandbox::new("depth");
    sb.stdout(&["add", "Dev"]);
    let list = sb.stdout(&["list", "--roots"]);
    assert!(list.contains("(depth 1)"), "{list}");
    let flat = sb.stdout(&["list", "--flat"]);
    assert!(
        flat.contains("/projects\n")
            || flat.contains("/projects\r\n")
            || flat.lines().any(|l| l.ends_with("/Dev/projects")),
        "{flat}"
    );
}

#[test]
fn overlapping_roots_merge_without_duplicates() {
    let sb = Sandbox::new("merge");
    sb.stdout(&["add", "~/Dev", "-d", "3"]);
    sb.stdout(&["add", "~/Dev/projects/cdm", "-d", "1"]);
    let list = sb.stdout(&["list"]);
    let cdm_lines = list
        .lines()
        .filter(|l| l.trim_end().ends_with("cdm"))
        .count();
    assert_eq!(cdm_lines, 1, "cdm must appear exactly once:\n{list}");
    // The deeper root's subtree (cdm/src) is present through the merge.
    assert!(list.contains("src"), "{list}");
    // Tree branches are drawn.
    assert!(list.contains("├──") && list.contains("└──"), "{list}");
}

#[test]
fn remove_and_prune() {
    let sb = Sandbox::new("remove");
    sb.stdout(&["add", "~/Dev", "-d", "2"]);
    sb.stdout(&["add", "~/.config", "-d", "1"]);

    let out = sb.run(&["remove", "~/Dev/tests"]); // never configured
    assert!(!out.status.success());
    let out = sb.stdout(&["remove", "~/Dev"]);
    assert!(out.contains("removed ~/Dev"), "{out}");

    // Prune drops the missing .config the user deletes out from under us.
    std::fs::remove_dir_all(sb.home.join(".config")).unwrap();
    let out = sb.stdout(&["prune"]);
    assert!(out.contains("removed missing ~/.config"), "{out}");
    assert_eq!(sb.stdout(&["list", "--roots"]).trim(), "");
    assert!(sb.stdout(&["prune"]).contains("nothing to prune"));
}

#[test]
fn removing_something_not_configured_fails() {
    let sb = Sandbox::new("rmfail");
    let out = sb.run(&["remove", "~/Dev"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not configured"));
}

#[test]
fn add_rejects_missing_and_file_paths() {
    let sb = Sandbox::new("badadd");
    let out = sb.run(&["add", "~/nope"]);
    assert!(!out.status.success());
    let file = sb.home.join("Dev/file.txt");
    std::fs::write(&file, "x").unwrap();
    let out = sb.run(&["add", "~/Dev/file.txt"]);
    assert!(!out.status.success());
}

#[test]
fn find_prints_best_match() {
    let sb = Sandbox::new("find");
    sb.stdout(&["add", "~/Dev", "-d", "3"]);
    let out = sb.stdout(&["find", "llama"]);
    assert!(out.trim().ends_with("tests/ai_stuff/llama"), "{out}");
    let out = sb.run(&["find", "zzzzzz"]);
    assert!(!out.status.success());
}

#[test]
fn bare_cdm_without_tty_prints_flat_paths() {
    let sb = Sandbox::new("notty");
    sb.stdout(&["add", "~/Dev", "-d", "1"]);
    // stderr is a pipe in this test harness, so no TUI is possible.
    let out = sb.stdout(&[]);
    assert!(out.lines().any(|l| l.ends_with("/Dev/projects")), "{out}");
}

#[test]
fn malformed_config_is_an_error_not_a_wipe() {
    let sb = Sandbox::new("malformed");
    std::fs::create_dir_all(sb.config_file().parent().unwrap()).unwrap();
    std::fs::write(sb.config_file(), "{ not json").unwrap();
    let out = sb.run(&["list"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("paths.json"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // And the file is untouched.
    assert_eq!(
        std::fs::read_to_string(sb.config_file()).unwrap(),
        "{ not json"
    );
}

#[test]
fn find_records_frequency_in_stats_json() {
    let sb = Sandbox::new("freq");
    sb.stdout(&["add", "~/Dev", "-d", "2"]);
    sb.stdout(&["find", "cdm"]);
    sb.stdout(&["find", "cdm"]);

    let stats_path = sb.config_home.join("cdm/stats.json");
    let text = std::fs::read_to_string(&stats_path).expect("stats.json should exist");
    let stats: serde_json::Value = serde_json::from_str(&text).unwrap();
    let cdm = std::fs::canonicalize(sb.home.join("Dev/projects/cdm"))
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(stats["counts"][&cdm]["count"], 2, "{text}");
    assert!(stats["counts"][&cdm]["last_used"].as_u64().unwrap_or(0) > 0);

    let out = sb.stdout(&["stats"]);
    assert!(out.contains("projects/cdm"), "{out}");
    assert!(out.contains('2'), "{out}");
}

#[test]
fn list_is_ranked_by_frequency() {
    let sb = Sandbox::new("ranked");
    sb.stdout(&["add", "~/Dev", "-d", "1"]);
    // Hand-seed history: tests/ picked 9 times, projects/ never.
    let tests = std::fs::canonicalize(sb.home.join("Dev/tests"))
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let stats_path = sb.config_home.join("cdm/stats.json");
    std::fs::create_dir_all(stats_path.parent().unwrap()).unwrap();
    std::fs::write(
        &stats_path,
        serde_json::json!({
            "version": 1,
            "counts": { tests: { "count": 9, "last_used": 123 } }
        })
        .to_string(),
    )
    .unwrap();

    let list = sb.stdout(&["list"]);
    let tests_pos = list.find("tests").expect("tests in list");
    let projects_pos = list.find("projects").expect("projects in list");
    assert!(
        tests_pos < projects_pos,
        "frequent dir ranks first:\n{list}"
    );
}

#[test]
fn init_prints_shell_functions() {
    let sb = Sandbox::new("init");
    let bash = sb.stdout(&["init", "bash"]);
    assert!(bash.contains("command cdm \"$@\""), "{bash}");
    assert!(bash.contains("cd -- \"$dir\""), "{bash}");
    let fish = sb.stdout(&["init", "fish"]);
    assert!(fish.contains("function cdm"), "{fish}");
}

#[test]
fn config_yaml_controls_expansion_and_is_reported() {
    let sb = Sandbox::new("yamlcfg");
    sb.stdout(&["add", "~/Dev", "-d", "3"]);
    let yaml = sb.config_home.join("cdm/config.yaml");
    std::fs::create_dir_all(yaml.parent().unwrap()).unwrap();

    // Default (no file): everything expanded.
    let list = sb.stdout(&["list"]);
    assert!(list.contains("cdm"), "{list}");

    // expand_once_search with empty input (list has no query): roots only
    // expanded, so projects/tests show but their children don't.
    std::fs::write(&yaml, "expand_behavior: expand_once_search\n").unwrap();
    let list = sb.stdout(&["list"]);
    assert!(list.contains("projects"), "{list}");
    assert!(!list.contains("cdm"), "{list}");
    let shown = sb.stdout(&["config"]);
    assert!(shown.contains("expand_once_search"), "{shown}");
    assert!(shown.contains("config.yaml"), "{shown}");

    // expand_current_only with no current row: everything collapsed.
    std::fs::write(&yaml, "expand_behavior: expand_current_only\n").unwrap();
    let list = sb.stdout(&["list"]);
    assert!(!list.contains("projects"), "{list}");

    // Invalid YAML value: warn + defaults (fully expanded again).
    std::fs::write(&yaml, "expand_behavior: whenever\nmargin: lots\n").unwrap();
    let list = sb.stdout(&["list"]);
    assert!(list.contains("cdm"), "{list}");
}

#[test]
fn hidden_dirs_below_a_root_are_skipped() {
    let sb = Sandbox::new("hidden");
    std::fs::create_dir_all(sb.home.join("Dev/.git/objects")).unwrap();
    std::fs::create_dir_all(sb.home.join("Dev/node_modules/pkg")).unwrap();
    sb.stdout(&["add", "~/Dev", "-d", "2"]);
    let list = sb.stdout(&["list"]);
    assert!(!list.contains(".git"), "{list}");
    assert!(!list.contains("node_modules"), "{list}");
}
