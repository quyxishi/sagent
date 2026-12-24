use std::{
    collections::{HashMap, HashSet},
    env, fs,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::Duration,
};

use eyre::{Result, WrapErr, ensure, eyre};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(deserialize_with = "duration")]
    pub cycle_interval: Duration,

    pub networking: Networking,
    pub remnawave: Remnawave,
    pub nginx: Nginx,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Networking {
    pub interface: String,
    pub cycle_ipv4: Ipv4Cycle,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ipv4Cycle {
    pub enabled: bool,
    pub method: IpMethod,
    pub node_access: NodeAccess,
    pub reserved_send_through_ipv4: Option<Ipv4Addr>,
    pub reserved_send_through_ipv4_fallback_behaviour: IpFallback,

    #[serde(default)]
    pub send_through_outbound_tags: Vec<String>,

    pub ufw_cycle_enabled: bool,

    #[serde(default)]
    pub ufw_cycle_rules: Vec<String>,

    pub ufw_cycle_icmp_echo_restrict_enabled: bool,

    #[serde(default = "before_rules_path")]
    pub ufw_before_rules_path: PathBuf,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum IpMethod {
    RoundRobin,
    Random,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum NodeAccess {
    Direct,
    SendThrough,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum IpFallback {
    UseCycleIp,
    Suppress,
}

// *

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Remnawave {
    pub config_profile_uuid: Uuid,
    pub armed_inbounds_tag: Vec<String>,

    #[serde(default)]
    pub cycle_ipv4_hosts_uuid: Vec<Uuid>,

    pub cycle_ipv4_node_uuid: Uuid,
    pub cycle_xray_inbounds: RealityCycle,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RealityCycle {
    pub enabled: bool,
    pub reality_short_id_cycle_enabled: bool,
    pub reality_short_id_bytes: usize,
    pub reality_private_key_cycle_enabled: bool,
    pub reality_sni_cycle_enabled: bool,
    pub reality_sni_cycle_backend: SniBackend,

    #[serde(default)]
    pub reality_sni_domain_candidates: Vec<String>,

    pub reality_sni_subdomain_cycle_method: SniMethod,
    pub reality_sni_subdomain_cycle_words_count: usize,
    pub reality_sni_subdomain_cycle_words_syllables_count: Option<u8>,
    pub reality_sni_subdomain_cycle_words_syllables_range: Option<String>,
    pub reality_sni_subdomain_cycle_words_separators: String,
    pub reality_sni_subdomain_cycle_words_filter_enabled: bool,

    #[serde(default)]
    pub reality_sni_subdomain_cycle_words_filter_excludes: Vec<String>,

    pub reality_sni_subdomain_cycle_hex_bytes: usize,
    pub restart_remnanode_container_enabled: bool,
    pub restart_remnanode_container_name: String,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SniBackend {
    None,
    NginxSniStream,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SniMethod {
    Words,
    Hex,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nginx {
    pub sni_stream_map_path: PathBuf,
    pub reload_action: ReloadAction,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReloadAction {
    Reload,
    Restart,
}

impl ReloadAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reload => "reload",
            Self::Restart => "restart",
        }
    }
}

// *

impl Config {
    /// Ensures a successful result satisfies the invariants used to prepare a cycle.
    pub fn load(path: &Path) -> Result<Self> {
        let contents: String =
            fs::read_to_string(path).wrap_err_with(|| format!("read {}", path.display()))?;

        // TOML parser context can include a source line. Report the position only.
        let config: Self = toml::from_str(&contents).map_err(|error: toml::de::Error| {
            eyre!(
                "invalid configuration in {} at byte {:?}",
                path.display(),
                error.span().map(|span: std::ops::Range<usize>| span.start)
            )
        })?;

        config.validate()?;

        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        let ip: &Ipv4Cycle = &self.networking.cycle_ipv4;
        if ip.enabled {
            ensure!(
                safe_name(&self.networking.interface),
                "invalid networking.interface"
            );
            ensure!(
                !self.remnawave.cycle_ipv4_hosts_uuid.is_empty(),
                "IPv4 cycling requires host UUIDs"
            );
            ensure!(
                unique(&self.remnawave.cycle_ipv4_hosts_uuid),
                "duplicate IPv4 host UUID"
            );
            ensure!(
                !ip.send_through_outbound_tags.is_empty()
                    && ip
                        .send_through_outbound_tags
                        .iter()
                        .all(|tag: &String| !tag.trim().is_empty())
                    && unique(&ip.send_through_outbound_tags),
                "IPv4 cycling requires explicit, unique send_through_outbound_tags"
            );

            if ip.node_access == NodeAccess::SendThrough {
                ensure!(
                    ip.reserved_send_through_ipv4.is_some_and(usable_ipv4),
                    "send-through mode requires a usable reserved IPv4"
                );
            }

            if let Some(reserved) = ip.reserved_send_through_ipv4 {
                ensure!(usable_ipv4(reserved), "invalid reserved send-through IPv4");
            }

            if ip.ufw_cycle_enabled {
                ensure!(
                    !ip.ufw_cycle_rules.is_empty() && unique(&ip.ufw_cycle_rules),
                    "UFW requires unique rule templates"
                );
            }

            if ip.ufw_cycle_icmp_echo_restrict_enabled {
                ensure!(
                    linux_absolute(&ip.ufw_before_rules_path),
                    "UFW before.rules path must be absolute"
                );
            }
        }

        // *

        let r: &RealityCycle = &self.remnawave.cycle_xray_inbounds;
        if r.enabled {
            let tags: &[String] = &self.remnawave.armed_inbounds_tag;

            ensure!(
                !tags.is_empty()
                    && unique(tags)
                    && tags.iter().all(|tag: &String| !tag.trim().is_empty()),
                "REALITY rotation requires unique, nonempty inbound tags"
            );

            if r.reality_short_id_cycle_enabled {
                ensure!(
                    (1..=8).contains(&r.reality_short_id_bytes),
                    "short ID needs 1 to 8 bytes"
                );
            }

            if r.reality_sni_cycle_enabled {
                ensure!(
                    !r.reality_sni_domain_candidates.is_empty()
                        && r.reality_sni_domain_candidates
                            .iter()
                            .all(|name: &String| dns_name(name) && name.contains('.')),
                    "SNI rotation requires valid DNS domain candidates"
                );

                match r.reality_sni_subdomain_cycle_method {
                    SniMethod::Hex => ensure!(
                        (1..=31).contains(&r.reality_sni_subdomain_cycle_hex_bytes)
                            && r.reality_sni_domain_candidates
                                .iter()
                                .all(
                                    |domain: &String| 2 * r.reality_sni_subdomain_cycle_hex_bytes
                                        + domain.len()
                                        < 253
                                ),
                        "hex SNI must fit in a DNS name and use 1 to 31 bytes"
                    ),
                    SniMethod::Words => {
                        ensure!(
                            (1..=8).contains(&r.reality_sni_subdomain_cycle_words_count),
                            "SNI needs 1 to 8 words"
                        );
                        r.syllables()?;
                        ensure!(
                            r.reality_sni_subdomain_cycle_words_separators
                                .chars()
                                .all(|c: char| matches!(c, '-' | '.') || c.is_ascii_whitespace()),
                            "SNI word separators must be hyphen, period or whitespace"
                        );
                    }
                }

                if r.reality_sni_cycle_backend == SniBackend::NginxSniStream {
                    ensure!(
                        linux_absolute(&self.nginx.sni_stream_map_path),
                        "nginx map path must be absolute"
                    );
                }
            }

            if r.restart_remnanode_container_enabled {
                ensure!(
                    safe_name(&r.restart_remnanode_container_name),
                    "invalid Docker container name"
                );
            }
        }

        Ok(())
    }
}

impl RealityCycle {
    pub fn syllables(&self) -> Result<std::ops::RangeInclusive<u8>> {
        let (min, max): (u8, u8) = match (
            self.reality_sni_subdomain_cycle_words_syllables_count,
            self.reality_sni_subdomain_cycle_words_syllables_range
                .as_deref(),
        ) {
            (Some(count), None) => (count, count),

            (None, Some(range)) => {
                let (min, max): (&str, &str) = range
                    .split_once('-')
                    .ok_or_else(|| eyre!("syllable range must be min-max"))?;

                (
                    min.parse()
                        .map_err(|_| eyre!("invalid lower syllable bound"))?,
                    max.parse()
                        .map_err(|_| eyre!("invalid upper syllable bound"))?,
                )
            }

            (None, None) => (1, 5),

            _ => return Err(eyre!("choose either a syllable count or a range")),
        };

        ensure!(
            1 <= min && min <= max && max <= 5,
            "syllable bounds must be ordered within 1 to 5"
        );

        Ok(min..=max)
    }
}

// *

pub struct Environment {
    values: HashMap<String, String>,
}

impl Environment {
    pub fn load(env_file: Option<&Path>) -> Result<Self> {
        let mut values: HashMap<String, String> = HashMap::new();

        if let Some(path) = env_file {
            let entries: dotenvy::Iter<fs::File> = dotenvy::from_path_iter(path)
                .map_err(|_| eyre!("cannot open environment file {}", path.display()))?;

            for entry in entries {
                let (key, value): (String, String) = entry
                    .map_err(|_| eyre!("invalid entry in environment file {}", path.display()))?;
                values.insert(key, value);
            }
        }

        Ok(Self { values })
    }

    fn get(&self, key: &str) -> Option<String> {
        env::var(key).ok().or_else(|| self.values.get(key).cloned())
    }

    pub fn log_level(&self) -> Result<log::LevelFilter> {
        let Some(value) = self.get("LOG_LEVEL") else {
            return Ok(log::LevelFilter::Trace);
        };

        value.trim().parse().map_err(|_| {
            eyre!("invalid LOG_LEVEL (expected off, error, warn, info, debug, or trace)")
        })
    }
}

// *

pub struct ApiSettings {
    pub base: reqwest::Url,
    pub token: String,
    pub watchdog: Duration,
}

impl ApiSettings {
    pub fn load(environment: &Environment) -> Result<Self> {
        let base: String = environment
            .get("REMNAWAVE_API_BASE")
            .ok_or_else(|| eyre!("REMNAWAVE_API_BASE is required"))?;

        let mut base: reqwest::Url =
            reqwest::Url::parse(&base).map_err(|_| eyre!("invalid REMNAWAVE_API_BASE"))?;

        let loopback: bool = base.host_str().is_some_and(|host: &str| {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip: std::net::IpAddr| ip.is_loopback())
        });

        ensure!(
            (base.scheme() == "https" || (base.scheme() == "http" && loopback))
                && base.host().is_some()
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none()
                && base.path().trim_end_matches('/').ends_with("/api"),
            "API base must end in /api and use HTTPS or loopback HTTP"
        );

        let path: String = format!("{}/", base.path().trim_end_matches('/'));
        base.set_path(&path);

        // *

        let token: String = environment
            .get("REMNAWAVE_API_TOKEN")
            .filter(|token: &String| !token.trim().is_empty())
            .ok_or_else(|| eyre!("REMNAWAVE_API_TOKEN is required"))?;

        ensure!(
            token.bytes().all(|byte: u8| byte.is_ascii_graphic()),
            "invalid API bearer token"
        );

        let watchdog: Duration = positive_duration(
            &environment
                .get("REMNAWAVE_API_WATCHDOG")
                .unwrap_or_else(|| "5m".into()),
        )
        .wrap_err("invalid REMNAWAVE_API_WATCHDOG")?;

        // *

        Ok(Self {
            base,
            token,
            watchdog,
        })
    }
}

// *

fn duration<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    positive_duration(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

fn positive_duration(input: &str) -> Result<Duration> {
    let duration: Duration =
        parse_duration(input).ok_or_else(|| eyre!("expected a duration such as 4h or 5m"))?;

    // *

    ensure!(
        duration >= Duration::from_secs(1) && duration <= Duration::from_secs(366 * 86400),
        "duration must be between one second and 366 days"
    );

    Ok(duration)
}

fn parse_duration(mut input: &str) -> Option<Duration> {
    if input == "0" {
        return Some(Duration::ZERO);
    }

    input = input.trim();
    let mut total: Duration = Duration::ZERO;

    loop {
        let unit_start: usize = input.find(|ch: char| ch.is_ascii_alphabetic() || ch == 'µ')?;
        let (number, unit_and_rest) = input.split_at(unit_start);
        let unit_end: usize = unit_and_rest
            .find(|ch: char| !ch.is_ascii_alphabetic() && ch != 'µ')
            .unwrap_or(unit_and_rest.len());
        let (unit, rest) = unit_and_rest.split_at(unit_end);

        // Keep the fixed-length units used by existing configuration files.
        let unit: Duration = match unit {
            "nanos" | "nsec" | "ns" => Duration::from_nanos(1),
            "usec" | "us" | "µs" => Duration::from_micros(1),
            "millis" | "msec" | "ms" => Duration::from_millis(1),
            "seconds" | "second" | "secs" | "sec" | "s" => Duration::from_secs(1),
            "minutes" | "minute" | "min" | "mins" | "m" => Duration::from_secs(60),
            "hours" | "hour" | "hr" | "hrs" | "h" => Duration::from_secs(3_600),
            "days" | "day" | "d" => Duration::from_secs(86_400),
            "weeks" | "week" | "wk" | "wks" | "w" => Duration::from_secs(604_800),
            "months" | "month" | "M" => Duration::from_secs(2_630_016),
            "years" | "year" | "yr" | "yrs" | "y" => Duration::from_secs(31_557_600),
            _ => return None,
        };

        let number: String = number
            .chars()
            .filter(|ch: &char| !ch.is_whitespace())
            .collect();
        let (whole, fraction) = number
            .split_once('.')
            .map_or((number.as_str(), None), |(whole, fraction)| {
                (whole, Some(fraction))
            });
        let whole: u64 = parse_digits(whole)?;

        let seconds: u64 = whole.checked_mul(unit.as_secs())?;
        let nanos: u64 = whole.checked_mul(u64::from(unit.subsec_nanos()))?;
        total = total.checked_add(Duration::from_secs(seconds))?;
        total = total.checked_add(Duration::from_nanos(nanos))?;

        if let Some(fraction) = fraction {
            if unit == Duration::from_nanos(1) {
                return None;
            }

            let numerator: u64 = parse_digits(fraction)?;
            let denominator: u64 = 10_u64.checked_pow(u32::try_from(fraction.len()).ok()?)?;

            // The previous parser required exact fractions and whole seconds for hours and up.
            let (scale, from_units): (u64, fn(u64) -> Duration) = if unit.as_secs() >= 3_600 {
                (unit.as_secs(), Duration::from_secs)
            } else {
                (u64::try_from(unit.as_nanos()).ok()?, Duration::from_nanos)
            };
            let scaled: u64 = numerator.checked_mul(scale)?;

            if !scaled.is_multiple_of(denominator) {
                return None;
            }

            total = total.checked_add(from_units(scaled / denominator))?;
        }

        input = rest.trim_start();

        if input.is_empty() {
            return Some(total);
        }
    }
}

fn parse_digits(number: &str) -> Option<u64> {
    if number.bytes().all(|byte: u8| byte.is_ascii_digit()) {
        return number.parse().ok();
    }

    None
}

// *

pub fn dns_name(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').all(|label: &str| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte: u8| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

pub fn usable_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && ip.octets()[0] != 0
        && ip.octets()[0] < 240
}

fn safe_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

fn unique<T: Eq + std::hash::Hash>(entries: &[T]) -> bool {
    entries.iter().collect::<HashSet<_>>().len() == entries.len()
}

fn before_rules_path() -> PathBuf {
    "/etc/ufw/before.rules".into()
}

fn linux_absolute(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|path: &str| path.starts_with('/') && !path.contains('\\'))
}

// *

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_durations_preserve_legacy_units_and_fractions() {
        for (input, expected) in [
            ("4h", Duration::from_hours(4)),
            ("5m", Duration::from_mins(5)),
            (" 2sec 1.5 hours 3s 12µs ", Duration::new(5_405, 12_000)),
            ("1M2w", Duration::from_secs(3_839_616)),
            ("1year", Duration::from_secs(31_557_600)),
            ("366days", Duration::from_hours(366 * 24)),
        ] {
            assert_eq!(positive_duration(input).unwrap(), expected, "{input}");
        }
    }

    #[test]
    fn configured_durations_reject_invalid_or_out_of_range_values() {
        for input in [
            "",
            "0",
            "999ms",
            "367d",
            "366d 1ns",
            "1.1ns 1s",
            "1.0001h",
            "1.s",
            "-1h",
            "1h +2m",
            "1mo",
            "18446744073709551616s",
        ] {
            assert!(positive_duration(input).is_err(), "{input}");
        }
    }
}
