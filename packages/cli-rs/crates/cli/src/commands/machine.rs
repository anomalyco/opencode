//! `machine add`, `machine list`, `machine remove` and `machine update`: remote machines through the experimental API
//! of `--server` or the background service. Every failure prints one line to stderr and exits 1, as TS's
//! `reportMachineError`.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use indexmap::IndexMap;
use opencode_api::client::Client;
use opencode_api::error::Error as ApiError;
use opencode_api::generated::{
    ConflictError, ExperimentalMachineAddInput, ExperimentalMachineRemoveInput, ExperimentalMachineUpdateInput,
    ForbiddenError, InvalidRequestError, MachineInfo, MachineInvite, MachineInviteReachItem, MachineNotFoundError,
    MachineReach, MachineRefusal, MachineStatus, MachineTransport, MachineUpdateMode, MachineUpdateResult,
    MachineUpdateState, ServiceUnavailableError, tag,
};
use opencode_util::time::{Zone, now_ms};
use opencode_util::{bail, error};
use serde::Deserialize;

use super::Context;
use super::client::{Connected, block_on, connect};
use super::pair::{is_loopback, server_urls};
use super::service::Local;
use super::stats::js_round;
use crate::args::{MachineArgs, MachineCommand, MachineUpdateArgs};
use crate::output::{Exit, print};

/// `MACHINE_LINK_PATH`.
const LINK_PATH: &str = "/api/experimental/machine/link";

/// How many machines `machine update --all` asks at once.
const UPDATE_CONCURRENCY: usize = 4;

/// How `machine update --wait` polls the machine list: every two seconds, for at most 90.
const WAIT_INTERVAL: Duration = Duration::from_secs(2);
const WAIT_ATTEMPTS: usize = 45;

/// The `machine.add` reply as a server from before `Machine.Invite`'s `reach` also sends it.
#[derive(Deserialize)]
struct Added {
    data: AddedInvite,
}

#[derive(Deserialize)]
struct AddedInvite {
    name: String,
    join: String,
    expires: i64,
    reach: Option<Vec<MachineInviteReachItem>>,
}

pub fn run(context: &Context, args: &MachineArgs) -> error::Result<()> {
    let Some(command) = &args.command else { return crate::help::print(&["machine"]) };
    let name = match command {
        MachineCommand::Add(add) => Some(add.name.as_str()),
        MachineCommand::Remove(remove) => Some(remove.name.as_str()),
        MachineCommand::Update(update) => update.name.as_deref(),
        MachineCommand::List => None,
    };
    let Err(error) = block_on(machine(context, command)).and_then(|result| result) else { return Ok(()) };
    if error.is::<Exit>() {
        return Err(error);
    }
    eprintln!("{}", message(&error, name));
    Err(Exit(1).into())
}

async fn machine(context: &Context, command: &MachineCommand) -> error::Result<()> {
    let connected = client(context).await?;
    let client = &connected.client;
    match command {
        MachineCommand::Add(args) => {
            let reach = reach(&server_urls(client, args.url.as_deref()).await?);
            let input = ExperimentalMachineAddInput {
                name: args.name.clone(),
                reach: reach.clone(),
                replace: args.replace.then_some(true),
            };
            let added: Added = client.json(Client::experimental_machine_add_call(&input)?).await?;
            let invite = MachineInvite {
                name: added.data.name,
                join: added.data.join,
                expires: added.data.expires,
                // A server from before this field existed returns none; show what was sent.
                reach: added.data.reach.unwrap_or_else(|| reach.into_iter().map(MachineInviteReachItem::Url).collect()),
            };
            print(&add_text(&invite, std::io::stdout().is_terminal(), now_ms(), Zone::Local))
        }
        MachineCommand::List => print(&format!("{}\n", list_text(&client.experimental_machine_list().await?))),
        MachineCommand::Remove(args) => {
            client.experimental_machine_remove(&ExperimentalMachineRemoveInput { name: args.name.clone() }).await?;
            print(&format!("Removed machine {}.\n", args.name))
        }
        MachineCommand::Update(args) => {
            if update(client, args).await? {
                return Err(Exit(1).into());
            }
            Ok(())
        }
    }
}

/// `runMachineUpdate`: asks each targeted machine's worker to update, prints each answer, and with `--wait` polls
/// the machine list until every machine that is not already up to date is online on its new version. Returns whether
/// any of them failed.
async fn update(client: &Client, args: &MachineUpdateArgs) -> error::Result<bool> {
    let targets = select_targets(client, args).await?;
    let total = targets.len();
    let results: Vec<Option<MachineUpdateResult>> = stream::iter(targets)
        .map(|name| async move {
            let input = ExperimentalMachineUpdateInput {
                name: name.clone(),
                version: args.to.clone(),
                mode: Some(if args.force { MachineUpdateMode::Force } else { MachineUpdateMode::Drain }),
            };
            match client.experimental_machine_update(&input).await {
                Ok(result) => {
                    let _ = print(&format!("{}\n", update_text(&result)));
                    Some(result)
                }
                Err(error) => {
                    eprintln!("{}", update_message(&error, Some(&name)));
                    None
                }
            }
        })
        .buffered(UPDATE_CONCURRENCY)
        .collect()
        .await;
    let updated: Vec<MachineUpdateResult> = results.into_iter().flatten().collect();
    let failed = updated.len() < total;
    if !args.wait {
        return Ok(failed);
    }
    let pending: IndexMap<String, String> = updated
        .into_iter()
        .filter(|result| result.state != MachineUpdateState::UpToDate)
        .map(|result| (result.machine, result.version.0))
        .collect();
    Ok(reconnect(client, pending).await? || failed)
}

/// The machines to update: the one named, or with `--all` every online one, noting each one left out and why.
async fn select_targets(client: &Client, args: &MachineUpdateArgs) -> error::Result<Vec<String>> {
    if args.name.is_some() && args.all {
        bail!("Pass a machine name or --all, not both.");
    }
    if let Some(name) = &args.name {
        return Ok(vec![name.clone()]);
    }
    if !args.all {
        bail!("Pass a machine name, or --all to update every online machine.");
    }
    let mut online = Vec::new();
    for machine in client.experimental_machine_list().await? {
        if matches!(machine.status, MachineStatus::Online(_)) {
            online.push(machine.id);
        } else {
            let _ = print(&format!("Skipping {}: {}.\n", machine.id, skip_reason(&machine.status)));
        }
    }
    if online.is_empty() {
        let _ = print("No online machines to update.\n");
    }
    Ok(online)
}

fn skip_reason(status: &MachineStatus) -> String {
    match status {
        MachineStatus::Incompatible(_) => match details(status) {
            Some(detail) => format!("incompatible, {detail}"),
            None => "incompatible".into(),
        },
        _ => status.tag().into(),
    }
}

/// Polls until each pending machine is online on its version, or came back incompatible. Returns whether any machine
/// came back incompatible or did not come back within the attempts.
async fn reconnect(client: &Client, mut pending: IndexMap<String, String>) -> error::Result<bool> {
    let mut refused = false;
    let mut last: HashMap<String, MachineStatus> = HashMap::new();
    for attempt in 0..WAIT_ATTEMPTS {
        if pending.is_empty() {
            break;
        }
        if attempt > 0 {
            tokio::time::sleep(WAIT_INTERVAL).await;
        }
        for machine in client.experimental_machine_list().await? {
            let Some(version) = pending.get(&machine.id).cloned() else { continue };
            match &machine.status {
                MachineStatus::Online(online) if online.version.as_deref() == Some(version.as_str()) => {
                    let _ = print(&format!("{} is online on worker {version}.\n", machine.id));
                    pending.shift_remove(&machine.id);
                }
                MachineStatus::Incompatible(_) => {
                    let detail = details(&machine.status).map(|detail| format!(": {detail}")).unwrap_or_default();
                    eprintln!("{} came back incompatible{detail}.", machine.id);
                    refused = true;
                    pending.shift_remove(&machine.id);
                }
                _ => {}
            }
            last.insert(machine.id, machine.status);
        }
    }
    let seconds = js_round(WAIT_INTERVAL.as_secs_f64() * WAIT_ATTEMPTS as f64) as i64;
    for (name, version) in &pending {
        eprintln!("{}", timeout_line(name, version, seconds, last.get(name)));
    }
    Ok(refused || !pending.is_empty())
}

fn timeout_line(name: &str, version: &str, seconds: i64, status: Option<&MachineStatus>) -> String {
    let now = match status {
        None => String::new(),
        Some(MachineStatus::Online(online)) => match online.version.as_deref().filter(|version| !version.is_empty()) {
            Some(version) => format!("; it runs {version}"),
            None => "; it is online".into(),
        },
        Some(status) => format!("; it is {}", status.tag()),
    };
    format!("Timed out after {seconds}s waiting for {name} to come back on worker {version}{now}.")
}

/// `ensureMachineClient`: the `--server` given, else the background service, started if needed.
async fn client(context: &Context) -> error::Result<Connected> {
    if context.server.standalone {
        bail!("--standalone starts a server for this command only; a machine needs one that keeps running.");
    }
    if context.server.server.is_none() && Local::from_env()?.config().read()?.disabled == Some(true) {
        bail!("Managing machines requires the background service; run `opencode service unset disabled` first.");
    }
    connect(context).await
}

/// `machineReach`: each server URL's link address over ws(s), reachable ones first, loopback ones last, once each.
fn reach(urls: &[String]) -> Vec<MachineReach> {
    let parsed: Vec<(String, bool)> = urls
        .iter()
        .filter_map(|raw| {
            let mut url = opencode_api::js::join_url(&opencode_api::js::parse_url(raw).ok()?, LINK_PATH).ok()?;
            // As `url.protocol = ...`, a scheme the URL cannot take leaves it as it was.
            let _ = url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" });
            let loopback = is_loopback(url.host_str().unwrap_or(""));
            Some((String::from(url), loopback))
        })
        .collect();
    let ordered = parsed.iter().filter(|entry| !entry.1).chain(parsed.iter().filter(|entry| entry.1));
    let mut seen: Vec<&str> = Vec::new();
    for (href, _) in ordered {
        if !seen.contains(&href.as_str()) {
            seen.push(href);
        }
    }
    seen.into_iter().map(|url| MachineReach { r#type: tag::Url, url: url.into() }).collect()
}

/// `formatMachineAdd`: only the join string when stdout is not a terminal.
fn add_text(invite: &MachineInvite, tty: bool, now: i64, zone: Zone) -> String {
    if !tty {
        return format!("{}\n", invite.join);
    }
    let addresses = match invite.reach.is_empty() {
        true => vec!["  (none)".to_string()],
        false => invite.reach.iter().map(|entry| format!("  {}", address(entry))).collect(),
    };
    let reachable = |entry: &MachineInviteReachItem| match entry {
        MachineInviteReachItem::Url(entry) => {
            opencode_api::js::parse_url(&entry.url).is_ok_and(|url| !is_loopback(url.host_str().unwrap_or("")))
        }
        _ => false,
    };
    let access = if invite.reach.iter().any(|entry| matches!(entry, MachineInviteReachItem::Iroh(_))) {
        "Works from any network."
    } else if invite.reach.iter().any(reachable) {
        "Works from computers that can reach one of these addresses."
    } else {
        "Only works on this computer. Pass --url with an address other computers can reach."
    };
    let lines = [
        format!("Machine: {}", invite.name),
        expiry(invite.expires, now, zone),
        String::new(),
        invite.join.clone(),
        String::new(),
        access.into(),
        "Addresses:".into(),
    ];
    lines.into_iter().chain(addresses).collect::<Vec<_>>().join("\n") + "\n"
}

/// `entry.type === "iroh" ? "iroh" : entry.url`.
fn address(entry: &MachineInviteReachItem) -> &str {
    match entry {
        MachineInviteReachItem::Url(entry) => &entry.url,
        MachineInviteReachItem::Iroh(_) => "iroh",
        MachineInviteReachItem::Unknown(value) => {
            value.get("url").and_then(serde_json::Value::as_str).unwrap_or("undefined")
        }
    }
}

fn expiry(expires: i64, now: i64, zone: Zone) -> String {
    let minutes = js_round((expires - now).max(0) as f64 / 60_000.0) as i64;
    let at = zone.at(expires).map(|date| date.two_digit_time()).unwrap_or_default();
    match minutes {
        0 => format!("Expires in less than a minute (at {at})."),
        1 => format!("Expires in 1 minute (at {at})."),
        _ => format!("Expires in {minutes} minutes (at {at})."),
    }
}

/// `formatMachineList`: name, status, then platform and how an online machine connects, or why it is incompatible.
fn list_text(machines: &[MachineInfo]) -> String {
    let Some(name_width) = machines.iter().map(|machine| machine.id.len()).max() else {
        return "No machines added.".into();
    };
    let status_width = machines.iter().map(|machine| machine.status.tag().len()).max().unwrap_or(0);
    machines
        .iter()
        .map(|machine| {
            let (id, status) = (&machine.id, machine.status.tag());
            match details(&machine.status) {
                None => format!("{id:name_width$}  {status}"),
                Some(details) => format!("{id:name_width$}  {status:status_width$}  {details}"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `formatMachineDetails`.
fn details(status: &MachineStatus) -> Option<String> {
    match status {
        MachineStatus::Online(online) => {
            let carrier = online.connection.as_ref().map(|connection| {
                let route = match connection {
                    MachineTransport::Iroh(iroh) => iroh.route.as_ref(),
                    _ => None,
                };
                let path = route.map(|route| route.path.as_str().to_string());
                let rtt = route.map(|route| format!("{}ms", js_round(route.rtt) as i64));
                [Some(connection.tag().to_string()), path, rtt].into_iter().flatten().collect::<Vec<_>>().join(" ")
            });
            let platform = Some(format!("{}/{}", online.os, online.arch));
            let version =
                online.version.as_deref().filter(|version| !version.is_empty()).map(|version| format!("v{version}"));
            Some([platform, version, carrier].into_iter().flatten().collect::<Vec<_>>().join("  "))
        }
        MachineStatus::Incompatible(incompatible) => match &incompatible.reason {
            MachineRefusal::ProtocolMismatch(reason) => Some(format!(
                "worker speaks protocol {}, this server needs {}; {}",
                reason.worker,
                reason.server,
                if reason.worker < reason.server {
                    "update opencode-worker on that machine"
                } else {
                    "update OpenCode on this server"
                }
            )),
            MachineRefusal::ProtocolError(_) => Some(
                "worker sent a first message this server can't read; update opencode-worker on that machine".into(),
            ),
            MachineRefusal::Unknown(_) => None,
        },
        _ => None,
    }
}

/// `formatMachineUpdate`.
fn update_text(result: &MachineUpdateResult) -> String {
    let (machine, version) = (&result.machine, result.version.as_str());
    match &result.state {
        MachineUpdateState::UpToDate => format!("{machine} already runs worker {version}."),
        MachineUpdateState::Downloading => format!("{machine} is downloading worker {version}."),
        MachineUpdateState::Draining => format!(
            "{machine} has worker {version} ready and restarts once {} and {} finish.",
            plural(result.running_processes.unwrap_or(0), "running command"),
            plural(result.active_forwards.unwrap_or(0), "port forward"),
        ),
        MachineUpdateState::Restarting => format!("{machine} is restarting on worker {version}."),
        MachineUpdateState::Unknown(state) => format!("{machine} is {state} worker {version}."),
    }
}

fn plural(count: i64, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

/// `formatMachineUpdateError`: the server words refusals, offline machines and invalid versions itself; the rest read
/// as any machine error.
fn update_message(api: &ApiError, name: Option<&str>) -> String {
    if let Some(declared) = api.declared()
        && (declared.is::<ConflictError>() || declared.is::<ServiceUnavailableError>())
    {
        return api.error_message();
    }
    api_message(api, name)
}

/// `formatMachineError`: the server's refusals with what to do about them, else the error's message.
fn message(error: &error::Error, name: Option<&str>) -> String {
    let Some(api) = error.downcast_ref::<ApiError>() else { return error.to_string() };
    api_message(api, name)
}

fn api_message(api: &ApiError, name: Option<&str>) -> String {
    let Some(declared) = api.declared() else { return api.error_message() };
    let quote = |text: &str| serde_json::to_string(text).unwrap_or_default();
    if declared.is::<ForbiddenError>() {
        return "Machines are experimental and disabled on this server. Turn them on with OPENCODE_FLAGS=machines or experimental.machines: true in your config.".into();
    }
    if declared.decode::<InvalidRequestError>().is_ok_and(|invalid| invalid.kind.as_deref() == Some("invalid_name")) {
        let label = name.map_or_else(|| "That name".to_string(), quote);
        return format!(
            "{label} is not a valid machine name. Use lowercase letters, digits, and hyphens, starting with a letter, 2 to 63 characters, and not \"local\"."
        );
    }
    if let Ok(missing) = declared.decode::<MachineNotFoundError>() {
        return format!("No machine named {}.", quote(name.unwrap_or(&missing.machine)));
    }
    if let Ok(conflict) = declared.decode::<ConflictError>() {
        let label = name
            .or(conflict.resource.as_deref())
            .map_or_else(|| "This machine".to_string(), |target| format!("Machine {}", quote(target)));
        return format!(
            "{label} is already paired. Pass --replace to issue a new join string; once the new computer joins, the computer currently paired stops being able to connect."
        );
    }
    api.error_message()
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencode_api::error::DeclaredError;
    use serde_json::json;

    fn urls(reach: &[MachineReach]) -> Vec<&str> {
        reach.iter().map(|entry| entry.url.as_str()).collect()
    }

    /// machine.test.ts "machine reach".
    #[test]
    fn reach_puts_reachable_addresses_first_over_ws() {
        let servers = [
            "http://127.0.0.1:4096",
            "http://localhost:4096",
            "http://10.0.0.8:4096",
            "https://example.com",
            "http://[::1]:4096",
            "https://example.com/",
            "https://gpu.example.com:8443",
        ];
        assert_eq!(
            urls(&reach(&servers.map(String::from))),
            [
                "ws://10.0.0.8:4096/api/experimental/machine/link",
                "wss://example.com/api/experimental/machine/link",
                "wss://gpu.example.com:8443/api/experimental/machine/link",
                "ws://127.0.0.1:4096/api/experimental/machine/link",
                "ws://localhost:4096/api/experimental/machine/link",
                "ws://[::1]:4096/api/experimental/machine/link",
            ]
        );
    }

    /// machine.test.ts "machine output formatting".
    #[test]
    fn add_prints_the_join_string_alone_off_a_terminal() {
        let reach = invite_reach(json!([{ "type": "url", "url": "wss://example.com/api/experimental/machine/link" }]));
        let invite = MachineInvite { name: "gpu".into(), join: "ocjoin_example".into(), expires: 0, reach };
        // 2026-01-01T12:00:00Z.
        let now = 1_767_268_800_000;
        let at = |ms: i64| MachineInvite { expires: now + ms, ..invite.clone() };
        let utc = Zone::Fixed(0);
        assert_eq!(add_text(&at(300_000), false, now, utc), "ocjoin_example\n");
        assert_eq!(
            add_text(&at(300_000), true, now, utc),
            "Machine: gpu\nExpires in 5 minutes (at 12:05 PM).\n\nocjoin_example\n\nWorks from computers that can reach one of these addresses.\nAddresses:\n  wss://example.com/api/experimental/machine/link\n"
        );
        let none = |ms: i64| MachineInvite { reach: Vec::new(), ..at(ms) };
        let soon = add_text(&none(60_000), true, now, utc);
        assert!(soon.contains("in 1 minute (at 12:01 PM).\n\nocjoin_example\n\nOnly works on this computer. Pass --url with an address other computers can reach.\nAddresses:\n  (none)\n"), "{soon}");
        // 00:59:59.999 at UTC-11: past expiries count as now, and hour 0 reads 12.
        let past = add_text(&none(-1), true, now, Zone::Fixed(-3600 * 11));
        assert!(past.contains("less than a minute (at 12:59 AM)."), "{past}");
    }

    fn invite_reach(value: serde_json::Value) -> Vec<MachineInviteReachItem> {
        serde_json::from_value(value).unwrap()
    }

    /// machine.test.ts "explains invite reach".
    #[test]
    fn add_says_who_can_join() {
        let loopback: Vec<_> = ["localhost", "127.0.0.1", "[::1]"]
            .iter()
            .map(|host| json!({ "type": "url", "url": format!("ws://{host}:4096") }))
            .collect();
        let cases = [
            (
                json!([{ "type": "url", "url": "ws://localhost:4096" }, { "type": "iroh" }]),
                "Works from any network.",
                vec!["ws://localhost:4096", "iroh"],
            ),
            (
                json!([{ "type": "url", "url": "wss://example.com" }]),
                "Works from computers that can reach one of these addresses.",
                vec!["wss://example.com"],
            ),
            (
                json!(loopback),
                "Only works on this computer. Pass --url with an address other computers can reach.",
                vec!["ws://localhost:4096", "ws://127.0.0.1:4096", "ws://[::1]:4096"],
            ),
        ];
        for (reach, sentence, addresses) in cases {
            let invite = MachineInvite {
                name: "gpu".into(),
                join: "ocjoin_example".into(),
                expires: 300_000,
                reach: invite_reach(reach),
            };
            let output = add_text(&invite, true, 0, Zone::Fixed(0));
            assert!(output.contains(&format!("{sentence}\nAddresses:\n")), "{output}");
            for address in addresses {
                assert!(output.contains(&format!("  {address}\n")), "{output}");
            }
            assert_eq!(add_text(&invite, false, 0, Zone::Fixed(0)), "ocjoin_example\n");
        }
    }

    /// machine.test.ts "prints connection".
    #[test]
    fn list_says_how_an_online_machine_connects() {
        let cases = [
            (json!({ "type": "websocket" }), "websocket"),
            (json!({ "type": "iroh" }), "iroh"),
            (json!({ "type": "iroh", "route": { "path": "direct", "rtt": 81.6 } }), "iroh direct 82ms"),
            (json!({ "type": "iroh", "route": { "path": "relayed", "rtt": 123 } }), "iroh relayed 123ms"),
            (json!({ "type": "iroh", "route": { "path": "direct", "rtt": 0 } }), "iroh direct 0ms"),
        ];
        for (connection, label) in cases {
            let online = serde_json::from_value::<MachineInfo>(json!({
                "id": "gpu",
                "status": { "type": "online", "os": "linux", "arch": "x64", "connection": connection },
            }))
            .unwrap();
            assert_eq!(list_text(&[online]), format!("gpu  online  linux/x64  {label}"));
        }
    }

    /// machine.test.ts "prints an online machine's worker version".
    #[test]
    fn list_shows_the_worker_version() {
        let machines = serde_json::from_value::<Vec<MachineInfo>>(json!([
            {
                "id": "gpu",
                "status": { "type": "online", "os": "linux", "arch": "x64", "version": "0.2.0", "connection": { "type": "websocket" } },
            },
            { "id": "mac", "status": { "type": "online", "os": "darwin", "arch": "arm64", "version": "0.3.0" } },
            { "id": "old", "status": { "type": "online", "os": "linux", "arch": "x64" } },
        ]))
        .unwrap();
        assert_eq!(
            list_text(&machines),
            [
                "gpu  online  linux/x64  v0.2.0  websocket",
                "mac  online  darwin/arm64  v0.3.0",
                "old  online  linux/x64"
            ]
            .join("\n")
        );
    }

    #[test]
    fn list_aligns_its_columns() {
        assert_eq!(list_text(&[]), "No machines added.");
        let machines = serde_json::from_value::<Vec<MachineInfo>>(json!([
            { "id": "gpu", "status": { "type": "online", "os": "linux", "arch": "x64" } },
            { "id": "laptop", "status": { "type": "offline" } },
            { "id": "worker", "status": { "type": "unpaired" } },
            {
                "id": "pro",
                "status": { "type": "incompatible", "reason": { "type": "protocol-mismatch", "worker": 2, "server": 3 } },
            },
            {
                "id": "newer",
                "status": { "type": "incompatible", "reason": { "type": "protocol-mismatch", "worker": 4, "server": 3 } },
            },
            {
                "id": "bad",
                "status": { "type": "incompatible", "reason": { "type": "protocol-error" } },
            },
        ]))
        .unwrap();
        assert_eq!(
            list_text(&machines),
            [
                "gpu     online        linux/x64",
                "laptop  offline",
                "worker  unpaired",
                "pro     incompatible  worker speaks protocol 2, this server needs 3; update opencode-worker on that machine",
                "newer   incompatible  worker speaks protocol 4, this server needs 3; update OpenCode on this server",
                "bad     incompatible  worker sent a first message this server can't read; update opencode-worker on that machine",
            ]
            .join("\n")
        );
    }

    #[test]
    fn errors_say_what_to_do() {
        let declared = |status, body| error::Error::new(ApiError::Declared(Box::new(DeclaredError::new(status, body))));
        let forbidden = declared(403, json!({ "_tag": "ForbiddenError", "message": "disabled" }));
        assert!(message(&forbidden, None).contains("OPENCODE_FLAGS=machines or experimental.machines: true"));
        let invalid = declared(400, json!({ "_tag": "InvalidRequestError", "kind": "invalid_name", "message": "bad" }));
        assert!(message(&invalid, Some("Bad")).starts_with("\"Bad\" is not a valid machine name."));
        assert!(message(&invalid, None).contains("That name is not a valid machine name. Use lowercase letters, digits, and hyphens, starting with a letter, 2 to 63 characters"));
        let other = declared(400, json!({ "_tag": "InvalidRequestError", "message": "bad reach" }));
        assert_eq!(message(&other, Some("gpu")), "bad reach");
        let conflict = declared(409, json!({ "_tag": "ConflictError", "resource": "gpu", "message": "paired" }));
        assert!(message(&conflict, None).starts_with("Machine \"gpu\" is already paired. Pass --replace"));
        assert!(message(&conflict, Some("gpu")).ends_with("stops being able to connect."));
        let anonymous = declared(409, json!({ "_tag": "ConflictError", "message": "paired" }));
        assert!(message(&anonymous, None).starts_with("This machine is already paired."));
        let missing = declared(404, json!({ "_tag": "MachineNotFoundError", "machine": "x", "message": "missing" }));
        assert_eq!(message(&missing, Some("x")), "No machine named \"x\".");
        assert_eq!(message(&opencode_util::err!("plain failure"), None), "plain failure");
        for (status, suffix) in [
            (None, ""),
            (Some(json!({ "type": "online", "os": "linux", "arch": "x64", "version": "0.2.0" })), "; it runs 0.2.0"),
            (Some(json!({ "type": "online", "os": "linux", "arch": "x64" })), "; it is online"),
            (Some(json!({ "type": "offline" })), "; it is offline"),
        ] {
            let status = status.map(|value| serde_json::from_value(value).unwrap());
            let want = format!("Timed out after 90s waiting for gpu to come back on worker 0.3.0{suffix}.");
            assert_eq!(timeout_line("gpu", "0.3.0", 90, status.as_ref()), want);
        }
    }
}
