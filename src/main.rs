mod config;
mod tree;
mod tui;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand, ValueEnum};
use config::{
    config_yaml_path, display_path, load, load_stats, load_ui_config, resolve,
    resolve_existing_dir, save, save_stats,
};
use std::collections::HashSet;
use std::io::IsTerminal;
use std::process::ExitCode;
use tree::{best_match, build_forest, effective_collapsed, flatten, scan};

#[derive(Parser)]
#[command(
    name = "cdm",
    version,
    about = "Browse your registered directories as one tree and cd into one.",
    long_about = "Browse your registered directories as one tree and cd into one.\n\n\
                  Register roots with `cdm add <dir> -d <depth>`, then run `cdm` \
                  to browse the merged tree, type to filter, and press enter to cd.\n\n\
                  Examples:\n  \
                  cdm add ~/Dev -d 2\n  \
                  cdm add ~/.config\n  \
                  cdm            # interactive picker (prints the chosen path)\n  \
                  cdm list       # the same merged tree as plain text"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Register a directory (and `depth` levels below it) in paths.json.
    Add {
        /// Directory to register. May be given more than once.
        #[arg(value_name = "DIR", required = true, num_args = 1..)]
        dirs: Vec<String>,
        /// Levels below DIR to include (0 = DIR only, 1 = DIR + children).
        #[arg(short, long, value_name = "N", default_value_t = 1)]
        depth: u32,
    },
    /// Remove a registered directory from paths.json.
    Remove {
        /// Directory to unregister.
        #[arg(value_name = "DIR", required = true, num_args = 1..)]
        dirs: Vec<String>,
    },
    /// Show the merged tree of everything the picker would offer.
    List {
        /// One absolute path per line, instead of the tree.
        #[arg(long)]
        flat: bool,
        /// The raw configured roots, instead of the expanded tree.
        #[arg(long, conflicts_with = "flat")]
        roots: bool,
    },
    /// Drop registered roots whose directories no longer exist.
    Prune,
    /// Show directories ranked by how often they've been picked.
    Stats,
    /// Show the UI config file path and its effective values.
    Config,
    /// Open paths.json in $VISUAL / $EDITOR.
    Edit,
    /// Print the best fuzzy-matching directory (for scripts).
    Find {
        /// Text to match against the registered directories.
        #[arg(value_name = "QUERY", required = true, num_args = 1..)]
        query: Vec<String>,
    },
    /// Open the interactive picker, optionally starting from a query.
    Pick {
        #[arg(value_name = "QUERY", num_args = 0..)]
        query: Vec<String>,
    },
    /// Print a shell function that cds to the picked directory.
    Init {
        #[arg(value_name = "SHELL")]
        shell: Shell,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Shell {
    Bash,
    Zsh,
    Fish,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("cdm: {err:#}");
            ExitCode::from(1)
        }
    }
}

fn run(cli: Cli) -> Result<u8> {
    match cli.command {
        None => pick(&[]),
        Some(Command::Pick { query }) => pick(&query),
        Some(Command::Add { dirs, depth }) => cmd_add(&dirs, depth),
        Some(Command::Remove { dirs }) => cmd_remove(&dirs),
        Some(Command::List { flat, roots }) => cmd_list(flat, roots),
        Some(Command::Prune) => cmd_prune(),
        Some(Command::Stats) => cmd_stats(),
        Some(Command::Config) => cmd_config(),
        Some(Command::Edit) => cmd_edit(),
        Some(Command::Find { query }) => cmd_find(&query.join(" ")),
        Some(Command::Init { shell }) => {
            print!("{}", shell_function(shell));
            Ok(0)
        }
    }
}

fn cmd_add(dirs: &[String], depth: u32) -> Result<u8> {
    let mut config = load()?;
    for dir in dirs {
        let path = resolve_existing_dir(dir)?;
        // Overlapping roots are fine — the display merges them — but say so
        // when this one adds nothing the shallower root didn't already cover.
        for other in &config.roots {
            if other.path == path || !path.starts_with(&other.path) {
                continue;
            }
            let distance = (path.components().count() - other.path.components().count()) as u32;
            if distance + depth <= other.depth {
                println!(
                    "note: {} is already covered by {} (depth {})",
                    display_path(&path),
                    display_path(&other.path),
                    other.depth
                );
            }
        }
        let verb = if config.upsert(&path, depth) {
            "added"
        } else {
            "updated"
        };
        println!("{verb} {} (depth {depth})", display_path(&path));
    }
    save(&config)?;
    Ok(0)
}

fn cmd_remove(dirs: &[String]) -> Result<u8> {
    let mut config = load()?;
    let mut failed = false;
    let mut changed = false;
    for dir in dirs {
        let path = resolve(dir)?;
        if config.remove(&path) {
            changed = true;
            println!("removed {}", display_path(&path));
        } else {
            eprintln!("cdm: not configured: {dir}");
            failed = true;
        }
    }
    if changed {
        save(&config)?;
    }
    if failed {
        bail!("some directories were not configured");
    }
    Ok(0)
}

fn cmd_list(flat: bool, roots_only: bool) -> Result<u8> {
    let config = load()?;
    if roots_only {
        if config.roots.is_empty() {
            eprintln!("no roots configured — try: cdm add ~/Dev -d 2");
        }
        for root in &config.roots {
            let suffix = if root.path.is_dir() {
                String::new()
            } else {
                " (missing)".to_string()
            };
            println!(
                "{} (depth {}){suffix}",
                display_path(&root.path),
                root.depth
            );
        }
        return Ok(0);
    }
    let scan = scan(&config.roots);
    let forest = build_forest(&scan);
    let stats = load_stats();
    let ui = load_ui_config();
    let collapsed = effective_collapsed(&forest, ui.expand_behavior, true, &HashSet::new(), None);
    let rows = flatten(&forest, "", &collapsed, &stats, ui.search_location);
    if flat {
        for row in &rows {
            if !row.missing {
                println!("{}", row.path.display());
            }
        }
        return Ok(0);
    }
    if forest.is_empty() {
        eprintln!("no roots configured — try: cdm add ~/Dev -d 2");
        return Ok(0);
    }
    for row in &rows {
        let suffix = if row.missing { " (missing)" } else { "" };
        println!("{}{}{suffix}", row.prefix, row.label);
    }
    Ok(0)
}

fn cmd_prune() -> Result<u8> {
    let mut config = load()?;
    let mut removed = Vec::new();
    config.roots.retain(|root| {
        if root.path.is_dir() {
            true
        } else {
            removed.push(root.path.clone());
            false
        }
    });
    if removed.is_empty() {
        println!("nothing to prune");
    } else {
        for path in &removed {
            println!("removed missing {}", display_path(path));
        }
        save(&config)?;
    }
    let mut stats = load_stats();
    if stats.retain_existing() {
        if let Err(err) = save_stats(&stats) {
            eprintln!("cdm: warning: could not prune usage stats: {err}");
        }
    }
    Ok(0)
}

/// Record one pick of `path` in stats.json. Failure only warns: ranking
/// must never break the pick that earned it.
fn record_use(path: &std::path::Path) {
    let mut stats = load_stats();
    stats.record(path);
    if let Err(err) = save_stats(&stats) {
        eprintln!("cdm: warning: could not save usage stats: {err}");
    }
}

fn cmd_stats() -> Result<u8> {
    let stats = load_stats();
    if stats.counts.is_empty() {
        eprintln!("no usage recorded yet — pick a directory with `cdm` and press enter");
        return Ok(0);
    }
    let mut entries: Vec<_> = stats.counts.iter().collect();
    entries.sort_by(|a, b| {
        b.1.count
            .cmp(&a.1.count)
            .then_with(|| b.1.last_used.cmp(&a.1.last_used))
            .then_with(|| a.0.cmp(b.0))
    });
    for (path, usage) in entries {
        println!("{:>5}  {}", usage.count, display_path(path));
    }
    Ok(0)
}

fn cmd_config() -> Result<u8> {
    let path = config_yaml_path()?;
    let cfg = load_ui_config();
    let state = if path.exists() {
        "exists"
    } else {
        "not created yet — defaults in effect"
    };
    println!("{} ({state})", display_path(&path));
    println!("expand_behavior: {}", cfg.expand_behavior.as_str());
    println!("margin: {}", cfg.margin);
    println!("search_location: {}", cfg.search_location.as_str());
    Ok(0)
}

fn cmd_edit() -> Result<u8> {
    let path = config::config_path()?;
    if !path.exists() {
        save(&config::Config::new())?;
    }
    let editor = std::env::var("VISUAL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_else(|| "vi".to_string());
    let mut parts = editor.split_whitespace();
    let program = parts.next().unwrap_or("vi");
    let args: Vec<&str> = parts.collect();
    let status = std::process::Command::new(program)
        .args(&args)
        .arg(&path)
        .status()
        .map_err(|e| anyhow::anyhow!("could not run editor {program:?}: {e}"))?;
    if !status.success() {
        bail!("editor exited with {status}");
    }
    // Fail loudly here rather than on the next invocation.
    load()?;
    Ok(0)
}

fn cmd_find(query: &str) -> Result<u8> {
    let config = load()?;
    let forest = build_forest(&scan(&config.roots));
    let stats = load_stats();
    match best_match(&forest, query, &stats) {
        Some(path) => {
            record_use(&path);
            println!("{}", path.display());
            Ok(0)
        }
        None => bail!("no match for {query:?} — try `cdm list`"),
    }
}

fn pick(query: &[String]) -> Result<u8> {
    let config = load()?;
    let scan = scan(&config.roots);
    let forest = build_forest(&scan);
    let stats = load_stats();
    let ui = load_ui_config();
    if !std::io::stderr().is_terminal() {
        // No terminal to draw on: behave like `cdm list --flat` so the
        // command stays useful (and scriptable) in pipes and tests.
        let collapsed =
            effective_collapsed(&forest, ui.expand_behavior, true, &HashSet::new(), None);
        for row in flatten(&forest, "", &collapsed, &stats, ui.search_location) {
            if !row.missing {
                println!("{}", row.path.display());
            }
        }
        return Ok(0);
    }
    match tui::pick(&forest, &query.join(" "), &stats, &ui)? {
        Some(path) => {
            record_use(&path);
            println!("{}", path.display());
            Ok(0)
        }
        None => Ok(130),
    }
}

fn shell_function(shell: Shell) -> &'static str {
    match shell {
        Shell::Bash | Shell::Zsh => {
            "\
# cdm: bare `cdm` picks a directory and cds there; with arguments it is the binary.
cdm() {
    if [ \"$#\" -gt 0 ]; then
        command cdm \"$@\"
        return
    fi
    local dir
    dir=$(command cdm) || return $?
    [ -n \"$dir\" ] && cd -- \"$dir\"
}
"
        }
        Shell::Fish => {
            "\
# cdm: bare `cdm` picks a directory and cds there; with arguments it is the binary.
function cdm
    if test (count $argv) -gt 0
        command cdm $argv
        return
    end
    set -l dir (command cdm)
    or return $status
    if test -n \"$dir\"
        cd $dir
    end
end
"
        }
    }
}
