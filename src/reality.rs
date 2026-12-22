use std::collections::{HashMap, HashSet};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use eyre::{Result, ensure, eyre};
use rand::seq::IndexedRandom;
use serde::Deserialize;
use serde_json::{Value, json};
use x25519_dalek::StaticSecret;

use crate::config::{RealityCycle, SniMethod, dns_name};

#[derive(Deserialize)]
struct Dictionary {
    data: Vec<DictionaryEntry>,
}

#[derive(Deserialize)]
struct DictionaryEntry {
    word: Word,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Word {
    value: String,
    num_syllables: u8,
}

pub struct Rotation {
    // Older SNI names and their replacements, indexed by inbound tag.
    pub sni: HashMap<String, HashMap<String, String>>,
}

/// Requires profile JSON and validated rotation settings.
/// Ensures only the selected inbounds' REALITY properties are changed.
pub fn rotate(
    config: &mut Value,
    tags: &[String],
    opts: &RealityCycle,
    reserved_sni: HashSet<String>,
) -> Result<Rotation> {
    let mut result = Rotation {
        sni: HashMap::new(),
    };
    if !opts.enabled {
        return Ok(result);
    }

    let inbounds = config
        .get_mut("inbounds")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| eyre!("profile must have a literal inbounds array"))?;
    let mut used_names = reserved_sni;
    for inbound in inbounds.iter() {
        if let Some(names) = inbound
            .pointer("/streamSettings/realitySettings/serverNames")
            .and_then(Value::as_array)
        {
            used_names.extend(
                names
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_ascii_lowercase),
            );
        }
    }
    let generator = opts
        .reality_sni_cycle_enabled
        .then(|| SniGenerator::new(opts))
        .transpose()?;
    for tag in tags {
        let mut matches = inbounds
            .iter_mut()
            .filter(|inbound| inbound["tag"].as_str() == Some(tag));
        let inbound = matches
            .next()
            .ok_or_else(|| eyre!("inbound {tag} missing from raw profile"))?;
        ensure!(
            matches.next().is_none(),
            "duplicate inbound tag {tag} in raw profile"
        );
        ensure!(
            inbound["protocol"] == "vless"
                && inbound
                    .pointer("/streamSettings/security")
                    .is_some_and(|value| value == "reality"),
            "inbound {tag} must be VLESS with REALITY security"
        );
        let reality = inbound
            .pointer_mut("/streamSettings/realitySettings")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| eyre!("inbound {tag} has no literal REALITY settings object"))?;

        if opts.reality_private_key_cycle_enabled {
            let old = reality
                .get("privateKey")
                .and_then(Value::as_str)
                .ok_or_else(|| eyre!("inbound {tag} is missing the REALITY private key"))?;
            ensure!(
                URL_SAFE_NO_PAD
                    .decode(old)
                    .is_ok_and(|bytes| bytes.len() == 32),
                "invalid private key encoding on inbound {tag}"
            );
            let mut secret = [0; 32];
            random_bytes(&mut secret)?;
            let new = URL_SAFE_NO_PAD.encode(StaticSecret::from(secret).as_bytes());
            ensure!(
                new != old,
                "random key matched the current key on inbound {tag}"
            );
            reality.insert("privateKey".into(), json!(new));
        }

        if opts.reality_short_id_cycle_enabled {
            let ids = reality
                .get("shortIds")
                .and_then(Value::as_array)
                .filter(|ids| !ids.is_empty())
                .ok_or_else(|| eyre!("inbound {tag} has no short IDs"))?;
            let mut used = HashSet::new();
            for id in ids {
                let id = id
                    .as_str()
                    .filter(|id| {
                        id.len() <= 16
                            && id.len().is_multiple_of(2)
                            && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
                    .ok_or_else(|| eyre!("inbound {tag} has an invalid REALITY short ID"))?;
                used.insert(canonical_id(id));
            }
            let mut new_ids = Vec::with_capacity(ids.len());
            for _ in ids {
                let mut next = None;
                for _ in 0..2048 {
                    let value = random_hex(opts.reality_short_id_bytes)?;
                    if used.insert(canonical_id(&value)) {
                        next = Some(value);
                        break;
                    }
                }
                new_ids.push(next.ok_or_else(|| eyre!("could not choose distinct short IDs on inbound {tag}; increase configured ID length"))?);
            }
            reality.insert("shortIds".into(), json!(new_ids));
        }

        if let Some(generator) = &generator {
            let names = reality
                .get("serverNames")
                .and_then(Value::as_array)
                .filter(|names| !names.is_empty())
                .ok_or_else(|| eyre!("inbound {tag} has no server names"))?;
            let mut replacements = HashMap::new();
            let mut new_names = Vec::with_capacity(names.len());
            for name in names {
                let old = name
                    .as_str()
                    .filter(|name| dns_name(name))
                    .ok_or_else(|| eyre!("inbound {tag} has a non-DNS REALITY server name"))?
                    .to_ascii_lowercase();
                ensure!(
                    !replacements.contains_key(&old),
                    "duplicate server name on inbound {tag}"
                );
                let new = generator.generate(&mut used_names)?;
                replacements.insert(old, new.clone());
                new_names.push(new);
            }
            reality.insert("serverNames".into(), json!(new_names));
            result.sni.insert(tag.clone(), replacements);
        }
    }
    Ok(result)
}

struct SniGenerator<'a> {
    opts: &'a RealityCycle,
    words: Vec<String>,
    separators: Vec<char>,
}

impl<'a> SniGenerator<'a> {
    fn new(opts: &'a RealityCycle) -> Result<Self> {
        let mut words = Vec::new();
        if opts.reality_sni_subdomain_cycle_method == SniMethod::Words {
            let syllables = opts.syllables()?;
            let dictionary: Dictionary = serde_json::from_str(include_str!("../data/words.json"))?;
            let mut excluded = HashSet::new();
            if opts.reality_sni_subdomain_cycle_words_filter_enabled {
                let filter: Vec<String> =
                    serde_json::from_str(include_str!("../data/words-filter.json"))?;
                excluded.extend(filter.into_iter().map(|word| word.to_ascii_lowercase()));
            }
            excluded.extend(
                opts.reality_sni_subdomain_cycle_words_filter_excludes
                    .iter()
                    .map(|word| word.to_ascii_lowercase()),
            );
            words.extend(
                dictionary
                    .data
                    .into_iter()
                    .map(|entry| entry.word)
                    .filter(|word| syllables.contains(&word.num_syllables))
                    .map(|word| word.value.to_ascii_lowercase())
                    .filter(|word| {
                        !word.is_empty()
                            && word.bytes().all(|byte| byte.is_ascii_lowercase())
                            && !excluded.contains(word)
                    }),
            );
            words.sort_unstable();
            words.dedup();
            ensure!(
                !words.is_empty(),
                "SNI word filters selected an empty dictionary"
            );
        }
        let separators = opts
            .reality_sni_subdomain_cycle_words_separators
            .chars()
            .collect();
        Ok(Self {
            opts,
            words,
            separators,
        })
    }

    fn generate(&self, used: &mut HashSet<String>) -> Result<String> {
        let mut rng = rand::rng();
        for _ in 0..256 {
            let domain = self
                .opts
                .reality_sni_domain_candidates
                .choose(&mut rng)
                .ok_or_else(|| eyre!("no SNI domain candidates"))?;
            let subdomain = match self.opts.reality_sni_subdomain_cycle_method {
                SniMethod::Hex => random_hex(self.opts.reality_sni_subdomain_cycle_hex_bytes)?,
                SniMethod::Words => {
                    let mut subdomain = String::new();
                    for i in 0..self.opts.reality_sni_subdomain_cycle_words_count {
                        if i > 0
                            && let Some(separator @ ('-' | '.')) = self.separators.choose(&mut rng)
                        {
                            subdomain.push(*separator);
                        }
                        subdomain.push_str(
                            self.words
                                .choose(&mut rng)
                                .ok_or_else(|| eyre!("empty SNI dictionary"))?,
                        );
                    }
                    subdomain
                }
            };
            let name = format!("{subdomain}.{}", domain.to_ascii_lowercase());
            if dns_name(&name) && used.insert(name.clone()) {
                return Ok(name);
            }
        }
        Err(eyre!(
            "could not generate a unique, valid SNI with the configured naming rules"
        ))
    }
}

fn canonical_id(id: &str) -> String {
    format!("{:0<16}", id.to_ascii_lowercase())
}

fn random_bytes(bytes: &mut [u8]) -> Result<()> {
    getrandom::fill(bytes).map_err(|_| eyre!("system random number generator unavailable"))
}

fn random_hex(length: usize) -> Result<String> {
    use std::fmt::Write as _;
    let mut bytes = vec![0; length];
    random_bytes(&mut bytes)?;
    let mut hex = String::with_capacity(length * 2);
    for byte in bytes {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_preserves_non_rotated_fields_and_short_id_cardinality() -> Result<()> {
        let opts: RealityCycle = toml::from_str(
            r#"
            enabled = true
            reality_short_id_cycle_enabled = true
            reality_short_id_bytes = 8
            reality_private_key_cycle_enabled = true
            reality_sni_cycle_enabled = true
            reality_sni_cycle_backend = "nginx-sni-stream"
            reality_sni_domain_candidates = ["example.net"]
            reality_sni_subdomain_cycle_method = "words"
            reality_sni_subdomain_cycle_words_count = 3
            reality_sni_subdomain_cycle_words_syllables_range = "2-3"
            reality_sni_subdomain_cycle_words_separators = "-."
            reality_sni_subdomain_cycle_words_filter_enabled = true
            reality_sni_subdomain_cycle_hex_bytes = 4
            restart_remnanode_container_enabled = false
            restart_remnanode_container_name = "remnanode"
        "#,
        )?;
        let key = URL_SAFE_NO_PAD.encode([7; 32]);
        let old = json!({
            "inbounds": [
                {"tag": "armed", "protocol": "vless", "streamSettings": {
                    "security": "reality",
                    "realitySettings": {"privateKey": key, "shortIds": ["00", "12"], "serverNames": ["old.example.net"], "dest": "127.0.0.1:8443"}
                }},
                {"tag": "other", "protocol": "vless"}
            ],
            "outbounds": [{"tag": "direct", "protocol": "freedom"}]
        });
        let mut profile = old.clone();
        let changes = rotate(&mut profile, &["armed".into()], &opts, HashSet::new())?;
        let settings = &profile["inbounds"][0]["streamSettings"]["realitySettings"];
        assert_ne!(settings["privateKey"], key);
        assert_eq!(settings["dest"], "127.0.0.1:8443");
        assert_eq!(settings["shortIds"].as_array().map(Vec::len), Some(2));
        assert_ne!(settings["shortIds"][0], settings["shortIds"][1]);
        assert_eq!(
            settings["serverNames"][0],
            changes.sni["armed"]["old.example.net"]
        );
        assert_eq!(profile["inbounds"][1], old["inbounds"][1]);
        assert_eq!(profile["outbounds"], old["outbounds"]);
        Ok(())
    }
}
