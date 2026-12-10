mod config;

fn main() {
    match config::load() {
        Ok(config) => println!("{} root(s) configured", config.roots.len()),
        Err(err) => {
            eprintln!("cdm: {err:#}");
            std::process::exit(1);
        }
    }
}
