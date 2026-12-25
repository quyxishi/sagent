use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use eyre::{Result, WrapErr, ensure, eyre};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    api::{Api, Node, Snapshot},
    config::Config,
    elog::format_duration,
    linux::{self, UfwRule},
    plan::{Change, FileReload, NODE_TIMEOUT, Plan, Resource, Step, StepEvent},
};

const STATE_VERSION: u32 = 2;

#[derive(Deserialize, Serialize)]
struct Pending {
    plan: Plan,
    attempted: usize,

    #[serde(default)]
    ready_to_finalize: bool,
}

#[derive(Deserialize, Serialize)]
struct State {
    version: u32,
    panel: String,
    profile: Uuid,
    node: Uuid,
    last_cycle: u64,
    pending: Option<Pending>,
}

struct Store {
    file: PathBuf,
    _lock: File,
}

impl Store {
    fn open(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "state directory must be absolute");

        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
            Err(error) => {
                return Err(error)
                    .wrap_err_with(|| format!("create state directory {}", path.display()));
            }
        }

        let metadata: fs::Metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o077 == 0,
            "state directory must be a root-owned private directory"
        );

        for parent in path.ancestors().skip(1) {
            let metadata: fs::Metadata = fs::symlink_metadata(parent)?;
            ensure!(
                metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
                "state directory needs root-owned parents without group/world write"
            );
        }

        // *

        let lock_path: PathBuf = path.join("rotation.lock");
        validate_private_file(&lock_path)?;

        let lock: File = OpenOptions::new()
            .create(true)
            .truncate(false)
            .mode(0o600)
            .read(true)
            .write(true)
            .open(lock_path)?;
        lock.try_lock()
            .wrap_err("state directory is locked by another sagent process")?;

        Ok(Self {
            file: path.join("rotation.json"),
            _lock: lock,
        })
    }

    fn load(&self, api: &Api, cfg: &Config) -> Result<State> {
        let r: &crate::config::Remnawave = &cfg.remnawave;
        if !validate_private_file(&self.file)? {
            let state: State = State {
                version: STATE_VERSION,
                panel: api.base().into(),
                profile: r.config_profile_uuid,
                node: r.cycle_ipv4_node_uuid,
                last_cycle: now(),
                pending: None,
            };
            self.save(&state)?;

            return Ok(state);
        }

        let state: State = self.read()?;
        ensure!(
            matches!(state.version, 1 | STATE_VERSION),
            "unsupported rotation journal version"
        );
        ensure!(
            state.panel == api.base()
                && state.profile == r.config_profile_uuid
                && state.node == r.cycle_ipv4_node_uuid,
            "state directory belongs to another panel, profile or node"
        );

        if let Some(pending) = &state.pending {
            ensure!(
                pending.plan.node == state.node
                    && pending.plan.profile == state.profile
                    && pending.attempted <= pending.plan.steps.len(),
                "invalid pending rotation state"
            );

            if pending.ready_to_finalize {
                ensure!(
                    state.version == STATE_VERSION
                        && pending.plan.steps[..pending.attempted]
                            .iter()
                            .any(|step: &Step| matches!(step, Step::WaitForNode)),
                    "invalid rotation finalization state"
                );
            }
        }

        Ok(state)
    }

    fn read(&self) -> Result<State> {
        serde_json::from_slice(&fs::read(&self.file)?)
            .map_err(|_| eyre!("invalid persisted rotation journal {}", self.file.display()))
    }

    fn save(&self, state: &State) -> Result<()> {
        linux::write_atomic(&self.file, &serde_json::to_vec(state)?, None)
            .wrap_err("persist rotation journal")
    }
}

fn validate_private_file(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file()
                    && metadata.nlink() == 1
                    && metadata.uid() == 0
                    && metadata.mode() & 0o077 == 0,
                "{} must be a private root-owned regular file",
                path.display()
            );

            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

// *

pub fn run(
    api: &Api,
    cfg: &Config,
    state_dir: &Path,
    watchdog: Duration,
    once: bool,
) -> Result<()> {
    let stopping: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stopping))?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stopping))?;

    let store: Store = Store::open(state_dir)?;
    let mut startup_check: bool = true;
    let mut online: bool = true;

    while !stopping.load(Ordering::Relaxed) {
        if let Err(error) = api.health() {
            if once {
                return Err(error);
            }

            if online {
                log::warn!(
                    event = "rotation_paused", phase = "api_health",
                    retry_in_s = watchdog.as_secs(),
                    error:% = format_args!("{error:#}");
                    "Rotation paused because the Remnawave API health check failed"
                );
            }

            online = false;
            pause(watchdog, &stopping);
            continue;
        }

        if !online {
            log::info!(event = "api_reachable"; "Remnawave API is reachable again");
            online = true;
        }

        // *

        let mut state: State = store.load(api, cfg)?;
        if state.pending.is_some() {
            let result: Result<()> = recover(&store, api, &mut state, &stopping);
            if once {
                return result;
            }

            if let Err(error) = result {
                log::error!(
                    event = "recovery_pending", retry_in_s = watchdog.as_secs(),
                    error:% = format_args!("{error:#}");
                    "Rotation recovery is pending. Retrying in {}",
                    format_duration(watchdog)
                );
                pause(watchdog, &stopping);
                continue;
            }
        }

        // *

        let elapsed: Duration = Duration::from_secs(now().saturating_sub(state.last_cycle));
        let due: Duration = cfg.cycle_interval.saturating_sub(elapsed);

        if startup_check || once || due.is_zero() {
            let result: Result<()> = api
                .snapshot(cfg)
                .and_then(|snapshot: Snapshot| Plan::prepare(cfg, snapshot))
                .and_then(|plan: Plan| {
                    if once || due.is_zero() {
                        plan.summary();
                        apply(&store, api, &mut state, plan, &stopping)
                    } else {
                        log::info!(
                            event = "startup_preflight_passed", next_rotation_in_s = due.as_secs(),
                            node:% = plan.node, profile:% = plan.profile;
                            "Startup preflight passed. First rotation is due in {}",
                            format_duration(due)
                        );

                        Ok(())
                    }
                });

            if once {
                return result;
            }

            if let Err(error) = result {
                log::error!(
                    event = "rotation_paused", retry_in_s = watchdog.as_secs(),
                    error:% = format_args!("{error:#}");
                    "Rotation paused. Retrying in {}",
                    format_duration(watchdog)
                );
                pause(watchdog, &stopping);
                continue;
            }

            startup_check = false;
        }

        let remaining: Duration = cfg
            .cycle_interval
            .saturating_sub(Duration::from_secs(now().saturating_sub(state.last_cycle)));

        pause(remaining.min(watchdog), &stopping);
    }

    Ok(())
}

// *

fn apply(
    store: &Store,
    api: &Api,
    state: &mut State,
    plan: Plan,
    stopping: &AtomicBool,
) -> Result<()> {
    let started: Instant = Instant::now();
    ensure!(
        state.pending.is_none(),
        "recover the previous rotation before applying another"
    );

    if let Some(ip) = plan.new_ipv4 {
        ensure!(
            linux::local_ipv4(&plan.interface)?.contains(&ip),
            "selected IPv4 disappeared from the interface"
        );
    }

    if plan.steps.is_empty() {
        state.last_cycle = now();
        store.save(state)?;
        log::info!(
            event = "rotation_skipped", node:% = plan.node, reason = "no_changes";
            "Rotation skipped because the plan has no changes"
        );
        return Ok(());
    }

    // *

    state.pending = Some(Pending {
        plan,
        attempted: 0,
        ready_to_finalize: false,
    });
    store.save(state)?;

    if let Err(error) = apply_until_ready(store, api, state, stopping) {
        log::error!(
            event = "rotation_failed", phase = "apply", node:% = state.node,
            elapsed_ms = started.elapsed().as_millis(), error:% = format_args!("{error:#}");
            "Rotation failed before node readiness"
        );
        // If a write returned an I/O error, check whether the journal update reached disk.
        *state = store.read().wrap_err("cannot read journal for rollback")?;
        let recovery: Result<()> = recover(store, api, state, stopping);
        return match recovery {
            Ok(()) => Err(error.wrap_err("rotation rolled back")),
            Err(recovery) => {
                Err(error.wrap_err(format!("rotation rollback remains pending ({recovery:#})")))
            }
        };
    }

    // *

    // Keep a durable boundary between rollback and cleanup before removing old routes.
    state.version = STATE_VERSION;
    state
        .pending
        .as_mut()
        .ok_or_else(|| eyre!("missing active rotation"))?
        .ready_to_finalize = true;
    store.save(state)?;

    finish_rotation(store, api, state, stopping, started, false)
}

fn run_step<T>(
    plan: &Plan,
    index: usize,
    phase: &str,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    plan.log_step(index, phase, StepEvent::Started, module_path!());
    let started: Instant = Instant::now();
    let result: Result<T> = operation();

    let event: StepEvent<'_> = match &result {
        Ok(_) => StepEvent::Completed(started.elapsed()),
        Err(error) => StepEvent::Failed(error),
    };
    plan.log_step(index, phase, event, module_path!());

    result
}

fn apply_until_ready(
    store: &Store,
    api: &Api,
    state: &mut State,
    stopping: &AtomicBool,
) -> Result<()> {
    let mut xray_baseline: Option<XrayReadiness> = None;

    loop {
        ensure!(
            !stopping.load(Ordering::Relaxed),
            "stop requested during rotation"
        );

        let pending: &mut Pending = state
            .pending
            .as_mut()
            .ok_or_else(|| eyre!("missing active rotation"))?;
        let index: usize = pending.attempted;
        let step: &Step = pending
            .plan
            .steps
            .get(index)
            .ok_or_else(|| eyre!("rotation plan has no readiness step"))?;

        check_step(api, &pending.plan, step)
            .wrap_err_with(|| format!("precheck {}", step.label()))
            .inspect_err(|error| {
                pending
                    .plan
                    .log_step(index, "precheck", StepEvent::Failed(error), module_path!());
            })?;

        // *

        pending.attempted += 1;
        let plan: &Plan = &state
            .pending
            .as_ref()
            .ok_or_else(|| eyre!("missing active rotation"))?
            .plan;
        store.save(state).inspect_err(|error| {
            plan.log_step(index, "journal", StepEvent::Failed(error), module_path!());
        })?;

        let step: &Step = &plan.steps[index];
        if matches!(step, Step::WaitForNode) {
            return run_step(plan, index, "apply", || {
                wait_for_node(api, plan, xray_baseline.as_ref(), stopping)
            });
        } else if let Some(baseline) = run_step(plan, index, "apply", || {
            change_step(api, plan, step, false).wrap_err_with(|| format!("apply {}", step.label()))
        })? {
            xray_baseline = Some(baseline);
        }
    }
}

fn finish_rotation(
    store: &Store,
    api: &Api,
    state: &mut State,
    stopping: &AtomicBool,
    started: Instant,
    resumed: bool,
) -> Result<()> {
    let phase: &str = if resumed {
        "resumed_cleanup"
    } else {
        "cleanup"
    };
    while let Some(pending) = &mut state.pending {
        let Some(step): Option<&Step> = pending.plan.steps.get(pending.attempted) else {
            break;
        };
        ensure!(
            !stopping.load(Ordering::Relaxed),
            "stop requested during rotation cleanup"
        );
        ensure!(
            matches!(step, Step::File { .. } | Step::Firewall { add: false, .. }),
            "unexpected step after node readiness"
        );
        run_step(&pending.plan, pending.attempted, phase, || {
            change_step(api, &pending.plan, step, false)
                .wrap_err_with(|| format!("apply {}", step.label()))
        })?;

        // Cleanup is idempotent and can be repeated if persisting progress fails.
        pending.attempted += 1;
        store.save(state)?;
    }

    let pending: Pending = state
        .pending
        .take()
        .ok_or_else(|| eyre!("missing active rotation"))?;

    state.last_cycle = now();
    store.save(state)?;

    // *

    let steps: usize = pending.plan.steps.len();
    let elapsed: Duration = started.elapsed();
    let target: String = pending
        .plan
        .new_ipv4
        .map_or_else(String::new, |ip| format!(" to {ip}"));

    let duration: f64 = elapsed.as_secs_f64();

    if resumed {
        log::info!(
            event = "rotation_completed", phase, steps, node:% = pending.plan.node,
            address = pending.plan.address.as_str(), elapsed_ms = elapsed.as_millis();
            "Rotation{target} completed after resuming cleanup ({duration:.1}s since recovery began)"
        );
    } else {
        log::info!(
            event = "rotation_completed", steps, node:% = pending.plan.node,
            address = pending.plan.address.as_str(), elapsed_ms = elapsed.as_millis();
            "Rotation{target} completed in {duration:.1}s"
        );
    }

    Ok(())
}

fn recover(store: &Store, api: &Api, state: &mut State, stopping: &AtomicBool) -> Result<()> {
    let started: Instant = Instant::now();

    if let Some(pending) = &state.pending
        && pending.ready_to_finalize
    {
        log::info!(
            event = "cleanup_resumed", node:% = pending.plan.node,
            remaining_steps = pending.plan.steps.len() - pending.attempted;
            "Resuming rotation cleanup for node {}",
            pending.plan.node
        );

        if pending.attempted < pending.plan.steps.len() {
            let index: usize = pending.plan.steps[..pending.attempted]
                .iter()
                .position(|step| matches!(step, Step::WaitForNode))
                .ok_or_else(|| eyre!("rotation plan has no readiness step"))?;
            run_step(&pending.plan, index, "resumed_cleanup", || {
                wait_for_node(api, &pending.plan, None, stopping)
                    .wrap_err("recheck node before resuming cleanup")
            })?;
        }

        return finish_rotation(store, api, state, stopping, started, true);
    }

    // *

    let mut rolled_back: usize = 0;

    while let Some(pending) = &state.pending {
        if pending.attempted == 0 {
            break;
        }

        let index: usize = pending.attempted - 1;
        let step: &Step = &pending.plan.steps[index];

        run_step(&pending.plan, index, "rollback", || {
            change_step(api, &pending.plan, step, true)
                .wrap_err_with(|| format!("roll back {}", step.label()))
        })?;

        state
            .pending
            .as_mut()
            .ok_or_else(|| eyre!("missing active rotation"))?
            .attempted = index;

        store.save(state)?;
        rolled_back += 1;
    }

    state.pending = None;
    store.save(state)?;

    log::info!(
        event = "rollback_completed", steps = rolled_back, node:% = state.node,
        elapsed_ms = started.elapsed().as_millis();
        "Rollback completed for node {} after processing {rolled_back} steps",
        state.node
    );

    Ok(())
}

// *

fn check_step(api: &Api, plan: &Plan, step: &Step) -> Result<()> {
    match step {
        Step::Api {
            resource,
            uuid,
            fields,
        } => {
            let current: Value = api_fields(api, plan, *resource, *uuid, &fields.before)?;
            ensure!(
                current == fields.before,
                "{} changed since preflight",
                resource.label()
            );
        }

        Step::File { path, contents, .. } => {
            let (resolved, current): (PathBuf, String) = linux::managed_file(path)?;
            ensure!(
                resolved == *path && current == contents.before,
                "{} changed since preflight",
                path.display()
            );
        }

        Step::Firewall { rule, add } => {
            let rules: Vec<UfwRule> = linux::ufw_rules()?;
            if *add {
                rule.ensure_additive(&rules)?;
            }
            ensure!(
                rule.present(&rules) != *add,
                "UFW rules changed since preflight"
            );
        }

        Step::RestartContainer { .. } | Step::WaitForNode => (),
    }

    Ok(())
}

fn change_step(
    api: &Api,
    plan: &Plan,
    step: &Step,
    reverse: bool,
) -> Result<Option<XrayReadiness>> {
    match step {
        Step::Api {
            resource,
            uuid,
            fields,
        } => {
            let (from, to): (&Value, &Value) = order(fields, reverse);
            let current: Value = api_fields(api, plan, *resource, *uuid, from)?;
            let xray_baseline: Option<XrayReadiness> =
                if !reverse && matches!(resource, Resource::Profile) {
                    Some(XrayReadiness::before_change(api, plan.node)?)
                } else {
                    None
                };

            if current == *to {
                return Ok(xray_baseline);
            }

            ensure!(
                current == *from,
                "{} conflicts with the rotation journal",
                resource.label()
            );

            let mut payload: Value = to.clone();
            payload["uuid"] = json!(uuid);
            api.patch(resource.path(), &payload)?;

            ensure!(
                api_fields(api, plan, *resource, *uuid, to)? == *to,
                "Remnawave {} update did not persist the requested fields",
                resource.label()
            );

            return Ok(xray_baseline);
        }

        Step::File {
            path,
            contents,
            reload,
        } => {
            let (from, to): (&String, &String) = order(contents, reverse);
            let (resolved, current): (PathBuf, String) = linux::managed_file(path)?;

            ensure!(
                resolved == *path && (current == *from || current == *to),
                "{} conflicts with the rotation journal",
                path.display()
            );

            if current != *to {
                linux::write_atomic(path, to.as_bytes(), Some(&fs::metadata(path)?))
                    .wrap_err_with(|| format!("replace {}", path.display()))?;
            }

            // Repeat reload on recovery even if the file was already restored before a crash.
            match reload {
                FileReload::Nginx { restart } => {
                    linux::command("nginx", &["-t", "-q"])?;
                    linux::nginx_service(if *restart {
                        linux::NginxAction::Restart
                    } else {
                        linux::NginxAction::Reload
                    })?;
                }
                FileReload::Ufw => {
                    linux::command("ufw", &["reload"])?;
                }
            }
        }

        Step::Firewall { rule, add } => {
            let desired: bool = *add != reverse;
            let rules: Vec<UfwRule> = linux::ufw_rules()?;

            if desired {
                rule.ensure_additive(&rules)?;
            }

            if rule.present(&rules) != desired {
                rule.change(desired, false)?;
                ensure!(
                    rule.present(&linux::ufw_rules()?) == desired,
                    "UFW rule did not reach the requested state"
                );
            }
        }

        Step::RestartContainer { name } if !reverse => {
            linux::docker(&["restart", "--time", "15", "--", name])?;
            linux::docker_check(name)?;

            let xray_baseline: XrayReadiness = XrayReadiness::before_change(api, plan.node)?;
            api.restart_node(plan.node)?;

            return Ok(Some(xray_baseline));
        }

        Step::RestartContainer { .. } | Step::WaitForNode => (),
    }

    Ok(None)
}

fn api_fields(
    api: &Api,
    plan: &Plan,
    resource: Resource,
    uuid: Uuid,
    fields: &Value,
) -> Result<Value> {
    let current: Value = api.get(&format!("{}/{uuid}", resource.path()))?;
    ensure!(
        current["uuid"] == json!(uuid),
        "API returned an unexpected {} UUID",
        resource.label()
    );

    match resource {
        Resource::Profile => {
            let nodes: &Vec<Value> = current["nodes"]
                .as_array()
                .ok_or_else(|| eyre!("missing attached profile nodes"))?;

            ensure!(
                nodes.len() == 1 && nodes[0]["uuid"] == json!(plan.node),
                "profile is no longer dedicated to this node"
            );
        }

        Resource::Node => {
            ensure!(
                current.pointer("/configProfile/activeConfigProfileUuid")
                    == Some(&json!(plan.profile)),
                "node profile changed since preflight"
            );
        }

        Resource::Host => {
            ensure!(
                current.pointer("/inbound/configProfileUuid") == Some(&json!(plan.profile)),
                "host profile changed since preflight"
            );
        }
    }
    let fields: &serde_json::Map<String, Value> = fields
        .as_object()
        .ok_or_else(|| eyre!("expected object in API rotation state"))?;

    let mut selected: serde_json::Map<String, Value> = serde_json::Map::new();
    for key in fields.keys() {
        selected.insert(
            key.clone(),
            current
                .get(key)
                .ok_or_else(|| eyre!("API response omitted a required {} field", resource.label()))?
                .clone(),
        );
    }

    Ok(Value::Object(selected))
}

// *

struct XrayReadiness {
    requested_at: Instant,
    status_change: Option<String>,
}

impl XrayReadiness {
    fn before_change(api: &Api, node: Uuid) -> Result<Self> {
        let current: Node = api.get(&format!("nodes/{node}"))?;
        ensure!(current.uuid == node, "API returned an unexpected node UUID");
        Ok(Self {
            requested_at: Instant::now(),
            status_change: current.last_status_change,
        })
    }

    fn ready(&self, node: &Node, observed_at: Instant) -> bool {
        // The panel updates lastStatusChange when its start job completes. Uptime
        // alone can be an unchanged cached sample from before that job.
        node.last_status_change.is_some()
            && node.last_status_change != self.status_change
            && node.xray_uptime.is_some_and(|seconds: u64| {
                seconds > 0 && seconds <= observed_at.duration_since(self.requested_at).as_secs()
            })
    }
}

fn wait_for_node(
    api: &Api,
    plan: &Plan,
    xray_baseline: Option<&XrayReadiness>,
    stopping: &AtomicBool,
) -> Result<()> {
    let wait_since: Instant = Instant::now();
    let route: String = format!("nodes/{}", plan.node);

    while wait_since.elapsed() < NODE_TIMEOUT {
        ensure!(
            !stopping.load(Ordering::Relaxed),
            "stop requested while waiting for the node"
        );

        if let Some(ip) = plan.new_ipv4 {
            ensure!(
                linux::local_ipv4(&plan.interface)?.contains(&ip),
                "selected IPv4 disappeared from the interface"
            );
        }

        if let Ok(node) = api.get::<Node>(&route)
            && node.uuid == plan.node
            && node.config_profile.active_config_profile_uuid == Some(plan.profile)
            && node.address == plan.address
            && !node.is_disabled
            && node.is_connected
            && !node.is_connecting
            && xray_baseline
                .is_none_or(|baseline: &XrayReadiness| baseline.ready(&node, Instant::now()))
        {
            return Ok(());
        }

        pause(Duration::from_secs(3), stopping);
    }

    Err(eyre!(
        "Remnawave did not report the node ready within {} seconds",
        NODE_TIMEOUT.as_secs()
    ))
}

fn order<T>(change: &Change<T>, reverse: bool) -> (&T, &T) {
    if reverse {
        (&change.after, &change.before)
    } else {
        (&change.before, &change.after)
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn pause(duration: Duration, stopping: &AtomicBool) {
    let started: Instant = Instant::now();

    while !stopping.load(Ordering::Relaxed) {
        let remaining: Duration = duration.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break;
        }

        thread::sleep(remaining.min(Duration::from_secs(1)));
    }
}

// *

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_rejects_a_boot_during_earlier_rotation_steps() {
        let rotation_started: Instant = Instant::now();
        let requested_at: Instant = rotation_started + Duration::from_secs(30);
        let readiness: XrayReadiness = XrayReadiness {
            requested_at,
            status_change: Some("2026-01-01T00:00:20.000Z".into()),
        };

        let mut node: Node = serde_json::from_value(json!({
            "uuid": Uuid::nil(), "address": "192.0.2.1",
            "isConnected": true, "isDisabled": false, "isConnecting": false,
            "lastStatusChange": readiness.status_change,
            "xrayUptime": 15,
            "configProfile": {"activeConfigProfileUuid": Uuid::nil(), "activeInbounds": []},
        }))
        .unwrap();

        assert!(!readiness.ready(&node, requested_at + Duration::from_secs(5)));
        // The same old sample now fits the uptime window, but no start job finished.
        assert!(!readiness.ready(&node, requested_at + Duration::from_secs(20)));

        node.last_status_change = Some("2026-01-01T00:00:51.000Z".into());
        node.xray_uptime = Some(0);

        assert!(!readiness.ready(&node, requested_at + Duration::from_secs(25)));

        node.xray_uptime = Some(4);

        assert!(readiness.ready(&node, requested_at + Duration::from_secs(25)));
    }

    #[test]
    fn recovery_finishes_a_verified_rotation_after_the_final_save_fails() {
        let temp: tempfile::TempDir = tempfile::tempdir().unwrap();
        let directory: PathBuf = temp.path().join("active");
        let unavailable: PathBuf = temp.path().join("unavailable");
        fs::create_dir(&directory).unwrap();

        let store: Store = Store {
            file: directory.join("rotation.json"),
            _lock: tempfile::tempfile().unwrap(),
        };

        let api: Api = Api::new(&crate::config::ApiSettings {
            base: "http://127.0.0.1:1/api/".parse().unwrap(),
            token: "test-token".into(),
            watchdog: Duration::from_secs(1),
        })
        .unwrap();

        let stopping: AtomicBool = AtomicBool::new(false);
        let mut state: State = State {
            version: STATE_VERSION,
            panel: api.base().into(),
            profile: Uuid::nil(),
            node: Uuid::nil(),
            last_cycle: 1,
            pending: Some(Pending {
                plan: Plan {
                    node: Uuid::nil(),
                    profile: Uuid::nil(),
                    address: "192.0.2.2".into(),
                    interface: "eth0".into(),
                    new_ipv4: None,
                    steps: vec![
                        Step::Api {
                            resource: Resource::Node,
                            uuid: Uuid::nil(),
                            fields: Change {
                                before: json!({"address": "192.0.2.1"}),
                                after: json!({"address": "192.0.2.2"}),
                            },
                        },
                        Step::WaitForNode,
                    ],
                },
                attempted: 2,
                ready_to_finalize: true,
            }),
        };

        store.save(&state).unwrap();

        // *

        fs::rename(&directory, &unavailable).unwrap();

        let error: eyre::Report =
            finish_rotation(&store, &api, &mut state, &stopping, Instant::now(), false)
                .unwrap_err();

        assert!(error.to_string().contains("persist rotation journal"));

        fs::rename(&unavailable, &directory).unwrap();

        let mut reloaded: State = store.read().unwrap();
        assert!(reloaded.pending.as_ref().unwrap().ready_to_finalize);

        // An attempted rollback would have contacted the API and failed.
        recover(&store, &api, &mut reloaded, &stopping).unwrap();

        let completed: State = store.read().unwrap();

        assert!(completed.pending.is_none());
        assert!(completed.last_cycle > 1);
    }
}
