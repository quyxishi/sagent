#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod api;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod config;
mod elog;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod plan;
#[cfg(target_os = "linux")]
mod reality;
#[cfg(target_os = "linux")]
mod service;

use std::{env, path::PathBuf};

use eyre::{Result, ensure, eyre};

struct Args {
    mode: String,
    config: PathBuf,
    env_file: Option<PathBuf>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    state_dir: PathBuf,
}

impl Args {
    fn parse() -> Result<Option<Self>> {
        let mut args = env::args().skip(1);
        let mode = args.next().unwrap_or_else(|| "--help".into());
        if matches!(mode.as_str(), "-h" | "--help") {
            println!(
                "Usage: sagent <check-api|check|once|serve> [--config FILE] [--env-file FILE] [--state-dir DIR]"
            );
            return Ok(None);
        }
        ensure!(
            matches!(mode.as_str(), "check-api" | "check" | "once" | "serve"),
            "unknown mode {mode}"
        );
        let mut config = "sagent.toml".into();
        let mut env_file = None;
        let mut state_dir = "/var/lib/sagent".into();
        while let Some(flag) = args.next() {
            let path = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| eyre!("{flag} requires a path"))?;
            match flag.as_str() {
                "--config" => config = path,
                "--env-file" => env_file = Some(path),
                "--state-dir" => state_dir = path,
                _ => return Err(eyre!("unknown option {flag}")),
            }
        }
        Ok(Some(Self {
            mode,
            config,
            env_file,
            state_dir,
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
    if args.mode != "check-api" {
        #[cfg(target_os = "linux")]
        {
            ensure!(
                nix::unistd::geteuid().is_root(),
                "node operation requires root"
            );
            if args.mode == "check" {
                api.health()?;
                let snapshot = api.snapshot(&cfg)?;
                plan::Plan::prepare(&cfg, snapshot)?.summary();
                return Ok(());
            }
            return service::run(
                &api,
                &cfg,
                &args.state_dir,
                settings.watchdog,
                args.mode == "once",
            );
        }
        #[cfg(not(target_os = "linux"))]
        return Err(eyre!("node operations require Linux"));
    }
    api.health()?;
    let snapshot = api.snapshot(&cfg)?;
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
