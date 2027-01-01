//! `device add`, `device list`, `device remove` and `device update`: paired workers and clients through the
//! experimental device API of `--server` or the background service. Every failure prints one line to stderr and
//! exits 1, matching TS's `reportDeviceError`.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use indexmap::IndexMap;
use opencode_api::client::Client;
use opencode_api::error::Error as ApiError;
use opencode_api::generated::{
    ConflictError, DeviceCapability, DeviceInfo, DeviceNotFoundError, DeviceStatus, DeviceTransport,
    DeviceUpdateResult, ExperimentalDeviceAddInput, ExperimentalDeviceRemoveInput, ExperimentalDeviceUpdateInput,
    ForbiddenError, InvalidRequestError, MachineRefusal, MachineUpdateMode, MachineUpdateState,
    ServiceUnavailableError,
};
use opencode_util::{bail, error};

use super::Context;
use super::client::{Connected, block_on, connect};
use super::service::Local;
use super::stats::js_round;
use crate::args::{DeviceArgs, DeviceCommand, DeviceUpdateArgs};
use crate::output::{Exit, print};

/// How many devices `device update --all` asks at once.
const UPDATE_CONCURRENCY: usize = 4;

/// How `device update --wait` polls the device list: every two seconds, for at most 90.
const WAIT_INTERVAL: Duration = Duration::from_secs(2);
const WAIT_ATTEMPTS: usize = 45;

pub fn run(context: &Context, args: &DeviceArgs) -> error::Result<()> {
    let Some(command) = &args.command else { return crate::help::print(&["device"]) };
    let id = match command {
        DeviceCommand::Add(add) => Some(add.name.as_str()),
        DeviceCommand::Remove(remove) => Some(remove.id.as_str()),
        DeviceCommand::Update(update) => update.id.as_deref(),
        DeviceCommand::List => None,
    };
    let Err(error) = block_on(device(context, command)).and_then(|result| result) else { return Ok(()) };
    if error.is::<Exit>() {
        return Err(error);
    }
    eprintln!("{}", message(&error, id));
    Err(Exit(1).into())
}

async fn device(context: &Context, command: &DeviceCommand) -> error::Result<()> {
    let connected = client(context).await?;
    let client = &connected.client;
    match command {
        DeviceCommand::Add(args) => {
            let input = ExperimentalDeviceAddInput { name: args.name.clone() };
            let added = client.experimental_device_add(&input).await?;
            print(&format!("{}\n", added.code))
        }
        DeviceCommand::List => print(&format!("{}\n", list_text(&client.experimental_device_list().await?))),
        DeviceCommand::Remove(args) => {
            if !args.yes {
                bail!("Removing device {} requires --yes.", serde_json::to_string(&args.id).unwrap_or_default());
            }
            client.experimental_device_remove(&ExperimentalDeviceRemoveInput { id: args.id.clone() }).await?;
            print(&format!("Removed device {}.\n", args.id))
        }
        DeviceCommand::Update(args) => {
            if update(client, args).await? {
                return Err(Exit(1).into());
            }
            Ok(())
        }
    }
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
        bail!("Pass a device id or --all, not both.");
    }
    if let Some(id) = &args.id {
        return Ok(vec![id.clone()]);
    }
    if !args.all {
        bail!("Pass a device id, or --all to update every online worker device.");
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
        let _ = print("No online worker devices to update.\n");
    }
    Ok(online)
}

fn is_worker(device: &DeviceInfo) -> bool {
    device.capabilities.as_deref().is_some_and(|caps| caps.contains(&DeviceCapability::Worker))
        || device.role == "worker"
}

fn skip_reason(status: &DeviceStatus) -> String {
    match status {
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
        None => String::new(),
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
        bail!("--standalone starts a server for this command only; devices need one that keeps running.");
    }
    if context.server.server.is_none() && Local::from_env()?.config().read()?.disabled == Some(true) {
        bail!("Managing devices requires the background service; run `opencode service unset disabled` first.");
    }
    connect(context).await
}

fn list_text(devices: &[DeviceInfo]) -> String {
    let Some(id_width) = devices.iter().map(|device| device.id.len()).max() else {
        return "No devices paired.".into();
    };
    let status_width = devices.iter().map(|device| device.status.tag().len()).max().unwrap_or(0);
    devices
        .iter()
        .map(|device| {
            let (id, status) = (&device.id, device.status.tag());
            match details(&device.status) {
                None => format!("{id:id_width$}  {status}"),
                Some(details) => format!("{id:id_width$}  {status:status_width$}  {details}"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn details(status: &DeviceStatus) -> Option<String> {
    match status {
        DeviceStatus::Online(online) => {
            let carrier = online.connection.as_ref().map(|connection| {
                let (path, rtt) = match connection {
                    DeviceTransport::BloodP2p(p2p) => (
                        p2p.route.as_ref().map(|r| r.path.as_str().to_string()),
                        p2p.route.as_ref().map(|r| format!("{}ms", js_round(r.rtt) as i64)),
                    ),
                    DeviceTransport::P2p(p2p) => (
                        p2p.route.as_ref().map(|r| r.path.as_str().to_string()),
                        p2p.route.as_ref().and_then(|r| r.rtt.map(|ms| format!("{}ms", js_round(ms) as i64))),
                    ),
                    _ => (None, None),
                };
                [Some(connection.tag().to_string()), path, rtt].into_iter().flatten().collect::<Vec<_>>().join(" ")
            });
            let platform = match (online.os.as_deref(), online.arch.as_deref()) {
                (Some(os), Some(arch)) => Some(format!("{os}/{arch}")),
                _ => None,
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
                    "update opencode-worker on that device"
                } else {
                    "update OpenCode on this server"
                }
            )),
            MachineRefusal::ProtocolError(_) => {
                Some("worker sent a first message this server can't read; update opencode-worker on that device".into())
            }
            MachineRefusal::Unknown(_) => None,
        },
        _ => None,
    }
}

fn update_text(result: &DeviceUpdateResult) -> String {
    let (device, version) = (&result.device, result.version.as_str());
    match &result.state {
        MachineUpdateState::UpToDate => format!("{device} already runs worker {version}."),
        MachineUpdateState::Downloading => format!("{device} is downloading worker {version}."),
        MachineUpdateState::Draining => format!(
            "{device} has worker {version} ready and restarts once {} and {} finish.",
            plural(result.running_processes.unwrap_or(0), "running command"),
            plural(result.active_forwards.unwrap_or(0), "port forward"),
        ),
        MachineUpdateState::Restarting => format!("{device} is restarting on worker {version}."),
        MachineUpdateState::Unknown(state) => format!("{device} is {state} worker {version}."),
    }
}

fn plural(count: i64, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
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
    let quote = |text: &str| serde_json::to_string(text).unwrap_or_default();
    if declared.is::<ForbiddenError>() {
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
        let label = id
            .or(conflict.resource.as_deref())
            .map_or_else(|| "This device".to_string(), |target| format!("Device {}", quote(target)));
        return format!("{label} is already paired. Remove it first, then add it again.");
    }
    api.error_message()
}
