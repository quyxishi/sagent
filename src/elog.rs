use std::io::{self, IsTerminal, Write};

use chrono::Local;
use colored::Color;

pub fn install() -> Result<(), log::SetLoggerError> {
    let stdout: io::Stdout = io::stdout();
    let colored: bool = stdout.is_terminal();
    log::set_boxed_logger(Box::new(StdoutLogger { stdout, colored }))?;
    log::set_max_level(log::LevelFilter::Trace);
    Ok(())
}

struct StdoutLogger {
    stdout: io::Stdout,
    colored: bool,
}

impl log::Log for StdoutLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.target().starts_with(env!("CARGO_CRATE_NAME"))
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }

        let timestamp: chrono::format::DelayedFormat<chrono::format::StrftimeItems<'_>> =
            Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let level: log::Level = record.level();
        let module: &str = record.module_path().unwrap_or_default();
        let mut stdout: io::StdoutLock<'_> = self.stdout.lock();
        if self.colored {
            let (initial, color): (char, Color) = match level {
                log::Level::Error => ('E', Color::BrightRed),
                log::Level::Warn => ('W', Color::BrightYellow),
                log::Level::Info => ('I', Color::BrightWhite),
                log::Level::Debug => ('D', Color::BrightBlack),
                log::Level::Trace => ('T', Color::BrightCyan),
            };
            let _ = writeln!(
                stdout,
                "\x1b[2m{timestamp}\x1b[0m \x1b[1;{}m{initial}\x1b[0m [{module}] {}",
                color.to_fg_str(),
                record.args()
            );
        } else {
            let _ = writeln!(stdout, "{timestamp} {level} [{module}] {}", record.args());
        }
    }

    fn flush(&self) {
        let _ = self.stdout.lock().flush();
    }
}
