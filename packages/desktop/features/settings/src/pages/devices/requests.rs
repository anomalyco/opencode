//! Off-thread HTTP requests for Settings › Devices, executed via `SettingsJob::ForServer`.

use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_search::query::percent_encode;
use serde_json::json;

use super::wire::{
    DevicesLoadOutcome, parse_devices_response, parse_info_urls, parse_pair_response, parse_worker_invite,
};
use crate::jobs::SettingsReply;

fn format_err(e: &WireError) -> String {
    if let Some(m) = e.message() {
        return m.to_owned();
    }
    e.to_string()
}

pub async fn load_devices(srv: &Server, server: ServerKey, seq: u64) -> SettingsReply {
    let outcome = match srv.get("/api/experimental/device").await {
        Ok(v) => DevicesLoadOutcome::Loaded(parse_devices_response(&v)),
        Err(e) if e.status() == Some(404) => DevicesLoadOutcome::Disabled,
        Err(e) if e.status() == Some(403) => DevicesLoadOutcome::PolicyDenied(format_err(&e)),
        Err(e) => DevicesLoadOutcome::Failed(format_err(&e)),
    };
    SettingsReply::DevicesLoaded { server, seq, outcome }
}

pub async fn pair_device(srv: &Server, server: ServerKey, seq: u64) -> SettingsReply {
    let urls = srv.get("/api/info").await.map(|v| parse_info_urls(&v)).unwrap_or_default();
    let result = match srv.write("POST", "/api/pair", None).await {
        Ok(v) => parse_pair_response(&v, urls).ok_or_else(|| "Unexpected pairing response from server".to_owned()),
        Err(e) => Err(format_err(&e)),
    };
    SettingsReply::DevicePairIssued { server, seq, result }
}

pub async fn add_worker(srv: &Server, server: ServerKey, name: String, seq: u64) -> SettingsReply {
    let result = match srv
        .write("POST", "/api/experimental/device/add", Some(json!({ "name": name })))
        .await
    {
        Ok(v) => parse_worker_invite(&v).ok_or_else(|| "Unexpected worker invite response from server".to_owned()),
        Err(e) => Err(format_err(&e)),
    };
    SettingsReply::WorkerInviteIssued { server, seq, name, result }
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
