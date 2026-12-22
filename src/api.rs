use std::time::Duration;

use eyre::{Result, ensure, eyre};
use reqwest::{
    Method,
    blocking::Client,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use uuid::Uuid;

use crate::config::{ApiSettings, Config};

pub struct Api {
    client: Client,
    base: reqwest::Url,
}

#[derive(Deserialize)]
struct Envelope<T> {
    response: T,
}

#[derive(Deserialize)]
pub struct Profile {
    pub uuid: Uuid,
    pub config: Value,
    pub inbounds: Vec<Inbound>,
    pub nodes: Vec<NodeRef>,
}

#[derive(Deserialize)]
pub struct NodeRef {
    pub uuid: Uuid,
}

#[derive(Deserialize)]
pub struct Inbound {
    pub uuid: Uuid,
    pub tag: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub uuid: Uuid,
    pub address: String,
    pub is_connected: bool,
    pub is_disabled: bool,
    #[cfg(target_os = "linux")]
    pub is_connecting: bool,
    #[cfg(target_os = "linux")]
    pub xray_uptime: Option<u64>,
    pub config_profile: ActiveProfile,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveProfile {
    pub active_config_profile_uuid: Option<Uuid>,
    pub active_inbounds: Vec<Inbound>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub uuid: Uuid,
    pub address: String,
    pub sni: Option<String>,
    #[serde(default)]
    pub override_sni_from_address: bool,
    #[serde(default)]
    pub keep_sni_blank: bool,
    pub inbound: Option<HostInbound>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostInbound {
    pub config_profile_uuid: Option<Uuid>,
    pub config_profile_inbound_uuid: Option<Uuid>,
}

pub struct Snapshot {
    pub profile: Profile,
    pub node: Node,
    pub hosts: Vec<Host>,
}

impl Api {
    pub fn new(settings: &ApiSettings) -> Result<Self> {
        let mut token = HeaderValue::from_str(&format!("Bearer {}", settings.token))
            .map_err(|_| eyre!("invalid API authorization header"))?;
        token.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, token);
        let client = Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()?;
        Ok(Self {
            client,
            base: settings.base.clone(),
        })
    }

    fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T> {
        let url = self
            .base
            .join(path)
            .map_err(|_| eyre!("invalid API route"))?;
        let mut request = self.client.request(method.clone(), url);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().map_err(|error| {
            let failure = if error.is_timeout() {
                "timed out"
            } else {
                "request failed"
            };
            eyre!("Remnawave {method} {path}: {failure}")
        })?;
        ensure!(
            response.status().is_success(),
            "Remnawave {method} {path}: HTTP {}",
            response.status()
        );
        // Remnawave error bodies and profile decoder errors can contain private keys.
        response
            .json::<Envelope<T>>()
            .map(|envelope| envelope.response)
            .map_err(|_| eyre!("Remnawave {method} {path}: invalid response envelope"))
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.request(Method::GET, path, None)
    }

    pub fn health(&self) -> Result<()> {
        let health: Value = self.get("system/health")?;
        ensure!(
            health.is_object(),
            "Remnawave returned an invalid health response"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub fn base(&self) -> &str {
        self.base.as_str()
    }

    #[cfg(target_os = "linux")]
    pub fn patch(&self, path: &str, body: &Value) -> Result<Value> {
        self.request(Method::PATCH, path, Some(body))
    }

    #[cfg(target_os = "linux")]
    pub fn restart_node(&self, uuid: Uuid) -> Result<()> {
        let _: Value = self.request(
            Method::POST,
            &format!("nodes/{uuid}/actions/restart"),
            Some(&serde_json::json!({"forceRestart": true})),
        )?;
        Ok(())
    }

    /// Ensures selected UUIDs and inbound tags refer to the same node and profile.
    pub fn snapshot(&self, cfg: &Config) -> Result<Snapshot> {
        let r = &cfg.remnawave;
        let profile: Profile = self.get(&format!("config-profiles/{}", r.config_profile_uuid))?;
        let node: Node = self.get(&format!("nodes/{}", r.cycle_ipv4_node_uuid))?;
        let hosts: Vec<Host> = self.get("hosts")?;
        ensure!(
            profile.uuid == r.config_profile_uuid && node.uuid == r.cycle_ipv4_node_uuid,
            "Remnawave returned an unexpected profile or node UUID"
        );
        ensure!(
            node.config_profile.active_config_profile_uuid == Some(profile.uuid),
            "the node does not use the configured profile"
        );
        ensure!(
            !node.is_disabled,
            "the configured Remnawave node is disabled"
        );
        ensure!(
            profile.config.is_object(),
            "profile config must be an Xray JSON object"
        );
        if r.cycle_xray_inbounds.enabled {
            for tag in &r.armed_inbounds_tag {
                let mut matching = profile
                    .inbounds
                    .iter()
                    .filter(|inbound| inbound.tag == *tag);
                let inbound = matching
                    .next()
                    .ok_or_else(|| eyre!("inbound {tag} is missing from profile"))?;
                ensure!(
                    matching.next().is_none(),
                    "duplicate profile inbound tag {tag}"
                );
                ensure!(
                    node.config_profile
                        .active_inbounds
                        .iter()
                        .any(|entry| entry.uuid == inbound.uuid && entry.tag == *tag),
                    "inbound {tag} is not active on the configured node"
                );
            }
        }
        if cfg.networking.cycle_ipv4.enabled {
            for uuid in &r.cycle_ipv4_hosts_uuid {
                let mut matches = hosts.iter().filter(|host| host.uuid == *uuid);
                let host = matches
                    .next()
                    .ok_or_else(|| eyre!("configured host {uuid} was not returned by Remnawave"))?;
                ensure!(
                    matches.next().is_none(),
                    "duplicate host {uuid} in Remnawave response"
                );
                ensure!(
                    host.inbound
                        .as_ref()
                        .is_some_and(|inbound| inbound.config_profile_uuid == Some(profile.uuid)
                            && profile.inbounds.iter().any(
                                |entry| Some(entry.uuid) == inbound.config_profile_inbound_uuid
                            )),
                    "configured host {uuid} does not belong to this profile"
                );
            }
        }
        Ok(Snapshot {
            profile,
            node,
            hosts,
        })
    }
}
