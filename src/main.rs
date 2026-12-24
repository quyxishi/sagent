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

// *

use std::path::PathBuf;

use clap::{CommandFactory, Parser, ValueEnum, error::ErrorKind};
use eyre::Result;
#[cfg(target_os = "linux")]
use eyre::ensure;
#[cfg(not(target_os = "linux"))]
use eyre::eyre;

// *

#[derive(Parser)]
#[command(arg_required_else_help = true, args_override_self = true)]
struct Args {
    #[arg(value_enum)]
    mode: Mode,

    #[arg(long, value_name = "FILE", default_value = "sagent.toml")]
    config: PathBuf,

    #[arg(long, value_name = "FILE")]
    env_file: Option<PathBuf>,

    #[arg(long, value_name = "DIR", default_value = "/var/lib/sagent")]
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    state_dir: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    CheckApi,
    Check,
    Once,
    Serve,
}

// *

fn main() -> Result<(), eyre::Report> {
    let args: Args = match Args::try_parse() {
        Ok(args) => args,
        Err(err) if err.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            Args::command().print_help()?;
            println!();
            return Ok(());
        }
        Err(err) => err.exit(),
    };

    // *

    color_eyre::install()?;
    let environment: config::Environment = config::Environment::load(args.env_file.as_deref())?;
    elog::install(environment.log_level()?)?;

    log::info!(
        event = "startup", version = env!("CARGO_PKG_VERSION"), build = env!("CARGO_PKG_PROFILE"),
        compiler = env!("CARGO_PKG_RUSTC_VERSION");
        "{} v{}-{} via {}",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_PROFILE"),
        env!("CARGO_PKG_RUSTC_VERSION"),
    );

    // *

    let cfg: config::Config = config::Config::load(&args.config)?;
    let settings: config::ApiSettings = config::ApiSettings::load(&environment)?;

    let api: api::Api = api::Api::new(&settings)?;

    if args.mode != Mode::CheckApi {
        #[cfg(target_os = "linux")]
        {
            ensure!(
                nix::unistd::geteuid().is_root(),
                "node operation requires root"
            );

            if args.mode == Mode::Check {
                api.health()?;
                let snapshot: api::Snapshot = api.snapshot(&cfg)?;

                plan::Plan::prepare(&cfg, snapshot)?.summary();
                return Ok(());
            }

            return service::run(
                &api,
                &cfg,
                &args.state_dir,
                settings.watchdog,
                args.mode == Mode::Once,
            );
        }
        #[cfg(not(target_os = "linux"))]
        return Err(eyre!("node operations require Linux"));
    }

    // *

    api.health()?;
    let snapshot: api::Snapshot = api.snapshot(&cfg)?;

    log::info!(
        event = "api_check_passed", profile:% = snapshot.profile.uuid, node:% = snapshot.node.uuid,
        visible_hosts = snapshot.hosts.len();
        "API check passed for profile {}, node {}, and {} visible hosts",
        snapshot.profile.uuid,
        snapshot.node.uuid,
        snapshot.hosts.len()
    );
    log::info!(
        event = "schedule_configured", cycle_interval_s = cfg.cycle_interval.as_secs(),
        watchdog_interval_s = settings.watchdog.as_secs();
        "Configured a {} cycle interval and a {} API watchdog",
        humantime::format_duration(cfg.cycle_interval),
        humantime::format_duration(settings.watchdog)
    );

    Ok(())
}
