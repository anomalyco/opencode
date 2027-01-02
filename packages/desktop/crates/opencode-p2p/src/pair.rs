//! 128-bit 1-RTT device token pairing (`opencode-pair-token/2`) driven by `bp_ep_pair_start` and
//! `bp_pair_token_parse` in `libblood_p2p`.

use std::time::Duration;

use crate::codec::decode_enroll_resp;
use crate::crypto::hex_encode;
use crate::endpoint::P2pEndpoint;
use crate::error::{DEFAULT_RELAY_URL, P2pError};
use crate::ffi::{load_lib, wipe_bytes};
use crate::pool::P2pClient;

const RELAY_READY_TIMEOUT: Duration = Duration::from_secs(15);
const PAIR_TIMEOUT: Duration = Duration::from_secs(35);

/// Result of a successful `opencode-pair-token/2` enrollment with a remote OpenCode server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrolledServer {
    /// Hashed v2 32-byte `peer_id` of the paired server (carried in `p2p://<64-hex>`).
    pub server_peer_id: [u8; 32],
    /// Lowercase 64-char hex form of `server_peer_id`.
    pub server_peer_id_hex: String,
    /// Raw 32-byte Ed25519 public key of the paired server (from v2 `EnrollResp`).
    pub server_pub: [u8; 32],
    /// Lowercase 64-char hex form of `server_pub`.
    pub server_pub_hex: String,
    /// Server-assigned device ID for this Desktop installation.
    pub device_id: String,
    /// Server-assigned display name for this device.
    pub assigned_name: String,
    /// Relay WebSocket URLs returned by the server (falls back to the dialed relay if empty).
    pub relay_urls: Vec<String>,
    /// Optional human-friendly server hostname/label reported by the server.
    pub server_name: Option<String>,
    /// Optional opaque extension bytes from `EnrollResp`.
    pub ext: Option<Vec<u8>>,
}

/// Strictly parses a canonical 22-character unpadded base64url pairing token (or URL/path) into its
/// 16 raw bytes via `bp_pair_token_parse`.
pub fn parse_pair_token(input: &str) -> Result<[u8; 16], P2pError> {
    load_lib()?.pair_token_parse(input.as_bytes())
}

/// Redeems a 22-character pairing token over `blood-p2p` (`opencode-pair-token/2`), reusing the
/// shared [`P2pEndpoint`] for `(client_seed, relays)` so already-connected servers are never
/// kicked with `duplicate_login`.
pub fn pair_with_token(
    code: &str,
    relays: &[String],
    client_seed: &[u8; 32],
    role: &str,
    name: &str,
    platform: &str,
) -> Result<EnrolledServer, P2pError> {
    P2pClient::shared().pair_with_token(code, relays, client_seed, role, name, platform)
}

/// Executes a single `opencode-pair-token/2` enrollment on an existing shared [`P2pEndpoint`] via
/// `bp_ep_pair_start` (lookup + dial + 1-RTT `TokenReq`/`TokenResp`).
pub(crate) fn pair_on_endpoint(
    ep: &P2pEndpoint,
    code: &str,
    relay_list: &[String],
    role: &str,
    name: &str,
    platform: &str,
) -> Result<EnrolledServer, P2pError> {
    // Validate the token up front so malformed input fails before waiting on relay auth.
    let mut raw_token = parse_pair_token(code)?;
    wipe_bytes(&mut raw_token);

    // Wait for relay auth before starting so an unreachable relay maps cleanly to
    // `RelayUnavailable` (allowing HTTP `/auth/connect` fallback when the link carries URLs).
    ep.wait_signal_ready(RELAY_READY_TIMEOUT)
        .map_err(|err| P2pError::RelayUnavailable(err.to_string()))?;

    let (server_peer_id, body) = ep.pair_start(code, role, name, platform, PAIR_TIMEOUT)?;
    let raw = decode_enroll_resp(&body)?;
    let final_relays = if raw.relay_urls.is_empty() {
        if relay_list.is_empty() {
            vec![DEFAULT_RELAY_URL.to_owned()]
        } else {
            relay_list.to_vec()
        }
    } else {
        raw.relay_urls
    };
    Ok(EnrolledServer {
        server_peer_id,
        server_peer_id_hex: hex_encode(&server_peer_id),
        server_pub: raw.server_pub,
        server_pub_hex: hex_encode(&raw.server_pub),
        device_id: raw.device_id,
        assigned_name: raw.assigned_name,
        relay_urls: final_relays,
        server_name: raw.server_name,
        ext: raw.ext,
    })
}