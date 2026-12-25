# sagent

`sagent` rotates Xray VLESS/REALITY private keys, short IDs and server names on a [Remnawave](https://docs.rw/) node. It can also switch the node to another local IPv4 address and update Remnawave Hosts, Xray, nginx and UFW together.

[![Rust Version](https://img.shields.io/badge/rust-1.95%2B-blue?logo=rust)](/Cargo.toml)

## Getting Started

Install `sagent` directly on the node using [systemd](/systemd/sagent.service) or [OpenRC](/openrc/sagent). It runs as root so it can update host files such as the nginx stream map and UFW's `before.rules`.

### Install or update with one command

On Debian-based systems (AMD64 or ARM64), run this command in an interactive terminal. The installer detects systemd or OpenRC. You'll need `curl` and, unless you're root, `sudo`.

```shell
curl -fsSL https://raw.githubusercontent.com/quyxishi/sagent/main/install.sh | sh
```

The installer checks the latest GitHub release. It verifies the binary against `SHA256SUMS` and runs it with `--help` before replacing an existing executable. OpenRC requires a release that includes `openrc/sagent`.

- **Fresh install** — The installer creates missing files in `/etc/sagent` and registers the service. It offers to open both configuration files in your editor and run [preflight checks](#verify). After the checks pass, you can enable and start the service. If you skip setup, the service stays stopped. Resume with [Edit the configuration](#edit-the-configuration).
- **Update** — The installer asks before replacing the binary and restarting a running service. It preserves your configuration, service definition and rotation state. A stopped service stays stopped. If the restart fails, the installer restores the previous binary and attempts to bring the service back up.
- **Repair** — If the binary already matches the release, the installer skips the restart. For a stopped service, it offers to restore missing configuration or service files from the release. Review any restored examples before starting the service.

### Uninstall completely

> [!WARNING]
> Finish any [pending recovery](#recovery) first. After confirmation, the installer stops and disables the service and removes its definition, the binary, `/etc/sagent` (including API credentials) and `/var/lib/sagent` (including rotation state). This does not undo changes already applied to the node or panel.

```shell
curl -fsSL https://raw.githubusercontent.com/quyxishi/sagent/main/install.sh | sh -s -- uninstall
```

### Install the latest GitHub release manually

Install the required packages.

```shell
sudo apt update
sudo apt install -y ca-certificates curl iproute2 jq
```

The following commands detect AMD64 or ARM64, verify the binary against `SHA256SUMS`, and save the matching configuration examples and service files in a new directory.

```shell
(
  set -eu
  arch=$(dpkg --print-architecture)
  case "$arch" in
    amd64|arm64) ;;
    *) echo "Unsupported architecture: $arch" >&2; exit 1 ;;
  esac

  repo=quyxishi/sagent
  tag=$(curl -fsSL "https://api.github.com/repos/$repo/releases/latest" | jq -er .tag_name)
  download="https://github.com/$repo/releases/download/$tag"
  binary="sagent-linux-$arch"
  mkdir sagent-install
  cd sagent-install
  curl -fsSLO "$download/$binary"
  curl -fsSLO "$download/SHA256SUMS"
  grep "  $binary$" SHA256SUMS | sha256sum --check --strict
  curl -fsSL "https://github.com/$repo/archive/refs/tags/$tag.tar.gz" -o source.tar.gz
  if [ -d /run/systemd/system ]; then
    service=systemd/sagent.service
  elif [ -f /run/openrc/softlevel ]; then
    service=openrc/sagent
  else
    echo "Expected systemd or OpenRC" >&2
    exit 1
  fi
  tar -xzf source.tar.gz --strip-components=1 --wildcards \
    '*/sagent.toml' '*/.env.example' "*/$service"
  sudo install -m 0755 "$binary" /usr/local/bin/sagent
)
```

After installation, run `cd sagent-install` and continue with [Configure the node](#configure-the-node).

### Build from source instead

From the repository root, install the build dependencies and use the same Rust toolchain as CI. If your distribution doesn't package `rustup`, install it from [rustup.rs](https://rustup.rs/) and omit it from the package list.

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

### Edit the configuration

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

For manual installations, run the first block for your service manager. If the installer already registered the service, skip to the second block.

**systemd**

```shell
sudo install -m 0644 systemd/sagent.service /etc/systemd/system/sagent.service
sudo systemctl daemon-reload
```

```shell
sudo systemctl enable --now sagent.service
sudo journalctl -u sagent.service -f
```

**OpenRC**

```shell
sudo install -m 0755 openrc/sagent /etc/init.d/sagent
```

```shell
sudo rc-update add sagent default
sudo rc-service sagent start
sudo rc-service sagent status
```

On a fresh installation, `sagent` checks the node at startup and waits one `cycle_interval` before the first rotation (`4h` in the example). The schedule survives restarts.

> [!IMPORTANT]
> REALITY clients need to refresh their subscriptions after a credential change. Plan for this before the first rotation.

### Run a single rotation

To rotate immediately, stop the service and run `once`. On OpenRC, use `sudo rc-service sagent stop` and `sudo rc-service sagent start` in place of the two `systemctl` commands.

```shell
sudo systemctl stop sagent.service
sudo /usr/local/bin/sagent once --config /etc/sagent/sagent.toml --env-file /etc/sagent/sagent.env
sudo systemctl start sagent.service
```

If a rotation is already pending, `once` [recovers it](#recovery) and exits without starting another.

### Logging

Follow the service log with `sudo journalctl -u sagent.service -f` on systemd or `sudo tail -F /var/lib/sagent/sagent.log` on OpenRC.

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

```shell
REMNAWAVE_API_BASE=http://localhost:8081/api \
  cargo run --locked -- check-api --env-file .env
```

### Tests

Run the [CI checks](/.github/workflows/ci.yml) on Linux.

```shell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Run the [installer tests](/tests/installer.py) separately on Linux with `sudo python3 tests/installer.py`. They use disposable chroots with simulated GitHub releases, systemd and OpenRC.

## License

Apache 2.0 License, see [LICENSE](https://github.com/quyxishi/sagent/blob/main/LICENSE).
