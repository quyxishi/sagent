# sagent

`sagent` runs on a Remnawave node. It rotates Xray VLESS/REALITY private keys, short IDs and server names for the inbounds armed in [sagent.toml](sagent.toml). Optional steps cycle an IPv4 already assigned to the node, update Remnawave Hosts and the Node address, synchronize nginx and UFW, and restart the rootful Remnawave Node container.

## Remnawave access

Set `REMNAWAVE_API_BASE` to the panel's HTTPS URL ending in `/api`. Loopback HTTP is supported for local development. Give the service its own bearer token. Grant the relevant routes from the [Remnawave OpenAPI specification](https://cdn.docs.rw/docs/openapi.json).

| Route | Used for |
|---|---|
| `GET /api/system/health` | Availability watchdog |
| `GET /api/config-profiles/{uuid}`, `GET /api/nodes/{uuid}`, `GET /api/hosts` | Preflight and node status |
| `GET /api/hosts/{uuid}` | Verify changes and rollback for an individual Host |
| `PATCH /api/config-profiles` | REALITY and Xray `sendThrough` updates |
| `PATCH /api/hosts` | Host address and explicit SNI override updates |
| `PATCH /api/nodes` | Node address update |
| `POST /api/nodes/{uuid}/actions/restart` | Reapply Xray from the panel after the optional Docker restart |

Use the development read-only token for `check-api` or `check`. `REMNAWAVE_API_WATCHDOG` is the polling and retry interval, with a default of `5m`.

## Node configuration

- Use a Config Profile dedicated to this Node and arm the tags active on that Node. The profile must contain literal entries for the selected inbounds and outbounds. Switch on only the rotations needed for the deployment. REALITY clients need updated subscription credentials after a cutover. [Remnawave Config Profiles](https://docs.rw/learn-en/config-profiles/) · [Xray REALITY options](https://xtls.github.io/en/config/transports/reality.html)
- For IPv4 cycling, use a pool already assigned to the configured interface. The old Node and listed Host addresses must each resolve to the same single local IPv4. Round-robin uses sorted numeric order and wraps. Random picks from the other local addresses. Both exclude the reserved egress IP and continue REALITY rotation if there is no eligible address.
- Set `send_through_outbound_tags` to the literal Xray outbounds to bind. `direct` uses the selected ingress address for those outbounds. `send-through` uses the reserved IPv4. When it is absent, `use-cycle-ip` uses the new ingress address and `suppress` keeps the configured reserved value with a warning.
- Configure listeners, including nginx or Xray and the Remnawave Node management port, to accept traffic on all candidate IPv4s. Ensure the panel can reach the management port at each candidate address. Account for other services that rely on the current address or its UFW rules.
- For `nginx-sni-stream`, include the configured file inside the active stream map. Use literal rows such as `waiter.export-axis.vmware.com xray_nidx03_idx00;`. Each current armed server name must have exactly one row. The agent stages the new names on the same upstreams, validates nginx, then removes the old names after the panel reports the node ready. With backend `none`, set up the Xray listener and REALITY fallback to handle the generated names directly.
- Set SNI candidate domains appropriate to the deployment. Word mode uses the bundled dictionary, exact count or inclusive syllable range, and configurable separators and exclusion lists. Hex mode uses random bytes encoded in lowercase hex. A Host that inherits its SNI continues to inherit it. A matching explicit override is updated with the corresponding name.
- UFW must be active when either firewall option is enabled. Templates support inbound `allow`, `limit`, `deny` or `reject` with a TCP/UDP protocol, numeric destination port, optional IPv4 source and optional comment. Use `to {cycle_ipv4}` for the destination. The agent adds the new address rules before changing endpoints and removes equivalent old address rules after the node is ready. ICMP restriction requires one IPv4 `ufw-before-input` echo-request ACCEPT rule in `before.rules` and an incoming policy that drops echo requests that miss that rule. [Debian UFW manual](https://manpages.debian.org/trixie/ufw/ufw.8.en.html)

The bundled configuration uses the observed `direct` outbound and its existing `192.0.2.35` egress address. Confirm the interface, egress address, candidate names, container, Host and Node identifiers on the deployment target.

## Build and install on Debian 13

Build with Rust 1.95 or later and install `build-essential` for the TLS dependency. On the node, install `ca-certificates`, `iproute2` and the tools required by enabled features. Use a rootful Docker daemon for container restarts and the Debian nginx stream module for the nginx stream backend.

```sh
cargo build --release --locked
sudo install -d -m 0755 /etc/sagent
sudo install -m 0755 target/release/sagent /usr/local/bin/sagent
sudo install -m 0600 sagent.toml /etc/sagent/sagent.toml
sudo install -m 0600 .env.example /etc/sagent/sagent.env
sudoedit /etc/sagent/sagent.toml /etc/sagent/sagent.env
sudo install -m 0644 systemd/sagent.service /etc/systemd/system/sagent.service
sudo systemctl daemon-reload
sudo /usr/local/bin/sagent check --config /etc/sagent/sagent.toml --env-file /etc/sagent/sagent.env
sudo systemctl enable --now sagent.service
journalctl -u sagent.service -f
```

The daemon preflights on startup and first rotates after `cycle_interval` has elapsed. The schedule persists across restarts. To run immediately, stop the service and run `sudo /usr/local/bin/sagent once --config /etc/sagent/sagent.toml --env-file /etc/sagent/sagent.env`, then start the service again. If a transaction is already pending, `once` recovers it and exits.

Logs include a readable message followed by `key=value` fields. The `step` and `operation` fields match across planning, execution, and recovery. Interactive terminals emphasize the message and dim the fields. Set `NO_COLOR=1` for plain terminal output. Under systemd, `journalctl` handles coloring by log priority. See the [complete rotation log example](docs/rotation-log-example.html) for both views.

Set `LOG_LEVEL=info` to see rotation progress or `debug` to include routine step timings. Use `trace` for maximum verbosity, `warn` or `error` for quieter output, or `off` to disable log records. The process environment takes precedence over `--env-file`. If neither sets a level, sagent uses `trace`.

## Preflight and recovery

```powershell
$env:REMNAWAVE_API_BASE = 'http://localhost:8081/api'
cargo run --locked -- check-api --env-file .env
wsl -d Ubuntu-24.04 -- cargo test --locked
```

`check-api` validates configuration, API reachability and Remnawave associations. Linux `check` also builds a rotation plan as root and exercises local preflight checks. The plan contains only the operations allowed by the validated inputs, and its log summary omits credential values. These are runtime preconditions and postconditions inspired by [Rattle contracts](https://github.com/anthropics/rattle).

The service serializes changes through its private state directory, `/var/lib/sagent` by default. It records intended changes before applying them, checks Remnawave field readback and polls the panel's node and Xray status before removing old routing or firewall entries. It rolls back failures before recording node readiness in the journal. Once readiness is recorded, it resumes any unfinished cleanup on the next healthy start. An API outage pauses new rotations and recovery. The pending journal temporarily contains REALITY keys and must stay root-only.

Coordinate manual changes to the managed Remnawave records, nginx map and UFW rules with the service. When current values conflict with a pending journal, use the journal and the service logs to reconcile the affected record or file before retrying. Keep the existing journal available until recovery completes.
