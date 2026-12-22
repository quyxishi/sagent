mod api;
mod config;
mod elog;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod plan;
#[cfg(target_os = "linux")]
mod reality;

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
            println!("Usage: sagent <check-api|check> [--config FILE] [--env-file FILE]");
            return Ok(None);
        }
        ensure!(
            matches!(mode.as_str(), "check-api" | "check"),
            "unknown mode {mode}"
        );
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
    color_eyre::install()?;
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
    if args.mode == "check" {
        #[cfg(target_os = "linux")]
        {
            ensure!(
                nix::unistd::geteuid().is_root(),
                "node preflight requires root"
            );
            plan::Plan::prepare(&cfg, snapshot)?.summary();
            return Ok(());
        }
        #[cfg(not(target_os = "linux"))]
        return Err(eyre!("node preflight requires Linux"));
    }
    log::info!(
        "{} passed for profile {}, node {}, and {} visible hosts",
        args.mode,
        snapshot.profile.uuid,
        snapshot.node.uuid,
        snapshot.hosts.len()
    );
    log::info!(
        "cycle interval {} and API watchdog {}",
        humantime::format_duration(cfg.cycle_interval),
        humantime::format_duration(settings.watchdog)
    );
    Ok(())
}
