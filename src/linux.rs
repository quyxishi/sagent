use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    net::Ipv4Addr,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    time::Duration,
};

use eyre::{Result, WrapErr, ensure, eyre};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use wait_timeout::ChildExt;

use crate::config::{dns_name, usable_ipv4};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Requires already separated arguments. Runs with the system tool path and a clean environment.
pub fn command(program: &str, args: &[&str]) -> Result<String> {
    let mut output: File = tempfile::tempfile()?;
    let mut child: std::process::Child = Command::new(program)
        .args(args)
        .env_clear()
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .spawn()
        .wrap_err_with(|| format!("start {program}"))?;

    let Some(status): Option<ExitStatus> = child.wait_timeout(COMMAND_TIMEOUT)? else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(eyre!("{program} timed out"));
    };

    ensure!(
        status.success(),
        "{program} {} failed ({})",
        args.first().copied().unwrap_or_default(),
        status
            .code()
            .or_else(|| status.signal())
            .unwrap_or_default()
    );

    // *

    output.rewind()?;
    let mut text: String = String::new();
    output.take(4 * 1024 * 1024 + 1).read_to_string(&mut text)?;

    ensure!(
        text.len() <= 4 * 1024 * 1024,
        "{program} output exceeded its limit"
    );

    Ok(text)
}

// *

pub fn local_ipv4(interface: &str) -> Result<Vec<Ipv4Addr>> {
    #[derive(Deserialize)]
    struct Link {
        #[serde(default)]
        addr_info: Vec<Address>,
    }

    #[derive(Deserialize)]
    struct Address {
        local: Option<Ipv4Addr>,

        #[serde(default)]
        valid_life_time: Option<u64>,

        #[serde(default)]
        preferred_life_time: Option<u64>,

        #[serde(default)]
        flags: Vec<String>,
    }

    let output: String = command(
        "ip",
        &[
            "-j", "-4", "address", "show", "dev", interface, "scope", "global",
        ],
    )?;

    let links: Vec<Link> =
        serde_json::from_str(&output).wrap_err("decode interface IPv4 addresses")?;

    ensure!(
        links.len() == 1,
        "ip returned an unexpected interface list for {interface}"
    );

    let mut addresses: Vec<Ipv4Addr> = links
        .into_iter()
        .flat_map(|link: Link| link.addr_info)
        .filter(|address: &Address| {
            address.valid_life_time != Some(0)
                && address.preferred_life_time != Some(0)
                && !address.flags.iter().any(|flag: &String| {
                    matches!(flag.as_str(), "tentative" | "dadfailed" | "deprecated")
                })
        })
        .filter_map(|address: Address| address.local.filter(|ip: &Ipv4Addr| usable_ipv4(*ip)))
        .collect();

    addresses.sort_unstable();
    addresses.dedup();

    Ok(addresses)
}

pub fn local_matches(name: &str, addresses: &[Ipv4Addr]) -> Vec<Ipv4Addr> {
    if let Ok(ip) = name.parse::<Ipv4Addr>() {
        return addresses.contains(&ip).then_some(ip).into_iter().collect();
    }

    let name: &str = name.trim_end_matches('.');
    if !dns_name(name) {
        return Vec::new();
    }

    let Ok(output): Result<String> = command("getent", &["ahostsv4", "--", name]) else {
        return Vec::new();
    };
    let found: HashSet<Ipv4Addr> = output
        .lines()
        .filter_map(|line: &str| line.split_whitespace().next()?.parse().ok())
        .collect();

    addresses
        .iter()
        .copied()
        .filter(|ip: &Ipv4Addr| found.contains(ip))
        .collect()
}

// *

/// Ensures the returning path resolves to an existing regular file that can be atomically replaced.
pub fn managed_file(path: &Path) -> Result<(PathBuf, String)> {
    let path: PathBuf = path
        .canonicalize()
        .wrap_err_with(|| format!("resolve {}", path.display()))?;
    let parent: &Path = path
        .parent()
        .ok_or_else(|| eyre!("managed file needs a parent directory"))?;
    let metadata: fs::Metadata = fs::symlink_metadata(&path)?;

    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "managed path must be a regular, single-link file: {}",
        path.display()
    );

    for ancestor in parent.ancestors() {
        let metadata: fs::Metadata = fs::metadata(ancestor)?;
        ensure!(
            metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
            "managed path needs root-owned directories without group/world write: {}",
            ancestor.display()
        );
    }

    ensure!(
        metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
        "managed file must be root-owned without group/world write: {}",
        path.display()
    );

    // *

    OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .wrap_err_with(|| format!("open {} read/write", path.display()))?;

    // Confirm the directory supports creating the temporary file used for atomic replacement.
    let _probe: NamedTempFile = NamedTempFile::new_in(parent)
        .wrap_err_with(|| format!("verify write access in {}", parent.display()))?;

    let contents: String =
        fs::read_to_string(&path).wrap_err_with(|| format!("read {}", path.display()))?;

    Ok((path, contents))
}

pub fn nginx_check(map_path: &Path) -> Result<()> {
    let output: String = command("nginx", &["-T"])?;
    let included: bool = output
        .lines()
        .filter_map(|line: &str| {
            line.strip_prefix("# configuration file ")?
                .strip_suffix(':')
        })
        .any(|path: &str| {
            Path::new(path)
                .canonicalize()
                .is_ok_and(|path: PathBuf| path == map_path)
        });

    ensure!(included, "nginx does not include the configured SNI map");
    nginx_service(NginxAction::Status)
}

pub enum NginxAction {
    Status,
    Reload,
    Restart,
}

impl NginxAction {
    fn invocation(&self, openrc: bool) -> (&'static str, &'static [&'static str]) {
        match (openrc, self) {
            (true, Self::Status) => ("rc-service", &["nginx", "status"]),
            (true, Self::Reload) => ("rc-service", &["nginx", "reload"]),
            (true, Self::Restart) => ("rc-service", &["nginx", "restart"]),
            (false, Self::Status) => ("systemctl", &["is-active", "--quiet", "nginx.service"]),
            (false, Self::Reload) => ("systemctl", &["reload", "nginx.service"]),
            (false, Self::Restart) => ("systemctl", &["restart", "nginx.service"]),
        }
    }
}

pub fn nginx_service(action: NginxAction) -> Result<()> {
    let openrc: bool =
        !Path::new("/run/systemd/system").is_dir() && Path::new("/run/openrc/softlevel").is_file();
    let (program, args) = action.invocation(openrc);
    command(program, args)?;

    Ok(())
}

pub fn write_atomic(path: &Path, contents: &[u8], preserve: Option<&fs::Metadata>) -> Result<()> {
    let parent: &Path = path
        .parent()
        .ok_or_else(|| eyre!("file needs a parent directory"))?;
    let mut staging: NamedTempFile = NamedTempFile::new_in(parent)?;
    staging.write_all(contents)?;

    if let Some(metadata) = preserve {
        std::os::unix::fs::fchown(
            staging.as_file(),
            Some(metadata.uid()),
            Some(metadata.gid()),
        )?;
        staging
            .as_file()
            .set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o777))?;
    }

    staging.as_file().sync_all()?;
    staging
        .persist(path)
        .map_err(|error: tempfile::PersistError| error.error)?;
    File::open(parent)?.sync_all()?;

    Ok(())
}

// *

pub fn docker_check(container: &str) -> Result<()> {
    let state: String = docker(&[
        "inspect",
        "--type",
        "container",
        "--format",
        "{{.State.Running}}",
        "--",
        container,
    ])?;

    ensure!(
        state.trim() == "true",
        "configured Remnawave node container is not running"
    );

    Ok(())
}

pub fn docker(args: &[&str]) -> Result<String> {
    let mut rootful: Vec<&str> = vec!["--host", "unix:///var/run/docker.sock"];
    rootful.extend_from_slice(args);
    command("docker", &rootful)
}

// *

pub fn nginx_names(contents: &str) -> HashSet<String> {
    contents
        .lines()
        .filter_map(map_row)
        .map(|(name, _): (&str, &str)| name.to_ascii_lowercase())
        .collect()
}

/// Requires literal nginx map entries for the old names.
/// Ensures each replacement preserves its existing upstream and surrounding bytes.
pub fn rewrite_map(
    contents: &str,
    by_tag: &HashMap<String, HashMap<String, String>>,
) -> Result<(String, String)> {
    let mut changes: HashMap<&str, &str> = HashMap::new();
    for entries in by_tag.values() {
        for (old, new) in entries {
            ensure!(
                changes.insert(old.as_str(), new.as_str()).is_none(),
                "multiple armed inbounds share an SNI in the nginx map"
            );
        }
    }

    // *

    let mut found: HashSet<String> = HashSet::new();
    let mut overlap: String = String::with_capacity(contents.len());
    let mut rewritten: String = String::with_capacity(contents.len());
    for line in contents.split_inclusive('\n') {
        if let Some((name, _)) = map_row(line)
            && let Some(replacement) = changes.get(name.to_ascii_lowercase().as_str())
        {
            ensure!(
                found.insert(name.to_ascii_lowercase()),
                "duplicate armed SNI entry in nginx map"
            );

            let offset: usize = line.len() - line.trim_start().len();
            let updated: String = format!(
                "{}{}{}",
                &line[..offset],
                replacement,
                &line[offset + name.len()..]
            );
            overlap.push_str(line);
            if !line.ends_with('\n') {
                overlap.push('\n');
            }
            overlap.push_str(&updated);
            rewritten.push_str(&updated);
        } else {
            overlap.push_str(line);
            rewritten.push_str(line);
        }
    }

    ensure!(
        found.len() == changes.len(),
        "nginx map is missing one or more current REALITY server names"
    );

    Ok((overlap, rewritten))
}

fn map_row(line: &str) -> Option<(&str, &str)> {
    let line: &str = line.split('#').next()?.trim().strip_suffix(';')?;
    let mut tokens: std::str::SplitWhitespace<'_> = line.split_whitespace();
    let name: &str = tokens.next()?;
    let upstream: &str = tokens.next()?;
    (name.contains('.') && dns_name(name) && tokens.next().is_none()).then_some((name, upstream))
}

// *

/// Ensures the one standard IPv4 ICMP echo-accept rule is restricted to the selected host address.
pub fn restrict_echo(contents: &str, ip: Ipv4Addr) -> Result<String> {
    let mut result: String = String::with_capacity(contents.len());
    let mut matches: i32 = 0;
    for line in contents.split_inclusive('\n') {
        let trimmed: &str = line.trim();
        let body: &str = trimmed.split('#').next().unwrap_or_default().trim_end();
        let tokens: Vec<&str> = body.split_whitespace().collect();

        if tokens.starts_with(&["-A", "ufw-before-input"])
            && tokens.windows(2).any(|pair: &[&str]| {
                pair == ["--icmp-type", "echo-request"] || pair == ["--icmp-type", "8"]
            })
            && tokens
                .windows(2)
                .any(|pair: &[&str]| pair == ["-j", "ACCEPT"])
        {
            matches += 1;
            let mut rule: Vec<&str> = tokens;
            let destinations: Vec<usize> = rule
                .iter()
                .enumerate()
                .filter(|(_, token): &(usize, &&str)| matches!(**token, "-d" | "--destination"))
                .map(|(i, _): (usize, &&str)| i)
                .collect();
            let address: String = ip.to_string();

            ensure!(
                destinations.len() < 2,
                "ICMP echo rule has multiple destinations"
            );

            if let Some(&i) = destinations.first() {
                ensure!(
                    i > 0
                        && rule[i - 1] != "!"
                        && rule.get(i + 1).is_some_and(|s: &&str| !s.starts_with('-')),
                    "invalid or negated ICMP echo destination"
                );
                rule[i + 1] = &address;
            } else {
                let i: usize = rule
                    .iter()
                    .position(|token: &&str| *token == "-j")
                    .ok_or_else(|| eyre!("missing ICMP jump target"))?;
                rule.splice(i..i, ["-d", &address]);
            }

            let offset: usize = line.len() - line.trim_start().len();
            result.push_str(&line[..offset]);
            result.push_str(&rule.join(" "));
            result.push_str(&line[offset + body.len()..]);
        } else {
            result.push_str(line);
        }
    }

    ensure!(
        matches == 1,
        "expected exactly one IPv4 ICMP echo-request ACCEPT rule in UFW before.rules"
    );

    Ok(result)
}

// UFW normalizes optional clauses when it prints user rules. Compare rule semantics
// without the annotation, which UFW may update independently of the filter rule.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct UfwRule {
    action: String,
    logging: Option<String>,
    protocol: String,
    source: String,
    destination: Ipv4Addr,
    port: u16,
    comment: Option<String>,
}

impl UfwRule {
    pub(crate) fn log_details(&self) -> (String, Vec<(&'static str, String)>) {
        let protocol: String = self.protocol.to_ascii_uppercase();
        let source: &str = if self.source == "any" {
            "any source"
        } else {
            &self.source
        };

        (
            format!(
                "{} {protocol} from {source} to {}:{}",
                self.action, self.destination, self.port
            ),
            vec![
                ("action", self.action.clone()),
                ("protocol", self.protocol.clone()),
                ("source", self.source.clone()),
                ("destination", self.destination.to_string()),
                ("port", self.port.to_string()),
            ],
        )
    }

    pub fn from_template(template: &str, ip: Ipv4Addr) -> Result<Self> {
        let mut tokens: Vec<String> =
            shell_words::split(template).map_err(|_| eyre!("invalid UFW rule template quoting"))?;
        let position: usize = tokens
            .windows(2)
            .position(|pair: &[String]| pair == ["to", "{cycle_ipv4}"])
            .ok_or_else(|| eyre!("UFW rule template must use to {{cycle_ipv4}}"))?;

        tokens[position + 1] = ip.to_string();

        Self::parse(&tokens).ok_or_else(|| {
            eyre!(
                "UFW template must specify an inbound allow, limit, deny or reject, TCP/UDP and one numeric destination port"
            )
        })
    }

    fn parse(tokens: &[String]) -> Option<Self> {
        let [action, rest @ ..]: &[String] = tokens else {
            return None;
        };
        if !matches!(action.as_str(), "allow" | "limit" | "deny" | "reject") {
            return None;
        }

        let mut rest: &[String] = rest;
        if rest.first().is_some_and(|token: &String| token == "in") {
            rest = &rest[1..];
        }

        let logging: Option<String> = if let Some(token) = rest
            .first()
            .filter(|token: &&String| matches!(token.as_str(), "log" | "log-all"))
        {
            rest = &rest[1..];
            Some(token.clone())
        } else {
            None
        };

        let mut source: Option<String> = None;
        let mut destination: Option<Ipv4Addr> = None;
        let mut port: Option<u16> = None;
        let mut protocol: Option<&str> = None;
        let mut comment: Option<String> = None;

        while let [keyword, operand, tail @ ..] = rest {
            match keyword.as_str() {
                "proto" if protocol.is_none() && matches!(operand.as_str(), "tcp" | "udp") => {
                    protocol = Some(operand.as_str())
                }
                "from" if source.is_none() => source = Some(normalize_source(operand)?),
                "to" if destination.is_none() => {
                    destination = Some(
                        operand
                            .strip_suffix("/32")
                            .unwrap_or(operand)
                            .parse()
                            .ok()?,
                    )
                }
                "port" if destination.is_some() && port.is_none() => {
                    port = Some(operand.parse().ok().filter(|port: &u16| *port > 0)?)
                }
                "comment"
                    if tail.is_empty()
                        && !operand.is_empty()
                        && !operand.contains(['\n', '\r', '\0']) =>
                {
                    comment = Some(operand.clone())
                }
                _ => return None,
            }
            rest = tail;
        }

        if !rest.is_empty() {
            return None;
        }

        Some(Self {
            action: action.clone(),
            logging,
            protocol: protocol?.into(),
            source: source.unwrap_or_else(|| "any".into()),
            destination: destination?,
            port: port?,
            comment,
        })
    }

    pub fn present(&self, rules: &[Self]) -> bool {
        rules.iter().any(|rule: &UfwRule| {
            self.same_filter(rule) && rule.action == self.action && rule.logging == self.logging
        })
    }

    fn same_filter(&self, rule: &Self) -> bool {
        rule.protocol == self.protocol
            && rule.source == self.source
            && rule.destination == self.destination
            && rule.port == self.port
    }

    pub fn ensure_additive(&self, rules: &[Self]) -> Result<()> {
        ensure!(
            !rules.iter().any(|rule: &UfwRule| self.same_filter(rule)
                && (self.action != rule.action || self.logging != rule.logging)),
            "a UFW rule for the same address, protocol and port has a different action or logging mode"
        );

        Ok(())
    }

    pub fn change(&self, add: bool, dry_run: bool) -> Result<()> {
        let ip: String = self.destination.to_string();
        let port: String = self.port.to_string();
        let mut args: Vec<&str> = Vec::new();

        if dry_run {
            args.push("--dry-run");
        }
        if !add {
            args.extend(["--force", "delete"]);
        }

        args.push(&self.action);
        if let Some(logging) = &self.logging {
            args.push(logging);
        }

        args.extend([
            "proto",
            &self.protocol,
            "from",
            &self.source,
            "to",
            &ip,
            "port",
            &port,
        ]);

        if add && let Some(comment) = &self.comment {
            args.extend(["comment", comment]);
        }

        command("ufw", &args)?;

        Ok(())
    }
}

fn normalize_source(source: &str) -> Option<String> {
    if matches!(source, "any" | "0.0.0.0/0") {
        return Some("any".into());
    }

    let (address, prefix): (&str, &str) = source.split_once('/').unwrap_or((source, "32"));
    let address: Ipv4Addr = address.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;

    match prefix {
        0 => Some("any".into()),
        1..=31 => Some(format!(
            "{}/{}",
            Ipv4Addr::from(u32::from(address) & (u32::MAX << (32 - prefix))),
            prefix
        )),
        32 => Some(address.to_string()),
        _ => None,
    }
}

pub fn ufw_rules() -> Result<Vec<UfwRule>> {
    let status: String = command("ufw", &["status"])?;
    ensure!(
        status
            .lines()
            .next()
            .is_some_and(|line: &str| line.trim() == "Status: active"),
        "UFW must be active"
    );

    let output: String = command("ufw", &["show", "added"])?;
    output
        .lines()
        .filter_map(|line: &str| line.trim().strip_prefix("ufw "))
        .map(parse_ufw_listing)
        .filter_map(|result: Result<Option<UfwRule>>| result.transpose())
        .collect()
}

fn parse_ufw_listing(line: &str) -> Result<Option<UfwRule>> {
    // UFW prints comments inside literal single quotes, without escaping apostrophes.
    let (body, comment): (&str, Option<&str>) = line
        .split_once(" comment '")
        .and_then(|(body, comment): (&str, &str)| {
            comment
                .strip_suffix('\'')
                .map(|comment: &str| (body, Some(comment)))
        })
        .unwrap_or((line, None));

    let mut tokens: Vec<String> =
        shell_words::split(body).map_err(|_| eyre!("could not decode UFW rule listing"))?;

    if let Some(comment) = comment {
        tokens.extend(["comment".into(), comment.into()]);
    }

    Ok(UfwRule::parse(&tokens))
}

// *

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nginx_commands_follow_the_service_manager() {
        for (action, name) in [
            (NginxAction::Status, "status"),
            (NginxAction::Reload, "reload"),
            (NginxAction::Restart, "restart"),
        ] {
            let (program, args) = action.invocation(true);

            assert_eq!(program, "rc-service");
            assert_eq!(args, ["nginx", name]);

            let (program, args) = action.invocation(false);

            assert_eq!(program, "systemctl");
            if name == "status" {
                assert_eq!(args, ["is-active", "--quiet", "nginx.service"]);
            } else {
                assert_eq!(args, [name, "nginx.service"]);
            }
        }
    }

    #[test]
    fn nginx_rotation_preserves_upstreams_comments_and_unrelated_entries() -> Result<()> {
        let contents: &str =
            "  old.example.net backend0; # comment\r\nuntouched.example.net backend1;\r\n";
        let changes: HashMap<String, HashMap<String, String>> = HashMap::from([(
            "inbound".into(),
            HashMap::from([("old.example.net".into(), "new.example.net".into())]),
        )]);

        let (overlap, final_map): (String, String) = rewrite_map(contents, &changes)?;

        assert!(
            overlap.contains("old.example.net backend0;")
                && overlap.contains("new.example.net backend0;")
        );
        assert_eq!(
            final_map,
            "  new.example.net backend0; # comment\r\nuntouched.example.net backend1;\r\n"
        );

        assert!(rewrite_map("untouched.example.net backend1;", &changes).is_err());

        Ok(())
    }

    #[test]
    fn ufw_icmp_restricts_rule_with_or_without_a_destination() -> Result<()> {
        let rule: &str = "-A ufw-before-input -p icmp --icmp-type echo-request";
        let ip: Ipv4Addr = "192.0.2.4".parse()?;

        for destination in ["", " -d 192.0.2.8/32", " --destination 192.0.2.8"] {
            let contents: String =
                format!("*filter\n  {rule}{destination} -j ACCEPT # keep\nCOMMIT");

            let updated: String = restrict_echo(&contents, ip)?;

            assert!(updated.contains("192.0.2.4 -j ACCEPT # keep"), "{updated}");
            assert!(!updated.contains("192.0.2.8"));
            assert_eq!(restrict_echo(&updated, ip)?, updated);
        }

        assert!(restrict_echo(&format!("{rule} ! -d 192.0.2.8 -j ACCEPT"), ip).is_err());

        Ok(())
    }

    #[test]
    fn ufw_recognizes_equivalent_existing_rule_with_comment() -> Result<()> {
        let ip: Ipv4Addr = "192.0.2.4".parse()?;
        let rule: UfwRule = UfwRule::from_template(
            "allow proto tcp from 192.0.2.6 to {cycle_ipv4} port 443",
            ip,
        )?;

        let shown: Vec<String> = shell_words::split(
            "allow from 192.0.2.6/32 to 192.0.2.4/32 port 443 proto tcp comment 'TLS'",
        )?;
        let persisted: UfwRule =
            UfwRule::parse(&shown).ok_or_else(|| eyre!("failed to parse persisted rule"))?;

        assert!(rule.present(&[persisted]));

        let existing: UfwRule = parse_ufw_listing(
            "deny log from 192.0.2.6 to 192.0.2.4 port 443 proto tcp comment 'operator's rule'",
        )?
        .ok_or_else(|| eyre!("failed to parse existing logged rule"))?;

        assert!(rule.ensure_additive(&[existing]).is_err());
        assert!(
            UfwRule::from_template("delete allow proto tcp to {cycle_ipv4} port 443", ip).is_err()
        );

        Ok(())
    }
}
