//! Off-thread HTTP requests for Settings › Devices, executed via `SettingsJob::ForServer`.

use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_search::query::percent_encode;

use super::wire::{
    DevicesLoadOutcome, PairPollOutcome, ServerPairInfo, parse_devices_response, parse_pair_response,
    parse_pair_status, parse_server_pair_info,
};
use crate::jobs::SettingsReply;

fn format_err(e: &WireError) -> String {
    if let Some(m) = e.message() {
        return m.to_owned();
    }
    e.to_string()
}

pub async fn load_devices(srv: &Server, server: ServerKey, seq: u64, check_flag: bool) -> SettingsReply {
    // Check the UI flag before calling `/api/experimental/device` when the host has not cached
    // this server's flags yet, so disabled servers do not produce a 403.
    if check_flag {
        let enabled = matches!(
            srv.flags(None).await,
            opencode_kit::client::FlagsOutcome::Loaded { flags, .. } if flags.get("devices") == Some(&true)
        );
        if !enabled {
            return SettingsReply::DevicesLoaded { server, seq, outcome: DevicesLoadOutcome::Disabled };
        }
    }
    let outcome = match srv.get("/api/experimental/device").await {
        Ok(v) => DevicesLoadOutcome::Loaded(parse_devices_response(&v)),
        Err(e) if e.status() == Some(404) => DevicesLoadOutcome::Disabled,
        Err(e) if e.status() == Some(403) => {
            if e.message().is_some_and(|m| m.contains("experimental.devices") || m.contains("Devices are disabled")) {
                DevicesLoadOutcome::Disabled
            } else {
                DevicesLoadOutcome::PolicyDenied(format_err(&e))
            }
        }
        Err(e) => DevicesLoadOutcome::Failed(format_err(&e)),
    };
    SettingsReply::DevicesLoaded { server, seq, outcome }
}

pub async fn pair_device(srv: &Server, server: ServerKey, seq: u64) -> SettingsReply {
    let info = srv
        .get("/api/info")
        .await
        .map(|v| parse_server_pair_info(&v))
        .unwrap_or_else(|_| ServerPairInfo::default());
    let result = match srv.write("POST", "/api/pair", None).await {
        Ok(v) => parse_pair_response(&v, info).ok_or_else(|| "Unexpected response from server".to_owned()),
        Err(e) => Err(format_err(&e)),
    };
    SettingsReply::DevicePairIssued { server, seq, result }
}

pub async fn poll_pair_status(srv: &Server, server: ServerKey, id: String) -> SettingsReply {
    let encoded = percent_encode(&id);
    let outcome = match srv.get(&format!("/api/experimental/pair/{encoded}")).await {
        Ok(v) => parse_pair_status(&v),
        Err(e) if e.status() == Some(403) => PairPollOutcome::Ended { reason: format_err(&e) },
        Err(e) if e.status() == Some(404) => PairPollOutcome::Ended { reason: "Code expired.".to_owned() },
        Err(_) => PairPollOutcome::Pending,
    };
    SettingsReply::DevicePairPolled { server, id, outcome }
}

pub async fn cancel_pair(srv: &Server, id: String) -> SettingsReply {
    let encoded = percent_encode(&id);
    drop(srv.write("DELETE", &format!("/api/experimental/pair/{encoded}"), None).await);
    SettingsReply::DevicePairCancelled
}

pub async fn remove_device(srv: &Server, server: ServerKey, id: String) -> SettingsReply {
    let encoded = percent_encode(&id);
    let result = srv
        .write("DELETE", &format!("/api/experimental/device/{encoded}"), None)
        .await
        .map(|_| ())
        .map_err(|e| format_err(&e));
    SettingsReply::DeviceRemoved { server, device_id: id, result }
}
