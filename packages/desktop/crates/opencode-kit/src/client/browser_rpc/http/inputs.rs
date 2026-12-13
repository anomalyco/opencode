use serde::Serialize;

use super::super::types::{BrowserState, Outcome, TunnelTarget};

#[derive(Serialize)]
pub(super) struct RpcInput<'a, I: Serialize + ?Sized> {
    pub(super) input: &'a I,
}

#[derive(Serialize)]
pub(super) struct EmptyInput {}

#[derive(Serialize)]
pub(super) struct StateInput<'a> {
    #[serde(rename = "sessionID")]
    pub(super) session_id: &'a str,
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    pub(super) state: &'a BrowserState,
}

#[derive(Serialize)]
pub(super) struct CommandInput<'a> {
    #[serde(rename = "sessionID")]
    pub(super) session_id: &'a str,
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    #[serde(rename = "requestID")]
    pub(super) request_id: &'a str,
}

#[derive(Serialize)]
pub(super) struct ResultInput<'a> {
    #[serde(rename = "sessionID")]
    pub(super) session_id: &'a str,
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    #[serde(rename = "requestID")]
    pub(super) request_id: &'a str,
    pub(super) outcome: &'a Outcome,
}

#[derive(Serialize)]
pub(super) struct TunnelTicketInput<'a> {
    #[serde(rename = "sessionID")]
    pub(super) session_id: &'a str,
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    pub(super) protocol: u8,
}

#[derive(Serialize)]
pub(super) struct TunnelGrantInput<'a> {
    #[serde(rename = "sessionID")]
    pub(super) session_id: &'a str,
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    pub(super) target: &'a TunnelTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ports: Option<&'a [u16]>,
}

#[derive(Serialize)]
pub(super) struct TunnelOpenInput<'a> {
    #[serde(rename = "sessionID")]
    pub(super) session_id: &'a str,
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    pub(super) target: &'a TunnelTarget,
}

#[derive(Serialize)]
pub(super) struct TunnelWriteInput<'a> {
    #[serde(rename = "sessionID")]
    pub(super) session_id: &'a str,
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    #[serde(rename = "tunnelID")]
    pub(super) tunnel_id: &'a str,
    pub(super) data: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) end: Option<bool>,
}

#[derive(Serialize)]
pub(super) struct TunnelIdInput<'a> {
    #[serde(rename = "sessionID")]
    pub(super) session_id: &'a str,
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    #[serde(rename = "tunnelID")]
    pub(super) tunnel_id: &'a str,
}

#[derive(Serialize)]
pub(super) struct AttachInput<'a> {
    #[serde(rename = "sessionID")]
    pub(super) session_id: &'a str,
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    pub(super) version: u32,
}
