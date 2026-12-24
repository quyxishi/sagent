# sagent

`sagent` rotates Xray VLESS/REALITY private keys, short IDs and server names on a [Remnawave](https://docs.rw/) node. It can also switch the node to another local IPv4 address and update Remnawave Hosts, Xray, nginx and UFW together.

[![Rust Version](https://img.shields.io/badge/rust-1.95%2B-blue?logo=rust)](/Cargo.toml)
[![Debian](https://img.shields.io/badge/debian-13-blue?logo=debian)](#getting-started)

## Getting Started

Install `sagent` directly on the node as a [systemd service](/systemd/sagent.service). It runs as root so it can update host files such as the nginx stream map and UFW's `before.rules`.

### Building from source

On **Debian 13**, you'll need **Rust 1.95+** and `build-essential` for the TLS dependency. Install `ca-certificates` and `iproute2` on the node. From the repository root, build and install the binary and configuration files for a fresh installation.

```shell
cargo build --release --locked
sudo install -d -m 0755 /etc/sagent
sudo install -m 0755 target/release/sagent /usr/local/bin/sagent
sudo install -m 0600 sagent.toml /etc/sagent/sagent.toml
sudo install -m 0600 .env.example /etc/sagent/sagent.env
```

### Configure the node

> [!WARNING]
> The [example configuration](/sagent.toml) enables IPv4 cycling, UFW changes, nginx updates and Remnawave Node container restarts. Replace the example addresses, ports and identifiers with your own. Disable anything you don't use.

```shell
sudoedit /etc/sagent/sagent.env /etc/sagent/sagent.toml
```

- In `sagent.env`, set `REMNAWAVE_API_BASE` to the panel's HTTPS URL ending in `/api` and `REMNAWAVE_API_TOKEN` to a dedicated bearer token. See [Remnawave Configuration](#remnawave-configuration) for the required permissions.
- In `sagent.toml`, select the Config Profile, Node, Hosts and inbound tags. Check the network interface, reserved egress IP, SNI domains, nginx map path, firewall rules and container name against [Sagent Configuration](#sagent-configuration).

### Verify

Run the preflight checks on the node before starting the service.

```shell
sudo /usr/local/bin/sagent check --config /etc/sagent/sagent.toml --env-file /etc/sagent/sagent.env
```

`check` validates the panel records and local setup, then builds a rotation plan without applying it. Review the planned operations in the log. The summary omits credential values.

### Start the service

```shell
sudo install -m 0644 systemd/sagent.service /etc/systemd/system/sagent.service
sudo systemctl daemon-reload
sudo systemctl enable --now sagent.service
sudo journalctl -u sagent.service -f
```

On a fresh installation, `sagent` checks the node at startup and waits one `cycle_interval` before the first rotation (`4h` in the example). The schedule survives restarts.

> [!IMPORTANT]
> REALITY clients need to refresh their subscriptions after a credential change. Plan for this before the first rotation.

### Run a single rotation

To rotate immediately, stop the service and run `once`.

```shell
sudo systemctl stop sagent.service
sudo /usr/local/bin/sagent once --config /etc/sagent/sagent.toml --env-file /etc/sagent/sagent.env
sudo systemctl start sagent.service
```

If a rotation is already pending, `once` [recovers it](#recovery) and exits without starting another.

### Logging

Set `LOG_LEVEL` in `/etc/sagent/sagent.env`. The [example environment file](/.env.example) uses `info` for rotation progress. Use `debug` for step timings, `trace` for maximum detail, `warn` or `error` for quieter logs, or `off` to disable logging. The process environment takes precedence over `--env-file`. If neither sets a level, `sagent` uses `trace`.

> [!TIP]
> Follow the same `step` and `operation` fields across planning, execution and recovery. The [rotation log example](/docs/rotation-log-example.html) shows both terminal and journal output. Set `NO_COLOR=1` for plain terminal output. Under systemd, `journalctl` handles coloring by priority.

## Sagent Configuration

Start with [`sagent.toml`](/sagent.toml). The [parser](/src/config.rs) rejects unknown keys. Keep every table and field, even for disabled features, unless the reference below says you can omit it. Values in the example are specific to one deployment. Replace the documentation IPs, UUIDs, tags and ports before running `check`.

### Schedule and interface

Set `cycle_interval` at the top of the file, before the first table. It accepts a quoted duration from one second through 366 days, including combinations such as `"1h30m"`.

```toml
cycle_interval = "4h"

[networking]
interface = "ens3"
```

`interface` names the Linux interface that already holds the IPv4 pool. Use an ASCII letter or digit first, followed by letters, digits, underscores, periods or hyphens. The agent selects existing addresses and never provisions new ones.

### Remnawave records

In `[remnawave]`, select a [Config Profile](https://docs.rw/learn-en/config-profiles/) dedicated to this Node. The profile must contain literal entries for the selected inbounds and outbounds.

| Key | What to set |
| --- | --- |
| `config_profile_uuid` | UUID of the Config Profile assigned to the Node. |
| `cycle_ipv4_node_uuid` | UUID of the Node to check and update. Required even when IPv4 cycling is disabled. |
| `armed_inbounds_tag` | Array of active VLESS/REALITY inbound tags. Each tag must match exactly one inbound. Use unique, nonempty tags when rotating REALITY. Use `[]` if rotation is disabled. |
| `cycle_ipv4_hosts_uuid` | Array of distinct Host UUIDs to move with the Node. Each Host must reference an inbound in this profile. Defaults to `[]` and must be nonempty for IPv4 cycling. |

### IPv4 cycling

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

### UFW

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

### REALITY rotation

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

### Server name generation

Keep these keys in `[remnawave.cycle_xray_inbounds]`. For each new name, `sagent` selects a candidate domain and prepends a generated subdomain. Each DNS label must fit in 63 characters and the full name in 253.

| Key | What to set |
| --- | --- |
| `reality_sni_domain_candidates` | Array of DNS suffixes such as `["example.com"]`. Defaults to `[]`. SNI rotation requires at least one valid domain containing a dot. |
| `reality_sni_subdomain_cycle_method` | `words` draws from the [bundled dictionary](/data/words.json). `hex` encodes random bytes as lowercase hexadecimal. |
| `reality_sni_subdomain_cycle_hex_bytes` | From 1 to 31 bytes. With `4`, a possible name is `a19f03ce.example.com`. |
| `reality_sni_subdomain_cycle_words_count` | Number of words per subdomain, from 1 to 8. |
| `reality_sni_subdomain_cycle_words_syllables_count` | Optional exact syllable count per word, from 1 to 5. |
| `reality_sni_subdomain_cycle_words_syllables_range` | Optional inclusive range, e.g. `"2-3"`. Choose either a count or a range. Omit both to allow 1 through 5 syllables. |
| `reality_sni_subdomain_cycle_words_separators` | Characters to choose from at each word boundary. `"-."` allows hyphens and dots. Whitespace joins words directly, as does an empty string. |
| `reality_sni_subdomain_cycle_words_filter_enabled` | Apply the [bundled exclusion list](/data/words-filter.json) when selecting words. |
| `reality_sni_subdomain_cycle_words_filter_excludes` | Extra words to exclude, ignoring ASCII case. Defaults to `[]` and applies even when the bundled filter is disabled. |

### nginx stream map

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

## Remnawave Configuration

Grant the service token the routes it needs from the [Remnawave OpenAPI specification](https://cdn.docs.rw/docs/openapi.json). A read-only token is sufficient for `check-api` and `check`.

| Route | Purpose |
| --- | --- |
| `GET /api/system/health` | Check panel availability. |
| `GET /api/config-profiles/{uuid}`, `GET /api/nodes/{uuid}`, `GET /api/hosts` | Validate associations and check node status. |
| `GET /api/hosts/{uuid}` | Verify individual Host updates and rollbacks. |
| `PATCH /api/config-profiles` | Update REALITY and Xray `sendThrough` settings. |
| `PATCH /api/hosts` | Update Host addresses and explicit SNI overrides. |
| `PATCH /api/nodes` | Update the Node address. |
| `POST /api/nodes/{uuid}/actions/restart` | Reapply Xray from the panel after the optional container restart. |

## Recovery

`sagent` uses `/var/lib/sagent` by default to serialize rotations and record each change before applying it. It reads back the updated panel fields and waits for both the Node and Xray to be ready before removing old routes and firewall rules.

- **Before readiness is recorded**, a failed rotation rolls back.
- **After readiness is recorded**, the next healthy start finishes any pending cleanup.

A panel outage pauses both new rotations and recovery. `REMNAWAVE_API_WATCHDOG` controls the polling and retry interval (default `5m`).

> [!WARNING]
> The pending journal contains REALITY private keys. Keep it accessible only to root and retain it until recovery completes. If manual edits conflict with the journal, use the service logs and journal to reconcile the affected panel record, nginx map or UFW rule before retrying.

## Development

### Check the API

Copy [`.env.example`](/.env.example) to `.env` and supply a read-only token. For local development, `check-api` accepts HTTP on loopback and checks the configuration, API reachability and Remnawave associations without running Linux preflight checks.

```powershell
$env:REMNAWAVE_API_BASE = 'http://localhost:8081/api'
cargo run --locked -- check-api --env-file .env
```

### Tests

Run the [CI checks](/.github/workflows/ci.yml) on Linux.

```shell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```
