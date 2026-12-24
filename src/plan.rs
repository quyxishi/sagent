use std::{
    collections::{HashMap, HashSet},
    net::Ipv4Addr,
    path::PathBuf,
    time::Duration,
};

use eyre::{Result, ensure, eyre};
use rand::seq::IndexedRandom;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    api::{Host, HostInbound, Inbound, Snapshot},
    config::{Config, IpFallback, IpMethod, Ipv4Cycle, NodeAccess, RealityCycle, SniBackend},
    linux::{self, UfwRule},
    reality,
};

pub const NODE_TIMEOUT: Duration = Duration::from_secs(180);

pub enum StepEvent<'a> {
    Planned,
    Started,
    Completed(Duration),
    Failed(&'a eyre::Report),
}

// *

#[derive(Deserialize, Serialize)]
pub struct Change<T> {
    pub before: T,
    pub after: T,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub enum Resource {
    Profile,
    Host,
    Node,
}

impl Resource {
    pub fn path(self) -> &'static str {
        match self {
            Self::Profile => "config-profiles",
            Self::Host => "hosts",
            Self::Node => "nodes",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::Host => "host",
            Self::Node => "node",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub enum FileReload {
    Nginx { restart: bool },
    Ufw,
}

#[derive(Deserialize, Serialize)]
pub enum Step {
    Api {
        resource: Resource,
        uuid: Uuid,
        fields: Change<Value>,
    },
    File {
        path: PathBuf,
        contents: Change<String>,
        reload: FileReload,
    },
    Firewall {
        rule: UfwRule,
        add: bool,
    },
    RestartContainer {
        name: String,
    },
    WaitForNode,
}

impl Step {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Api { resource, .. } => resource.label(),
            Self::File {
                reload: FileReload::Nginx { .. },
                ..
            } => "nginx map",
            Self::File {
                reload: FileReload::Ufw,
                ..
            } => "UFW ICMP restriction",
            Self::Firewall { add: true, .. } => "add UFW rule",
            Self::Firewall { add: false, .. } => "remove UFW rule",
            Self::RestartContainer { .. } => "restart Docker container",
            Self::WaitForNode => "wait for Remnawave node",
        }
    }

    fn log_details(&self, plan: &Plan) -> (&'static str, String, Vec<(&'static str, String)>) {
        match self {
            Self::Api {
                resource,
                uuid,
                fields,
            } => {
                let changed: String = fields
                    .after
                    .as_object()
                    .into_iter()
                    .flat_map(|fields| fields.keys().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(",");

                (
                    "remnawave_update",
                    format!("Updating Remnawave {} {uuid} ({changed})", resource.label()),
                    vec![
                        ("resource", resource.label().into()),
                        ("uuid", uuid.to_string()),
                        ("fields", changed),
                    ],
                )
            }

            Self::File { path, reload, .. } => {
                let (operation, description, reload_action) = match reload {
                    FileReload::Nginx { restart: true } => (
                        "nginx_map_update",
                        "Updating nginx SNI map and restarting nginx",
                        "restart",
                    ),
                    FileReload::Nginx { restart: false } => (
                        "nginx_map_update",
                        "Updating nginx SNI map and reloading nginx",
                        "reload",
                    ),
                    FileReload::Ufw => (
                        "ufw_icmp_restrict",
                        "Updating ICMP echo restriction and reloading UFW",
                        "reload",
                    ),
                };

                (
                    operation,
                    description.into(),
                    vec![
                        ("path", path.display().to_string()),
                        ("reload", reload_action.into()),
                    ],
                )
            }

            Self::Firewall { rule, add } => {
                let (action, fields) = rule.log_details();
                if *add {
                    (
                        "ufw_rule_add",
                        format!("Adding UFW rule to {action}"),
                        fields,
                    )
                } else {
                    (
                        "ufw_rule_remove",
                        format!("Removing UFW rule configured to {action}"),
                        fields,
                    )
                }
            }

            Self::RestartContainer { name } => (
                "docker_restart",
                format!("Restarting Docker container {name}"),
                vec![("container", name.clone())],
            ),

            Self::WaitForNode => (
                "node_wait",
                format!("Waiting for Remnawave node {}", plan.node),
                vec![
                    ("node", plan.node.to_string()),
                    ("address", plan.address.clone()),
                    ("timeout_s", NODE_TIMEOUT.as_secs().to_string()),
                ],
            ),
        }
    }
}

// *

#[derive(Deserialize, Serialize)]
pub struct Plan {
    pub node: Uuid,
    pub profile: Uuid,
    pub address: String,
    pub interface: String,
    pub new_ipv4: Option<Ipv4Addr>,
    pub steps: Vec<Step>,
}

struct IpChoice {
    previous: Ipv4Addr,
    next: Ipv4Addr,
    egress: Option<Ipv4Addr>,
}

impl Plan {
    /// Requires a consistent panel snapshot and the enabled local tools/configuration.
    /// Ensures a complete plan can be reviewed and persisted before changing live state.
    pub fn prepare(cfg: &Config, snapshot: Snapshot) -> Result<Self> {
        let network: &Ipv4Cycle = &cfg.networking.cycle_ipv4;
        let rotation: &RealityCycle = &cfg.remnawave.cycle_xray_inbounds;
        let mut profile: Value = snapshot.profile.config.clone();

        let rotating_sni: bool = rotation.enabled && rotation.reality_sni_cycle_enabled;
        let nginx_map: Option<(PathBuf, String)> =
            if rotating_sni && rotation.reality_sni_cycle_backend == SniBackend::NginxSniStream {
                let file: (PathBuf, String) = linux::managed_file(&cfg.nginx.sni_stream_map_path)?;
                linux::nginx_check(&file.0)?;
                Some(file)
            } else {
                None
            };
        let names: HashSet<String> = nginx_map
            .as_ref()
            .map(|(_, contents): &(PathBuf, String)| linux::nginx_names(contents))
            .unwrap_or_default();

        let reality: reality::Rotation = reality::rotate(
            &mut profile,
            &cfg.remnawave.armed_inbounds_tag,
            rotation,
            names,
        )?;

        let restart_container: bool =
            rotation.enabled && rotation.restart_remnanode_container_enabled;
        if restart_container {
            linux::docker_check(&rotation.restart_remnanode_container_name)?;
        }

        // *

        let choice: Option<IpChoice> = if network.enabled {
            select_ip(cfg, &snapshot)?
        } else {
            None
        };

        if let Some(ip) = &choice
            && let Some(egress) = ip.egress
        {
            update_egress(&mut profile, &network.send_through_outbound_tags, egress)?;
        }

        let new_ipv4: Option<Ipv4Addr> = choice.as_ref().map(|ip: &IpChoice| ip.next);
        let new_address: Option<String> = new_ipv4.map(|ip: Ipv4Addr| ip.to_string());
        let address: String = new_address
            .clone()
            .unwrap_or_else(|| snapshot.node.address.clone());

        let mut steps: Vec<Step> = Vec::new();
        let mut cleanup: Vec<Step> = Vec::new();

        // *

        if network.enabled && network.ufw_cycle_enabled {
            let rules: Vec<UfwRule> = linux::ufw_rules()?;
            let ip: Ipv4Addr = new_ipv4.unwrap_or(Ipv4Addr::new(192, 0, 2, 1));
            let mut seen: Vec<UfwRule> = Vec::new();

            for template in &network.ufw_cycle_rules {
                let rule: UfwRule = UfwRule::from_template(template, ip)?;

                rule.ensure_additive(&seen)?;
                ensure!(
                    !rule.present(&seen),
                    "duplicate effective UFW rule template"
                );

                rule.change(true, true)?;

                if let Some(ip) = &choice {
                    rule.ensure_additive(&rules)?;
                    if !rule.present(&rules) {
                        steps.push(Step::Firewall {
                            rule: rule.clone(),
                            add: true,
                        });
                    }

                    let old: UfwRule = UfwRule::from_template(template, ip.previous)?;
                    if let Some(existing) = rules
                        .iter()
                        .find(|rule: &&UfwRule| old.present(std::slice::from_ref(rule)))
                    {
                        cleanup.push(Step::Firewall {
                            rule: existing.clone(),
                            add: false,
                        });
                    }
                }

                seen.push(rule);
            }
        }

        let mut finalize_nginx: Option<Step> = None;
        if let Some((path, before)) = nginx_map {
            validate_unique_map_owners(&snapshot.profile.config, &reality.sni)?;
            let (overlap, after): (String, String) = linux::rewrite_map(&before, &reality.sni)?;

            if before != after {
                let reload: FileReload = FileReload::Nginx {
                    restart: cfg.nginx.reload_action.as_str() == "restart",
                };

                steps.push(Step::File {
                    path: path.clone(),
                    contents: Change {
                        before,
                        after: overlap.clone(),
                    },
                    reload,
                });

                finalize_nginx = Some(Step::File {
                    path,
                    contents: Change {
                        before: overlap,
                        after,
                    },
                    reload,
                });
            }
        }

        // *

        if profile != snapshot.profile.config || new_ipv4.is_some() {
            ensure!(
                snapshot.profile.nodes.len() == 1
                    && snapshot.profile.nodes[0].uuid == snapshot.node.uuid,
                "rotation requires a profile dedicated to the configured node"
            );
            ensure!(
                snapshot.node.is_connected,
                "the configured node must be connected before rotation"
            );
        }

        if profile != snapshot.profile.config {
            steps.push(Step::Api {
                resource: Resource::Profile,
                uuid: snapshot.profile.uuid,
                fields: Change {
                    before: json!({"config": snapshot.profile.config}),
                    after: json!({"config": profile}),
                },
            });
        }

        if let Some(new_address) = &new_address {
            steps.push(Step::Api {
                resource: Resource::Node,
                uuid: snapshot.node.uuid,
                fields: Change {
                    before: json!({"address": snapshot.node.address}),
                    after: json!({"address": new_address}),
                },
            });
        }

        for host in &snapshot.hosts {
            let mut before: Value = json!({});
            let mut after: Value = json!({});

            if let Some(new_address) = &new_address
                && cfg.remnawave.cycle_ipv4_hosts_uuid.contains(&host.uuid)
            {
                ensure!(
                    !host.override_sni_from_address,
                    "host {} derives its SNI from its address",
                    host.uuid
                );

                before["address"] = json!(host.address);
                after["address"] = json!(new_address);
            }

            if let Some(bound) = host.inbound.as_ref().filter(|bound: &&HostInbound| {
                bound.config_profile_uuid == Some(snapshot.profile.uuid)
            }) && let Some(inbound) =
                snapshot.profile.inbounds.iter().find(|inbound: &&Inbound| {
                    Some(inbound.uuid) == bound.config_profile_inbound_uuid
                })
                && let Some(names) = reality.sni.get(&inbound.tag)
            {
                ensure!(
                    !host.override_sni_from_address && !host.keep_sni_blank,
                    "host {} overrides or suppresses SNI; it cannot use the rotated names",
                    host.uuid
                );

                if let Some(old) = host.sni.as_deref().filter(|name: &&str| !name.is_empty()) {
                    let new: &String = names
                        .get(&old.to_ascii_lowercase())
                        .ok_or_else(|| eyre!("host {} has a stale SNI override", host.uuid))?;
                    before["sni"] = json!(old);
                    after["sni"] = json!(new);
                }
            }

            if before != after {
                steps.push(Step::Api {
                    resource: Resource::Host,
                    uuid: host.uuid,
                    fields: Change { before, after },
                });
            }
        }

        // *

        if !steps.is_empty() {
            if restart_container {
                steps.push(Step::RestartContainer {
                    name: rotation.restart_remnanode_container_name.clone(),
                });
            }
            steps.push(Step::WaitForNode);
        }

        steps.extend(finalize_nginx);

        if network.enabled && network.ufw_cycle_icmp_echo_restrict_enabled {
            let (path, before): (PathBuf, String) =
                linux::managed_file(&network.ufw_before_rules_path)?;

            linux::ufw_rules()?;
            let after: String =
                linux::restrict_echo(&before, new_ipv4.unwrap_or(Ipv4Addr::new(192, 0, 2, 1)))?;

            if new_ipv4.is_some() && before != after {
                steps.push(Step::File {
                    path,
                    contents: Change { before, after },
                    reload: FileReload::Ufw,
                });
            }
        }

        steps.extend(cleanup);

        // *

        Ok(Self {
            node: snapshot.node.uuid,
            profile: snapshot.profile.uuid,
            address,
            interface: cfg.networking.interface.clone(),
            new_ipv4,
            steps,
        })
    }

    // *

    pub fn summary(&self) {
        let steps: usize = self.steps.len();
        let profile: Uuid = self.profile;
        let node: Uuid = self.node;

        if let Some(ip) = self.new_ipv4 {
            log::info!(
                event = "rotation_planned", steps, interface = self.interface.as_str(),
                ipv4:% = ip, node:%, profile:%;
                "Planned {steps} steps to rotate {} to {ip}",
                self.interface
            );
        } else if steps == 0 {
            log::info!(
                event = "rotation_planned", steps, node:%, profile:%;
                "No rotation changes planned"
            );
        } else {
            log::info!(
                event = "rotation_planned", steps, node:%, profile:%;
                "Planned {steps} rotation steps for node {node}"
            );
        }

        for index in 0..steps {
            self.log_step(index, "plan", StepEvent::Planned, module_path!());
        }
    }

    pub fn log_step(&self, index: usize, phase: &str, status: StepEvent<'_>, module: &str) {
        use log::Level;

        let step: &Step = &self.steps[index];
        let is_wait: bool = matches!(step, Step::WaitForNode);
        let (operation, description, details) = step.log_details(self);
        let mut extra = None;

        let (event, level, message) = match status {
            StepEvent::Planned => (
                "step_planned",
                Level::Info,
                format!("Planned step ({description})"),
            ),

            StepEvent::Started if phase == "rollback" => (
                "step_started",
                Level::Warn,
                format!("Rolling back step ({description})"),
            ),

            StepEvent::Started => ("step_started", Level::Info, description),

            StepEvent::Completed(elapsed) => {
                extra = Some(("elapsed_ms", elapsed.as_millis().to_string()));
                if is_wait && phase != "rollback" {
                    (
                        "step_completed",
                        Level::Info,
                        format!("Remnawave node ready after {:.1}s", elapsed.as_secs_f64()),
                    )
                } else {
                    (
                        "step_completed",
                        Level::Debug,
                        format!("Completed step ({description})"),
                    )
                }
            }

            StepEvent::Failed(error) => {
                extra = Some(("error", format!("{error:#}")));
                (
                    "step_failed",
                    Level::Error,
                    format!("Step failed during {phase} ({description})"),
                )
            }
        };

        let fields: Vec<(&str, String)> = [
            ("event", event.to_string()),
            ("phase", phase.to_string()),
            ("step", format!("{}/{}", index + 1, self.steps.len())),
            ("operation", operation.to_string()),
        ]
        .into_iter()
        .chain(details)
        .chain(extra)
        .collect();

        log::logger().log(
            &log::Record::builder()
                .level(level)
                .target(module)
                .module_path(Some(module))
                .args(format_args!("{message}"))
                .key_values(&fields)
                .build(),
        );
    }
}

// *

fn select_ip(cfg: &Config, snapshot: &Snapshot) -> Result<Option<IpChoice>> {
    let network: &Ipv4Cycle = &cfg.networking.cycle_ipv4;
    let addresses: Vec<Ipv4Addr> = linux::local_ipv4(&cfg.networking.interface)?;
    let mut resolved: HashMap<&String, Vec<Ipv4Addr>> = HashMap::new();
    let endpoints = std::iter::once(&snapshot.node.address).chain(
        snapshot
            .hosts
            .iter()
            .filter(|host: &&Host| cfg.remnawave.cycle_ipv4_hosts_uuid.contains(&host.uuid))
            .map(|host: &Host| &host.address),
    );

    let mut all_current: HashSet<Ipv4Addr> = HashSet::new();
    for endpoint in endpoints {
        let matches: &mut Vec<Ipv4Addr> = resolved
            .entry(endpoint)
            .or_insert_with(|| linux::local_matches(endpoint, &addresses));

        if matches.len() != 1 {
            log::warn!(
                event = "ipv4_cycle_skipped", reason = "endpoint_resolution",
                endpoint = endpoint.as_str(), interface = cfg.networking.interface.as_str(),
                matched_ipv4s = matches.len();
                "Skipping IPv4 cycle because {endpoint} matches {} addresses on {}",
                matches.len(),
                cfg.networking.interface
            );

            return Ok(None);
        }

        all_current.insert(matches[0]);
    }

    if all_current.len() != 1 {
        log::warn!(
            event = "ipv4_cycle_skipped", reason = "endpoint_address_mismatch",
            interface = cfg.networking.interface.as_str(), distinct_ipv4s = all_current.len();
            "Skipping IPv4 cycle because configured endpoints use {} different IPv4 addresses",
            all_current.len()
        );

        return Ok(None);
    }

    let current: Ipv4Addr = all_current
        .into_iter()
        .next()
        .ok_or_else(|| eyre!("cannot determine the current IPv4"))?;

    for host in &snapshot.hosts {
        if host.inbound.as_ref().is_some_and(|inbound: &HostInbound| {
            inbound.config_profile_uuid == Some(snapshot.profile.uuid)
        }) && !cfg.remnawave.cycle_ipv4_hosts_uuid.contains(&host.uuid)
            && resolved
                .entry(&host.address)
                .or_insert_with(|| linux::local_matches(&host.address, &addresses))
                .contains(&current)
        {
            log::warn!(
                event = "ipv4_cycle_skipped", reason = "shared_address",
                host:% = host.uuid, ipv4:% = current;
                "Skipping IPv4 cycle because host {} also uses {current}",
                host.uuid
            );

            return Ok(None);
        }
    }

    // *

    let candidates: Vec<Ipv4Addr> = addresses
        .iter()
        .copied()
        .filter(|ip: &Ipv4Addr| *ip != current && Some(*ip) != network.reserved_send_through_ipv4)
        .collect();

    let next: Option<&Ipv4Addr> = match network.method {
        IpMethod::RoundRobin => candidates
            .iter()
            .find(|ip: &&Ipv4Addr| **ip > current)
            .or_else(|| candidates.first()),
        IpMethod::Random => candidates.choose(&mut rand::rng()),
    };

    let Some(&next): Option<&Ipv4Addr> = next else {
        log::warn!(
            event = "ipv4_cycle_skipped", reason = "no_alternate_address", ipv4:% = current,
            interface = cfg.networking.interface.as_str();
            "No alternate IPv4 available on {}. Continuing without an IPv4 change",
            cfg.networking.interface
        );
        return Ok(None);
    };

    let egress: Option<Ipv4Addr> = match network.node_access {
        NodeAccess::Direct => Some(next),
        NodeAccess::SendThrough => {
            let reserved: Ipv4Addr = network
                .reserved_send_through_ipv4
                .ok_or_else(|| eyre!("missing reserved send-through IPv4"))?;

            if addresses.contains(&reserved) {
                Some(reserved)
            } else {
                log::warn!(
                    event = "ipv4_egress_fallback", reserved_ipv4:% = reserved,
                    interface = cfg.networking.interface.as_str(),
                    fallback = match network.reserved_send_through_ipv4_fallback_behaviour {
                        IpFallback::UseCycleIp => "use-cycle-ip",
                        IpFallback::Suppress => "suppress",
                    };
                    "Reserved send-through IPv4 {reserved} is absent from {}. Applying the configured fallback",
                    cfg.networking.interface
                );

                match network.reserved_send_through_ipv4_fallback_behaviour {
                    IpFallback::UseCycleIp => Some(next),
                    IpFallback::Suppress => Some(reserved),
                }
            }
        }
    };

    // *

    Ok(Some(IpChoice {
        previous: current,
        next,
        egress,
    }))
}

fn update_egress(profile: &mut Value, tags: &[String], ip: Ipv4Addr) -> Result<()> {
    let outbounds: &mut Vec<Value> = profile
        .get_mut("outbounds")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| eyre!("Xray profile must have literal outbounds to change sendThrough"))?;

    for tag in tags {
        let mut matches = outbounds
            .iter_mut()
            .filter(|item: &&mut Value| item["tag"].as_str() == Some(tag));

        let outbound: &mut Value = matches
            .next()
            .ok_or_else(|| eyre!("missing outbound {tag} for sendThrough"))?;

        // *

        ensure!(
            matches.next().is_none(),
            "duplicate Xray outbound tag {tag}"
        );
        outbound["sendThrough"] = json!(ip);
    }

    Ok(())
}

fn validate_unique_map_owners(
    profile: &Value,
    by_tag: &HashMap<String, HashMap<String, String>>,
) -> Result<()> {
    let names: HashSet<&String> = by_tag
        .values()
        .flat_map(|changes: &HashMap<String, String>| changes.keys())
        .collect();

    let Some(inbounds): Option<&Vec<Value>> = profile["inbounds"].as_array() else {
        return Ok(());
    };

    for inbound in inbounds {
        if inbound["tag"]
            .as_str()
            .is_some_and(|tag: &str| by_tag.contains_key(tag))
        {
            continue;
        }

        if let Some(existing) = inbound
            .pointer("/streamSettings/realitySettings/serverNames")
            .and_then(Value::as_array)
        {
            ensure!(
                !existing
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|name: &str| names.contains(&name.to_ascii_lowercase())),
                "an unarmed inbound uses an SNI that would be replaced in the nginx map"
            );
        }
    }

    Ok(())
}
