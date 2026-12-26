mod tui;

use std::{
    env,
    path::{Path, PathBuf},
    process::ExitCode,
};

use xuisub::{Config, Manager};

const USAGE: &str = "\
Manage 3x-ui clients across server groups.

Usage: xuisub [--config <path>]

Without --config, ./config.yml and then ~/.config/xuisub/config.yml is used.";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xuisub: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let mut path = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(());
            }
            Some("-c" | "--config") => {
                path = Some(PathBuf::from(args.next().ok_or("--config needs a path")?));
            }
            _ => return Err(format!("unknown argument {arg:?}\n\n{USAGE}").into()),
        }
    }
    let path = match path {
        Some(path) => path,
        None => find_config()?,
    };
    let manager = Manager::new(Config::load(&path)?)?;
    tui::run(manager)?;
    Ok(())
}

fn find_config() -> Result<PathBuf, String> {
    let config_dir = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".config")));
    let candidates: Vec<_> = std::iter::once(Path::new("config.yml").to_owned())
        .chain(config_dir.map(|dir| dir.join("xuisub/config.yml")))
        .collect();
    candidates
        .iter()
        .find(|p| p.exists())
        .cloned()
        .ok_or_else(|| {
            let tried: Vec<_> = candidates.iter().map(|p| p.display().to_string()).collect();
            format!("no config file found (tried {})", tried.join(", "))
        })
}
