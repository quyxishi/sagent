use std::{
    env,
    fmt::{self, Write as _},
    io::{self, IsTerminal, Write as _},
    time::Duration,
};

use colored::Color;
use jiff::{SignedDuration, ZonedDateTime, fmt::strtime};
use log::kv::{self, Key, Value, VisitSource};

// *

pub fn install(level: log::LevelFilter) -> Result<(), log::SetLoggerError> {
    let stdout: io::Stdout = io::stdout();
    let colored: bool = stdout.is_terminal()
        && env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
        && env::var_os("TERM").is_none_or(|value| value != "dumb");

    log::set_boxed_logger(Box::new(StdoutLogger {
        stdout,
        colored,
        journal: journal_stdout(),
        level,
    }))?;
    log::set_max_level(level);

    Ok(())
}

struct StdoutLogger {
    stdout: io::Stdout,
    colored: bool,
    journal: bool,
    level: log::LevelFilter,
}

#[cfg(target_os = "linux")]
fn journal_stdout() -> bool {
    use std::{fs, os::unix::fs::MetadataExt};

    env::var("JOURNAL_STREAM").is_ok_and(|stream| {
        fs::metadata("/proc/self/fd/1")
            .is_ok_and(|stdout| stream == format!("{}:{}", stdout.dev(), stdout.ino()))
    })
}

#[cfg(not(target_os = "linux"))]
fn journal_stdout() -> bool {
    false
}

// *

#[derive(Default)]
struct Fields(String);

impl VisitSource<'_> for Fields {
    fn visit_pair(&mut self, key: Key<'_>, value: Value<'_>) -> Result<(), kv::Error> {
        let value: String = value.to_string();
        let _ = write!(self.0, " {key}=");

        if !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-:/,@+[]%".contains(&byte))
        {
            self.0.push_str(&value);
        } else {
            let _ = write!(self.0, "{value:?}");
        }

        Ok(())
    }
}

fn single_line(args: fmt::Arguments<'_>) -> String {
    let message: String = args.to_string();

    if !message.chars().any(char::is_control) {
        return message;
    }

    let mut escaped: String = String::with_capacity(message.len());
    for ch in message.chars() {
        if ch.is_control() {
            escaped.extend(ch.escape_default());
        } else {
            escaped.push(ch);
        }
    }

    escaped
}

pub fn format_duration(duration: Duration) -> String {
    SignedDuration::try_from(duration).map_or_else(
        |_| format!("{duration:?}"),
        |duration| format!("{duration:#}"),
    )
}

// *

impl log::Log for StdoutLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= self.level && metadata.target().starts_with(env!("CARGO_CRATE_NAME"))
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }

        let timestamp: strtime::Display<'_> =
            ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S%.3f");
        let level: log::Level = record.level();
        let module: &str = record.module_path().unwrap_or_default();
        let message: String = single_line(*record.args());

        let mut fields: Fields = Fields::default();
        let _ = record.key_values().visit(&mut fields);
        let separator: &str = if fields.0.is_empty() { "" } else { " |" };

        // *

        let mut stdout: io::StdoutLock<'_> = self.stdout.lock();
        if self.colored {
            let color: Color = match level {
                log::Level::Error => Color::BrightRed,
                log::Level::Warn => Color::BrightYellow,
                log::Level::Info => Color::BrightWhite,
                log::Level::Debug => Color::BrightBlack,
                log::Level::Trace => Color::BrightCyan,
            };

            let _ = writeln!(
                stdout,
                "\x1b[2m{timestamp}\x1b[0m \x1b[1;{}m{level}\x1b[0m [{module}] \x1b[1m{message}\x1b[0m\x1b[2m{separator}{}\x1b[0m",
                color.to_fg_str(),
                fields.0
            );
        } else {
            // systemd consumes the priority prefix before storing the message.
            let priority: &str = if self.journal {
                match level {
                    log::Level::Error => "<3>",
                    log::Level::Warn => "<4>",
                    log::Level::Info => "<6>",
                    log::Level::Debug | log::Level::Trace => "<7>",
                }
            } else {
                ""
            };

            let _ = writeln!(
                stdout,
                "{priority}{timestamp} {level} [{module}] {message}{separator}{}",
                fields.0
            );
        }
    }

    fn flush(&self) {
        let _ = self.stdout.lock().flush();
    }
}

// *

#[cfg(test)]
mod tests {
    use log::Log;

    use super::*;

    #[test]
    fn local_timestamp_format_has_three_fractional_digits() {
        let datetime: ZonedDateTime = "2026-03-15T12:34:56.987654321-04:00[America/New_York]"
            .parse()
            .unwrap();

        assert_eq!(
            datetime.strftime("%Y-%m-%d %H:%M:%S%.3f").to_string(),
            "2026-03-15 12:34:56.987"
        );
    }

    #[test]
    fn verbosity_filters_direct_log_records() {
        let logger: StdoutLogger = StdoutLogger {
            stdout: io::stdout(),
            colored: false,
            journal: false,
            level: log::LevelFilter::Info,
        };

        for (level, expected) in [(log::Level::Info, true), (log::Level::Debug, false)] {
            let record: log::Record<'_> = log::Record::builder()
                .level(level)
                .target("sagent::service")
                .build();

            assert_eq!(logger.enabled(record.metadata()), expected);
        }
    }

    #[test]
    fn structured_values_with_spaces_or_control_characters_stay_on_one_line() {
        let mut fields: Fields = Fields::default();
        fields
            .visit_pair("operation".into(), "ufw_rule_add".into())
            .unwrap();
        fields
            .visit_pair("elapsed_ms".into(), 147_u128.into())
            .unwrap();
        fields
            .visit_pair("error".into(), "first line\nnext \"quoted\" line".into())
            .unwrap();

        assert_eq!(
            fields.0,
            r#" operation=ufw_rule_add elapsed_ms=147 error="first line\nnext \"quoted\" line""#
        );

        assert_eq!(
            single_line(format_args!("Invalid path\nwith an escape \x1b")),
            r"Invalid path\nwith an escape \u{1b}"
        );
    }
}
