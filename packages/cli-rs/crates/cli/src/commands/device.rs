//! `link --name`, `link list`, `link remove` and `link update`: linked workers and clients through the
//! experimental device API of `--server` or the background service. Most failures print one line to stderr and exit 1,
//! matching TS's `reportDeviceError`; `link remove` without `--yes` also prints warnings before its non-TTY error
//! and exits 130 when the interactive prompt is cancelled.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use indexmap::IndexMap;
use opencode_api::client::Client;
use opencode_api::error::Error as ApiError;
use opencode_api::generated::{
    ConflictError, DeviceCapability, DeviceInfo, DeviceKind, DeviceNotFoundError, DeviceStatus, DeviceTransport,
    DeviceUpdateResult, ExperimentalDeviceRemoveInput, ExperimentalDeviceUpdateInput, ExperimentalPairCreateInput,
    ForbiddenError, InvalidRequestError, MachineRefusal, MachineUpdateMode, MachineUpdateState,
    ServiceUnavailableError,
};
use opencode_util::{bail, error, time};

use super::Context;
use super::auth::{js_length, pad_end};
use super::client::{Connected, block_on, connect};
use super::service::Local;
use super::stats::js_round;
use crate::args::{DeviceUpdateArgs, LinkCommand};
use crate::output::{Exit, print};
use crate::prompt;

const NOT_REMOVED: &str = "Device was not removed.";

/// How many devices `link update --all` asks at once.
const UPDATE_CONCURRENCY: usize = 4;

/// How `link update --wait` polls the device list: every two seconds, for at most 90.
const WAIT_INTERVAL: Duration = Duration::from_secs(2);
const WAIT_ATTEMPTS: usize = 45;

pub fn add(context: &Context, name: &str) -> error::Result<()> {
    let result = block_on(async {
        let connected = client(context).await?;
        let input = ExperimentalPairCreateInput { name: Some(name.to_owned()), worker_only: Some(true) };
        let added = connected.client.experimental_pair_create(&input).await?;
        print(&format!("{}\n", added.code))
    })
    .and_then(|result| result);
    report(result, Some(name))
}

pub fn run(context: &Context, command: &LinkCommand) -> error::Result<()> {
    let id = match command {
        LinkCommand::Pair(args) => return super::pair::run(context, args),
        LinkCommand::Remove(remove) => Some(remove.id.as_str()),
        LinkCommand::Update(update) => update.id.as_deref(),
        LinkCommand::List => None,
    };
    report(block_on(device(context, command)).and_then(|result| result), id)
}

fn report(result: error::Result<()>, id: Option<&str>) -> error::Result<()> {
    let Err(error) = result else { return Ok(()) };
    if error.is::<Exit>() {
        return Err(error);
    }
    eprintln!("{}", message(&error, id));
    Err(Exit(1).into())
}

async fn device(context: &Context, command: &LinkCommand) -> error::Result<()> {
    let connected = client(context).await?;
    let client = &connected.client;
    match command {
        LinkCommand::Pair(_) => unreachable!("handled in run"),
        LinkCommand::List => {
            print(&format!("{}\n", list_text(&client.experimental_device_list().await?, time::now_ms())))
        }
        LinkCommand::Remove(args) => remove(client, &args.id, args.yes).await,
        LinkCommand::Update(args) => {
            if update(client, args).await? {
                return Err(Exit(1).into());
            }
            Ok(())
        }
    }
}

async fn remove(client: &Client, id: &str, yes: bool) -> error::Result<()> {
    if !yes {
        let devices = client.experimental_device_list().await?;
        let target = devices.iter().find(|device| device.id == id);
        let warnings = removal_warnings(target);
        if !prompt::is_interactive() {
            for warning in &warnings {
                eprintln!("{warning}");
            }
            eprintln!("Removing device {} requires confirmation. Run interactively or pass --yes.", quote(id));
            return Err(Exit(1).into());
        }
        for warning in &warnings {
            prompt::log::warn(warning);
        }
        let label = target.map_or_else(|| id.to_owned(), |device| format!("{} ({})", display_name(device), device.id));
        match prompt::confirm(format!("Remove device {label}?")).initial_value(false).prompt() {
            Err(prompt::Cancelled) => {
                prompt::cancel(NOT_REMOVED);
                return Err(Exit(130).into());
            }
            Ok(false) => {
                prompt::log::info(NOT_REMOVED);
                return Ok(());
            }
            Ok(true) => {}
        }
    }
    client.experimental_device_remove(&ExperimentalDeviceRemoveInput { id: id.to_owned() }).await?;
    print(&format!("Removed device {id}.\n"))
}

fn removal_warnings(device: Option<&DeviceInfo>) -> Vec<String> {
    let Some(device) = device else { return Vec::new() };
    let mut warnings = Vec::new();
    if device.current {
        warnings.push("This is the current device. Removing it will immediately disconnect this session.".into());
    }
    let running = device.running_processes.unwrap_or(0);
    if is_worker(device) && running > 0 {
        warnings.push(format!(
            "Worker {} has {} that will be stopped immediately.",
            quote(&device.id),
            plural(running, "running process", "running processes"),
        ));
    }
    warnings
}

async fn update(client: &Client, args: &DeviceUpdateArgs) -> error::Result<bool> {
    let targets = select_targets(client, args).await?;
    let total = targets.len();
    let results: Vec<Option<DeviceUpdateResult>> = stream::iter(targets)
        .map(|id| async move {
            let input = ExperimentalDeviceUpdateInput {
                id: id.clone(),
                version: args.to.clone(),
                mode: Some(if args.force { MachineUpdateMode::Force } else { MachineUpdateMode::Drain }),
            };
            match client.experimental_device_update(&input).await {
                Ok(result) => {
                    let _ = print(&format!("{}\n", update_text(&result)));
                    Some(result)
                }
                Err(error) => {
                    eprintln!("{}", update_message(&error, Some(&id)));
                    None
                }
            }
        })
        .buffered(UPDATE_CONCURRENCY)
        .collect()
        .await;
    let updated: Vec<DeviceUpdateResult> = results.into_iter().flatten().collect();
    let failed = updated.len() < total;
    if !args.wait {
        return Ok(failed);
    }
    let pending: IndexMap<String, String> = updated
        .into_iter()
        .filter(|result| result.state != MachineUpdateState::UpToDate)
        .map(|result| (result.device, result.version.0))
        .collect();
    Ok(reconnect(client, pending).await? || failed)
}

async fn select_targets(client: &Client, args: &DeviceUpdateArgs) -> error::Result<Vec<String>> {
    if args.id.is_some() && args.all {
        bail!("Pass a device name or --all, not both.");
    }
    if let Some(id) = &args.id {
        return Ok(vec![id.clone()]);
    }
    if !args.all {
        bail!("Pass a device name, or --all to update every online worker.");
    }
    let mut online = Vec::new();
    for device in client.experimental_device_list().await? {
        if !is_worker(&device) {
            continue;
        }
        if matches!(device.status, DeviceStatus::Online(_)) {
            online.push(device.id);
        } else {
            let _ = print(&format!("Skipping {}: {}.\n", device.id, skip_reason(&device.status)));
        }
    }
    if online.is_empty() {
        let _ = print("No online workers to update.\n");
    }
    Ok(online)
}

fn is_worker(device: &DeviceInfo) -> bool {
    device.capabilities.as_deref().is_some_and(|caps| caps.contains(&DeviceCapability::Worker))
        || role_label(device) == "worker"
}

fn skip_reason(status: &DeviceStatus) -> String {
    match status {
        DeviceStatus::Unknown(_) => "offline".into(),
        DeviceStatus::Incompatible(_) => match details(status) {
            Some(detail) => format!("incompatible, {detail}"),
            None => "incompatible".into(),
        },
        _ => status.tag().into(),
    }
}

async fn reconnect(client: &Client, mut pending: IndexMap<String, String>) -> error::Result<bool> {
    let mut refused = false;
    let mut last: HashMap<String, DeviceStatus> = HashMap::new();
    for attempt in 0..WAIT_ATTEMPTS {
        if pending.is_empty() {
            break;
        }
        if attempt > 0 {
            tokio::time::sleep(WAIT_INTERVAL).await;
        }
        for device in client.experimental_device_list().await? {
            let Some(version) = pending.get(&device.id).cloned() else { continue };
            match &device.status {
                DeviceStatus::Online(online) if online.version.as_deref() == Some(version.as_str()) => {
                    let _ = print(&format!("{} is online on worker {version}.\n", device.id));
                    pending.shift_remove(&device.id);
                }
                DeviceStatus::Incompatible(_) => {
                    let detail = details(&device.status).map(|detail| format!(": {detail}")).unwrap_or_default();
                    eprintln!("{} came back incompatible{detail}.", device.id);
                    refused = true;
                    pending.shift_remove(&device.id);
                }
                _ => {}
            }
            last.insert(device.id, device.status);
        }
    }
    let seconds = js_round(WAIT_INTERVAL.as_secs_f64() * WAIT_ATTEMPTS as f64) as i64;
    for (id, version) in &pending {
        eprintln!("{}", timeout_line(id, version, seconds, last.get(id)));
    }
    Ok(refused || !pending.is_empty())
}

fn timeout_line(id: &str, version: &str, seconds: i64, status: Option<&DeviceStatus>) -> String {
    let now = match status {
        None | Some(DeviceStatus::Unknown(_)) => String::new(),
        Some(DeviceStatus::Online(online)) => match online.version.as_deref().filter(|version| !version.is_empty()) {
            Some(version) => format!("; it runs {version}"),
            None => "; it is online".into(),
        },
        Some(status) => format!("; it is {}", status.tag()),
    };
    format!("Timed out after {seconds}s waiting for {id} to come back on worker {version}{now}.")
}

async fn client(context: &Context) -> error::Result<Connected> {
    if context.server.standalone {
        bail!("--standalone starts a server for this command only; managing devices needs one that keeps running.");
    }
    if context.server.server.is_none() && Local::from_env()?.config().read()?.disabled == Some(true) {
        bail!("Managing devices requires the background service; run `opencode service unset disabled` first.");
    }
    connect(context).await
}

fn role_label(device: &DeviceInfo) -> &str {
    if device.kind == DeviceKind::Legacy
        || matches!(device.role.as_str(), "legacy" | "older" | "older client")
        || device.id.starts_with("old_")
    {
        return "older client";
    }
    if device.kind == DeviceKind::Worker || device.role == "worker" {
        return "worker";
    }
    if device.kind == DeviceKind::Client || device.role == "client" || device.role.is_empty() {
        return "client";
    }
    &device.role
}

fn display_name(device: &DeviceInfo) -> &str {
    if let Some(name) = device.name.as_ref().and_then(Option::as_deref).filter(|name| !name.trim().is_empty()) {
        return name;
    }
    if role_label(device) == "worker" { &device.id } else { "Client" }
}

fn list_text(devices: &[DeviceInfo], now: i64) -> String {
    if devices.is_empty() {
        return "No devices paired.".into();
    }
    let rows: Vec<_> = devices
        .iter()
        .map(|device| {
            (
                device.id.as_str(),
                display_name(device),
                role_label(device),
                status_text(device, now),
                device_details(device, now),
            )
        })
        .collect();
    let id_width = rows.iter().map(|row| js_length(row.0)).max().unwrap_or(0);
    let name_width = rows.iter().map(|row| js_length(row.1)).max().unwrap_or(0);
    let role_width = rows.iter().map(|row| js_length(row.2)).max().unwrap_or(0);
    let status_width = rows.iter().map(|row| js_length(&row.3)).max().unwrap_or(0);
    rows.iter()
        .map(|(id, name, role, status, details)| {
            let head =
                format!("{}  {}  {}", pad_end(id, id_width), pad_end(name, name_width), pad_end(role, role_width));
            match details {
                None => format!("{head}  {status}"),
                Some(details) => format!("{head}  {}  {details}", pad_end(status, status_width)),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn status_text(device: &DeviceInfo, now: i64) -> String {
    if !matches!(device.status, DeviceStatus::Unknown(_)) {
        return device.status.tag().into();
    }
    if let Some(last_seen) = device.last_seen.flatten() {
        return format!("last seen {}", relative_time(last_seen, now));
    }
    if let Some(paired_at) = device.paired_at.flatten() {
        return format!("paired {}", relative_time(paired_at, now));
    }
    "paired".into()
}

fn device_details(device: &DeviceInfo, now: i64) -> Option<String> {
    let mut parts = Vec::new();
    let platform = device.platform.as_ref().and_then(Option::as_deref).filter(|value| !value.is_empty());
    if let Some(detail) = details(&device.status) {
        parts.push(detail);
    } else if let Some(platform) = platform {
        parts.push(platform.to_owned());
    }
    match &device.status {
        DeviceStatus::Offline(_) => {
            if let Some(last_seen) = device.last_seen.flatten() {
                parts.push(format!("last seen {}", relative_time(last_seen, now)));
            }
        }
        DeviceStatus::Online(_) => {
            let running = device.running_processes.unwrap_or(0);
            if running > 0 {
                parts.push(plural(running, "running process", "running processes"));
            }
        }
        _ => {}
    }
    if device.current {
        parts.push("(current)".into());
    }
    (!parts.is_empty()).then(|| parts.join("  "))
}

fn details(status: &DeviceStatus) -> Option<String> {
    match status {
        DeviceStatus::Online(online) => {
            let carrier = online.connection.as_ref().and_then(|connection| {
                let (path, rtt) = match connection {
                    DeviceTransport::BloodP2p(p2p) => (
                        p2p.route.as_ref().map(|r| r.path.as_str().to_string()),
                        p2p.route.as_ref().map(|r| format!("{}ms", js_round(r.rtt) as i64)),
                    ),
                    DeviceTransport::P2p(p2p) => (
                        p2p.route.as_ref().map(|r| r.path.as_str().to_string()),
                        p2p.route.as_ref().and_then(|r| r.rtt.map(|ms| format!("{}ms", js_round(ms) as i64))),
                    ),
                    DeviceTransport::Websocket(_) | DeviceTransport::Http(_) => (None, None),
                    DeviceTransport::Unknown(_) => return None,
                };
                Some(
                    [Some(connection.tag().to_string()), path, rtt].into_iter().flatten().collect::<Vec<_>>().join(" "),
                )
            });
            let platform = match (
                online.os.as_deref().filter(|value| !value.is_empty()),
                online.arch.as_deref().filter(|value| !value.is_empty()),
            ) {
                (Some(os), Some(arch)) => Some(format!("{os}/{arch}")),
                (Some(os), None) => Some(os.to_owned()),
                (None, Some(arch)) => Some(arch.to_owned()),
                (None, None) => None,
            };
            let version =
                online.version.as_deref().filter(|version| !version.is_empty()).map(|version| format!("v{version}"));
            let joined = [platform, version, carrier].into_iter().flatten().collect::<Vec<_>>().join("  ");
            (!joined.is_empty()).then_some(joined)
        }
        DeviceStatus::Incompatible(incompatible) => match &incompatible.reason {
            MachineRefusal::ProtocolMismatch(reason) => Some(format!(
                "worker speaks protocol {}, this server needs {}; {}",
                reason.worker,
                reason.server,
                if reason.worker < reason.server {
                    "update opencode-link on that device"
                } else {
                    "update OpenCode on this server"
                }
            )),
            MachineRefusal::ProtocolError(_) => {
                Some("worker sent a first message this server can't read; update opencode-link on that device".into())
            }
            MachineRefusal::Unknown(_) => None,
        },
        _ => None,
    }
}

fn relative_time(timestamp_ms: i64, now: i64) -> String {
    let diff = now.saturating_sub(timestamp_ms).max(0);
    if diff < 60_000 {
        return "just now".into();
    }
    if diff < 3_600_000 {
        return format!("{}m ago", diff / 60_000);
    }
    if diff < 86_400_000 {
        return format!("{}h ago", diff / 3_600_000);
    }
    format!("{}d ago", diff / 86_400_000)
}

fn update_text(result: &DeviceUpdateResult) -> String {
    let (device, version) = (&result.device, result.version.as_str());
    match &result.state {
        MachineUpdateState::UpToDate => format!("{device} already runs worker {version}."),
        MachineUpdateState::Downloading => format!("{device} is downloading worker {version}."),
        MachineUpdateState::Draining => format!(
            "{device} has worker {version} ready and restarts once {} and {} finish.",
            plural(result.running_processes.unwrap_or(0), "running command", "running commands"),
            plural(result.active_forwards.unwrap_or(0), "port forward", "port forwards"),
        ),
        MachineUpdateState::Restarting => format!("{device} is restarting on worker {version}."),
        MachineUpdateState::Unknown(state) => format!("{device} is {state} worker {version}."),
    }
}

fn plural(count: i64, singular: &str, plural_form: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural_form })
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

fn update_message(api: &ApiError, id: Option<&str>) -> String {
    if let Some(declared) = api.declared()
        && (declared.is::<ConflictError>() || declared.is::<ServiceUnavailableError>())
    {
        return api.error_message();
    }
    api_message(api, id)
}

fn message(error: &error::Error, id: Option<&str>) -> String {
    let Some(api) = error.downcast_ref::<ApiError>() else { return error.to_string() };
    api_message(api, id)
}

fn api_message(api: &ApiError, id: Option<&str>) -> String {
    let Some(declared) = api.declared() else { return api.error_message() };
    if declared.is::<ForbiddenError>() {
        let text = api.error_message();
        if text.to_ascii_lowercase().contains("policy") {
            return text;
        }
        return "Devices are experimental and disabled on this server. Turn them on with OPENCODE_FLAGS=devices or experimental.devices: true in your config.".into();
    }
    if declared.decode::<InvalidRequestError>().is_ok_and(|invalid| invalid.kind.as_deref() == Some("invalid_name")) {
        let label = id.map_or_else(|| "That name".to_string(), quote);
        return format!(
            "{label} is not a valid device name. Use lowercase letters, digits, and hyphens, starting with a letter, 2 to 63 characters, and not \"local\"."
        );
    }
    if let Ok(missing) = declared.decode::<DeviceNotFoundError>() {
        return format!("No device {}.", quote(id.unwrap_or(&missing.device)));
    }
    if let Ok(conflict) = declared.decode::<ConflictError>() {
        let target = id.or(conflict.resource.as_deref());
        let label = target.map_or_else(|| "This device".to_string(), |target| format!("Device {}", quote(target)));
        let remove_cmd = target
            .map_or_else(|| "opencode link remove <id>".to_string(), |target| format!("opencode link remove {target}"));
        return format!("{label} is already paired. Run `{remove_cmd}` first, then add it again.");
    }
    api.error_message()
}

#[cfg(test)]
mod tests {
    use opencode_api::error::DeclaredError;
    use serde_json::json;

    use super::*;

    fn info(value: serde_json::Value) -> DeviceInfo {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn list_formats_columns_details_and_relative_time() {
        let now = 1_800_000_000_000;
        assert_eq!(list_text(&[], now), "No devices paired.");
        let devices = [
            info(json!({
                "id": "gpu", "role": "worker", "kind": "worker", "current": false, "runningProcesses": 2,
                "status": { "type": "online", "os": "linux", "arch": "x64", "version": "0.3.0",
                    "connection": { "type": "blood-p2p", "route": { "path": "direct", "rtt": 12.4 } } },
            })),
            info(json!({
                "id": "dev_1", "name": "A’s Mac", "role": "client", "kind": "client", "current": true,
                "platform": "darwin/arm64", "lastSeen": now - 2 * 3_600_000, "status": { "type": "offline" },
            })),
            info(json!({
                "id": "old_1", "name": "  ", "role": "client", "kind": "legacy", "current": false,
                "lastSeen": now - 20_000, "status": { "type": "offline" },
            })),
            info(json!({
                "id": "solo", "role": "worker", "kind": "worker", "current": false,
                "status": { "type": "online", "os": "linux" },
            })),
        ];
        assert_eq!(
            list_text(&devices, now),
            [
                "gpu    gpu      worker        online   linux/x64  v0.3.0  blood-p2p direct 12ms  2 running processes",
                "dev_1  A’s Mac  client        offline  darwin/arm64  last seen 2h ago  (current)",
                "old_1  Client   older client  offline  last seen just now",
                "solo   solo     worker        online   linux",
            ]
            .join("\n")
        );
        assert_eq!(relative_time(now - 5 * 60_000, now), "5m ago");
        assert_eq!(relative_time(now - 3 * 86_400_000, now), "3d ago");
        assert_eq!(relative_time(now + 10_000, now), "just now");
    }

    #[test]
    fn removal_warnings_match_typescript() {
        let busy = info(json!({
            "id": "gpu", "role": "worker", "kind": "worker", "current": true, "runningProcesses": 1,
            "status": { "type": "online" },
        }));
        assert_eq!(
            removal_warnings(Some(&busy)),
            [
                "This is the current device. Removing it will immediately disconnect this session.",
                "Worker \"gpu\" has 1 running process that will be stopped immediately.",
            ]
        );
        let linked = info(json!({
            "id": "dev_desk", "role": "desktop", "kind": "client", "capabilities": ["client", "worker"],
            "workerId": "studio", "current": false, "runningProcesses": 2, "status": { "type": "online" },
        }));
        assert_eq!(
            removal_warnings(Some(&linked)),
            ["Worker \"dev_desk\" has 2 running processes that will be stopped immediately."]
        );
        assert!(removal_warnings(None).is_empty());
    }

    #[test]
    fn error_messages_match_typescript() {
        let declared = |status, body| error::Error::new(ApiError::Declared(Box::new(DeclaredError::new(status, body))));
        let policy = declared(403, json!({ "_tag": "ForbiddenError", "message": "Blocked by Policy: denied" }));
        assert_eq!(message(&policy, None), "Blocked by Policy: denied");
        let disabled = declared(403, json!({ "_tag": "ForbiddenError", "message": "disabled" }));
        assert!(message(&disabled, None).contains("OPENCODE_FLAGS=devices"));
        let conflict = declared(409, json!({ "_tag": "ConflictError", "resource": "gpu", "message": "paired" }));
        assert_eq!(
            message(&conflict, None),
            "Device \"gpu\" is already paired. Run `opencode link remove gpu` first, then add it again."
        );
    }
}
