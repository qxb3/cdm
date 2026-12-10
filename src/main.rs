mod config;
mod tree;

use std::collections::HashSet;

fn main() {
    if let Err(err) = run() {
        eprintln!("cdm: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let config = config::load()?;
    let forest = tree::build_forest(&tree::scan(&config.roots));
    for row in tree::flatten(&forest, "", &HashSet::new()) {
        let suffix = if row.missing { " (missing)" } else { "" };
        println!("{}{}{suffix}", row.prefix, row.label);
    }
    Ok(())
}
