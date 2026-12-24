# sagent.toml configuration reference

Edit a copy of the [annotated `sagent.toml`](../sagent.toml) for each node. See [Configure the node](../README.md#configure-the-node) for the installation paths and API credentials.

The [parser](../src/config.rs) rejects unknown keys. Keep every table and field, even for disabled features, unless the reference below says you can omit it. Values in the example are specific to one deployment. Replace the documentation IPs, UUIDs, tags and ports before running `check`.

## Schedule and interface

Set `cycle_interval` at the top of the file, before the first table. It accepts a quoted duration from one second through 366 days, including combinations such as `"1h30m"`.

```toml
cycle_interval = "4h"

[networking]
interface = "ens3"
```

`interface` names the Linux interface that already holds the IPv4 pool. Use an ASCII letter or digit first, followed by letters, digits, underscores, periods or hyphens. The agent selects existing addresses and never provisions new ones.

## Remnawave records

In `[remnawave]`, select a [Config Profile](https://docs.rw/learn-en/config-profiles/) dedicated to this Node. The profile must contain literal entries for the selected inbounds and outbounds.

| Key | What to set |
| --- | --- |
| `config_profile_uuid` | UUID of the Config Profile assigned to the Node. |
| `cycle_ipv4_node_uuid` | UUID of the Node to check and update. Required even when IPv4 cycling is disabled. |
| `armed_inbounds_tag` | Array of active VLESS/REALITY inbound tags. Each tag must match exactly one inbound. Use unique, nonempty tags when rotating REALITY. Use `[]` if rotation is disabled. |
| `cycle_ipv4_hosts_uuid` | Array of distinct Host UUIDs to move with the Node. Each Host must reference an inbound in this profile. Defaults to `[]` and must be nonempty for IPv4 cycling. |

## IPv4 cycling

Configure `[networking.cycle_ipv4]` independently of REALITY rotation. Make sure nginx or Xray listens on every candidate address and the panel can reach the Node management port on each one.

| Key | What it controls |
| --- | --- |
| `enabled` | Set to `true` to move the Node and listed Hosts to another IPv4 and update Xray egress. Set to `false` to skip address and UFW changes. |
| `method` | `round-robin` selects the next higher address in numeric order and wraps to the lowest. `random` chooses another eligible address. |
| `node_access` | `direct` binds the selected outbounds to the new ingress address. `send-through` binds them to the reserved egress address. |
| `reserved_send_through_ipv4` | Quoted IPv4 address excluded from the ingress pool in either mode. Required for `send-through`, optional for `direct`. |
| `reserved_send_through_ipv4_fallback_behaviour` | If the reserved address is missing from the interface, `use-cycle-ip` uses the new ingress address. `suppress` keeps the reserved value in `sendThrough` and logs a warning. |
| `send_through_outbound_tags` | Xray outbound tags whose `sendThrough` field changes. Defaults to `[]`. When cycling, supply at least one unique, nonempty tag. Each must match exactly one outbound. |

The Node and each listed Host must resolve to the same single local IPv4. If they disagree, an unlisted Host in the profile shares the current address, or no alternate address is available, `sagent` skips the address change and continues REALITY rotation.

## UFW

These keys also belong to `[networking.cycle_ipv4]`. Activate [UFW](https://manpages.debian.org/trixie/ufw/ufw.8.en.html) before enabling either option. Check which services depend on the old address, including SSH.

| Key | What it controls |
| --- | --- |
| `ufw_cycle_enabled` | Add rules for the new address before switching endpoints and remove equivalent old rules once the node is ready. |
| `ufw_cycle_rules` | Array of inbound rule templates. Defaults to `[]`. Supply at least one unique rule when `ufw_cycle_enabled` is true. |
| `ufw_cycle_icmp_echo_restrict_enabled` | Restrict the IPv4 echo-request ACCEPT rule to the selected address. This switch is independent of `ufw_cycle_enabled`. |
| `ufw_before_rules_path` | Absolute path to the IPv4 rules file for ICMP changes. Defaults to `/etc/ufw/before.rules`. |

Use `to {cycle_ipv4}` for the destination. Each template needs an action (`allow`, `limit`, `deny` or `reject`), a protocol (`tcp` or `udp`) and a destination port from 1 through 65535. An IPv4 source and comment are optional.

```toml
ufw_cycle_rules = [
    "allow proto tcp to {cycle_ipv4} port 443",
    "allow proto tcp from 198.51.100.187 to {cycle_ipv4} port 3002 comment 'rwnode'",
]
```

For ICMP restriction, `before.rules` must contain exactly one IPv4 `ufw-before-input` ACCEPT rule for echo requests. The incoming policy must drop echo requests that miss that rule.

## REALITY rotation

In `[remnawave.cycle_xray_inbounds]`, select the [REALITY settings](https://xtls.github.io/en/config/transports/reality.html) to rotate. Each armed inbound needs a literal `streamSettings.realitySettings` object.

| Key | What it controls |
| --- | --- |
| `enabled` | Master switch for REALITY rotation and the optional Remnawave Node container restart. |
| `reality_private_key_cycle_enabled` | Generate a new `privateKey` for each armed inbound. |
| `reality_short_id_cycle_enabled` | Replace each entry in the nonempty `shortIds` array with a distinct ID, preserving the number of entries. |
| `reality_short_id_bytes` | Size of each new ID, from 1 to 8 bytes. Each byte produces two hexadecimal digits. |
| `reality_sni_cycle_enabled` | Replace the names in each nonempty `serverNames` array. Hosts that inherit SNI keep inheriting it. Matching explicit overrides follow the replacement name. |
| `reality_sni_cycle_backend` | Use `nginx-sni-stream` to update the [nginx map](#nginx-stream-map). With `none`, configure the Xray listener and REALITY fallback to handle the generated names directly. |
| `restart_remnanode_container_enabled` | Restart the local Remnawave Node container and ask the panel to reapply Xray. Requires a rootful Docker daemon. |
| `restart_remnanode_container_name` | Name of the running container, e.g. `remnanode`. The same character rules apply as for `interface`. |

## Server name generation

Keep these keys in `[remnawave.cycle_xray_inbounds]`. For each new name, `sagent` selects a candidate domain and prepends a generated subdomain. Each DNS label must fit in 63 characters and the full name in 253.

| Key | What to set |
| --- | --- |
| `reality_sni_domain_candidates` | Array of DNS suffixes such as `["example.com"]`. Defaults to `[]`. SNI rotation requires at least one valid domain containing a dot. |
| `reality_sni_subdomain_cycle_method` | `words` draws from the [bundled dictionary](../data/words.json). `hex` encodes random bytes as lowercase hexadecimal. |
| `reality_sni_subdomain_cycle_hex_bytes` | From 1 to 31 bytes. With `4`, a possible name is `a19f03ce.example.com`. |
| `reality_sni_subdomain_cycle_words_count` | Number of words per subdomain, from 1 to 8. |
| `reality_sni_subdomain_cycle_words_syllables_count` | Optional exact syllable count per word, from 1 to 5. |
| `reality_sni_subdomain_cycle_words_syllables_range` | Optional inclusive range, e.g. `"2-3"`. Choose either a count or a range. Omit both to allow 1 through 5 syllables. |
| `reality_sni_subdomain_cycle_words_separators` | Characters to choose from at each word boundary. `"-."` allows hyphens and dots. Whitespace joins words directly, as does an empty string. |
| `reality_sni_subdomain_cycle_words_filter_enabled` | Apply the [bundled exclusion list](../data/words-filter.json) when selecting words. |
| `reality_sni_subdomain_cycle_words_filter_excludes` | Extra words to exclude, ignoring ASCII case. Defaults to `[]` and applies even when the bundled filter is disabled. |

## nginx stream map

For `nginx-sni-stream`, install Debian's nginx stream module and configure `[nginx]`.

| Key | What to set |
| --- | --- |
| `sni_stream_map_path` | Absolute path to the file included inside the active nginx stream map. |
| `reload_action` | `reload` or `restart` nginx after validating a map change. |

Each current server name on a selected inbound needs exactly one literal row.

```nginx
waiter.export-axis.vmware.com xray_nidx03_idx00;
```

`sagent` adds the new names on the same upstreams, validates nginx and removes the old names once the panel reports the node ready.
