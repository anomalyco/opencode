use serde::Serialize;

use super::super::types::TunnelTarget;

#[derive(Serialize)]
pub(super) struct TunnelTicketInput<'a> {
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    pub(super) protocol: u8,
}

#[derive(Serialize)]
pub(super) struct TunnelGrantInput<'a> {
    #[serde(rename = "connectionID")]
    pub(super) connection_id: &'a str,
    pub(super) target: &'a TunnelTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ports: Option<&'a [u16]>,
}
