# sagent

`sagent` rotates Xray VLESS/REALITY private keys, short IDs and server names on a [Remnawave](https://docs.rw/) node. It can also switch the node to another local IPv4 address and update Remnawave Hosts, Xray, nginx and UFW together.

[![Rust Version](https://img.shields.io/badge/rust-1.95%2B-blue?logo=rust)](/Cargo.toml)

## Getting Started

Install `sagent` directly on the node as a [systemd service](/systemd/sagent.service). It runs as root so it can update host files such as the nginx stream map and UFW's `before.rules`.

### Install the latest GitHub release

On **Debian 13**, install the GitHub CLI and sign in with an account that can read this private repository. Skip `gh auth login` if you're already signed in.

```shell
sudo apt update
sudo apt install -y ca-certificates gh iproute2
gh auth login --hostname github.com
```

The following commands detect AMD64 or ARM64, verify the binary against `SHA256SUMS`, and save the matching configuration examples and systemd unit in a new directory.

```shell
(
  set -eu
  arch=$(dpkg --print-architecture)
  case "$arch" in
    amd64|arm64) ;;
    *) echo "Unsupported architecture: $arch" >&2; exit 1 ;;
  esac

  repo=quyxishi/sagent
  tag=$(gh release view -R "$repo" --json tagName --jq .tagName)
  binary="sagent-linux-$arch"
  mkdir sagent-install
  cd sagent-install
  gh release download "$tag" -R "$repo" -p "$binary" -p SHA256SUMS
  grep "  $binary$" SHA256SUMS | sha256sum --check --strict
  gh release download "$tag" -R "$repo" --archive tar.gz -O source.tar.gz
  tar -xzf source.tar.gz --strip-components=1 --wildcards \
    '*/sagent.toml' '*/.env.example' '*/systemd/sagent.service'
  sudo install -m 0755 "$binary" /usr/local/bin/sagent
)
```

After installation, run `cd sagent-install` and continue with [Configure the node](#configure-the-node).

### Build from source instead

From the repository root on **Debian 13**, install the build dependencies and use the same Rust toolchain as CI.

```shell
sudo apt update
sudo apt install -y build-essential ca-certificates iproute2 rustup
rustup toolchain install 1.95.0 --profile minimal
cargo +1.95.0 build --release --locked
sudo install -m 0755 target/release/sagent /usr/local/bin/sagent
```

### Configure the node

For a fresh installation, copy the examples into `/etc/sagent`. Skip this step when upgrading to preserve your settings and API token.

```shell
sudo install -d -m 0755 /etc/sagent
sudo install -m 0600 sagent.toml /etc/sagent/sagent.toml
sudo install -m 0600 .env.example /etc/sagent/sagent.env
```

> [!WARNING]
> The [example configuration](/sagent.toml) enables IPv4 cycling, UFW changes, nginx updates and Remnawave Node container restarts. Replace the example addresses, ports and identifiers with your own. Disable anything you don't use.

```shell
sudoedit /etc/sagent/sagent.env /etc/sagent/sagent.toml
```

- In `sagent.env`, set `REMNAWAVE_API_BASE` to the panel's HTTPS URL ending in `/api` and `REMNAWAVE_API_TOKEN` to a dedicated bearer token. See [Remnawave Configuration](#remnawave-configuration) for the required permissions.
- In `sagent.toml`, select the Config Profile, Node, Hosts and inbound tags. Use the [configuration reference](docs/configuration.md) to set up IPv4 cycling, UFW, REALITY rotation and nginx.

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
