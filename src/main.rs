mod api;
mod config;
mod elog;

use std::{env, path::PathBuf};

use eyre::{Result, ensure, eyre};

struct Args {
    mode: String,
    config: PathBuf,
    env_file: Option<PathBuf>,
}

impl Args {
    fn parse() -> Result<Option<Self>> {
        let mut args = env::args().skip(1);
        let mode = args.next().unwrap_or_else(|| "--help".into());
        if matches!(mode.as_str(), "-h" | "--help") {
            println!("Usage: sagent check-api [--config FILE] [--env-file FILE]");
            return Ok(None);
        }
        ensure!(mode == "check-api", "unknown mode {mode}");
        let mut config = "sagent.toml".into();
        let mut env_file = None;
        while let Some(flag) = args.next() {
            let path = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| eyre!("{flag} requires a path"))?;
            match flag.as_str() {
                "--config" => config = path,
                "--env-file" => env_file = Some(path),
                _ => return Err(eyre!("unknown option {flag}")),
            }
        }
        Ok(Some(Self {
            mode,
            config,
            env_file,
        }))
    }
}

fn main() -> Result<(), eyre::Report> {
    elog::Dispatcher::new()
        .chain(std::io::stdout(), log::LevelFilter::Trace)
        .filter_only_self(true)
        .apply()?;

    log::info!(
        "{} v{}-{} via {}",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_PROFILE"),
        env!("CARGO_PKG_RUSTC_VERSION"),
    );

    let Some(args) = Args::parse()? else {
        return Ok(());
    };
    let cfg = config::Config::load(&args.config)?;
    let settings = config::ApiSettings::load(args.env_file.as_deref())?;
    let api = api::Api::new(&settings)?;
    api.health()?;
    let snapshot = api.snapshot(&cfg)?;
    log::info!(
        "{} passed for profile {}, node {}, and {} visible hosts",
        args.mode,
        snapshot.profile.uuid,
        snapshot.node.uuid,
        snapshot.hosts.len()
    );
    Ok(())
}
