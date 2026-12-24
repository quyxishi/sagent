# sagent

`sagent` rotates Xray VLESS/REALITY private keys, short IDs and server names on a [Remnawave](https://docs.rw/) node. It can also switch the node to another local IPv4 address and update Remnawave Hosts, Xray, nginx and UFW together.

[![Rust Version](https://img.shields.io/badge/rust-1.95%2B-blue?logo=rust)](/Cargo.toml)
[![Debian](https://img.shields.io/badge/debian-13-blue?logo=debian)](#getting-started)

## Getting Started

Install `sagent` directly on the node as a [systemd service](/systemd/sagent.service). It runs as root so it can update host files such as the nginx stream map and UFW's `before.rules`. Docker Compose deployment is unsupported.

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

See the [annotated configuration](/sagent.toml) and [configuration parser](/src/config.rs) for all settings.

### REALITY and server names

Use `[remnawave.cycle_xray_inbounds]` to choose which [REALITY settings](https://xtls.github.io/en/config/transports/reality.html) to rotate. For SNI rotation, set `reality_sni_domain_candidates` and choose how to generate subdomains.

| Method | How it works |
| --- | --- |
| `words` | Pick words from the bundled dictionary. Set the word count, exact syllable count or inclusive syllable range, separators and exclusions. |
| `hex` | Encode random bytes as lowercase hexadecimal. |

A Host that inherits its SNI keeps inheriting it. If a Host explicitly overrides SNI with a name being rotated, `sagent` updates the override to match.

### nginx stream map

For `nginx-sni-stream`, install Debian's nginx stream module and include `sni_stream_map_path` inside the active stream map. Each current server name on a selected inbound needs exactly one literal row.

```nginx
waiter.export-axis.vmware.com xray_nidx03_idx00;
```

`sagent` adds the new names on the same upstreams, validates nginx and removes the old names once the panel reports the node ready. With the `none` backend, configure the Xray listener and REALITY fallback to handle the generated names directly.

### IPv4 cycling

Set `networking.interface` to the interface that already holds the IPv4 pool. The Node and each listed Host must resolve to the same single local IPv4 address. Make sure nginx or Xray listens on every candidate address and the panel can reach the Node management port on each one.

Under `[networking.cycle_ipv4]`, `round-robin` picks the next address in numeric order and wraps at the end. `random` picks another local address. Both skip the reserved egress IP. If there are no eligible addresses, REALITY rotation continues.

Set `send_through_outbound_tags` to the Xray outbounds whose `sendThrough` value should change.

| `node_access` | Outbound address |
| --- | --- |
| `direct` | The selected ingress IPv4 address. |
| `send-through` | The reserved egress IPv4 address. If it's missing, `use-cycle-ip` falls back to the new ingress address and `suppress` keeps the reserved value with a warning. |

### UFW

Enable [UFW](https://manpages.debian.org/trixie/ufw/ufw.8.en.html) before using either firewall option. Check which services depend on the old address, including SSH. `sagent` adds rules for the new address before switching endpoints and removes equivalent old rules once the node is ready.

Use `to {cycle_ipv4}` in each `ufw_cycle_rules` template.

```toml
ufw_cycle_rules = [
    "allow proto tcp to {cycle_ipv4} port 443",
]
```

Templates accept inbound `allow`, `limit`, `deny` or `reject` rules with TCP or UDP, a numeric destination port, an optional IPv4 source and an optional comment.

For `ufw_cycle_icmp_echo_restrict_enabled`, `before.rules` must contain exactly one IPv4 `ufw-before-input` ACCEPT rule for echo requests. The incoming policy must drop echo requests that miss that rule.

## Remnawave Configuration

Dedicate a [Config Profile](https://docs.rw/learn-en/config-profiles/) to this Node. List only active inbound tags in `armed_inbounds_tag`. The selected inbounds and outbounds must appear as literal entries in the profile.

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

If `restart_remnanode_container_enabled` is set, use a rootful Docker daemon on the node and set `restart_remnanode_container_name` to the running Remnawave Node container.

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
