//! Four-word BIP-39 device pairing (`opencode-pair/1` SPAKE2 + enrollment).

use std::sync::Arc;
use std::time::Duration;

use crate::codec::{decode_enroll_resp, encode_enroll_req};
use crate::crypto::{Identity, hex_encode, random_bytes};
use crate::endpoint::{P2pEndpoint, now_unix_secs};
use crate::error::{CloseReason, DEFAULT_RELAY_URL, P2pError, PAIR_ALPN, PairStatus};
use crate::ffi::{BloodP2pLib, load_lib};
use crate::pool::P2pClient;

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// Result of a successful `opencode-pair/1` enrollment with a remote OpenCode server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrolledServer {
    /// Pinned 32-byte Ed25519 public key of the paired server.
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

struct PairJoinerGuard {
    lib: Arc<BloodP2pLib>,
    handle: u64,
}

impl Drop for PairJoinerGuard {
    fn drop(&mut self) {
        if self.handle != 0 {
            self.lib.pair_joiner_free(self.handle);
            self.handle = 0;
        }
    }
}

/// Validates and normalizes a four-word BIP-39 pairing code (or `/auth/connect/<code>` URL)
/// into canonical lowercase hyphen-separated form.
pub fn parse_pair_code(input: &str) -> Result<String, P2pError> {
    let lib = load_lib()?;
    let mut out = [0u8; 64];
    let rc = lib.pair_code_parse(input.as_bytes(), &mut out);
    if rc < 0 {
        return Err(P2pError::InvalidCode(format!("malformed four-word code ({rc})")));
    }
    let len = (rc as usize).min(out.len());
    let text = std::str::from_utf8(&out[..len])
        .map_err(|_| P2pError::InvalidCode("non-UTF-8 normalized code".into()))?
        .to_owned();
    out.fill(0);
    Ok(text)
}

/// Redeems a four-word BIP-39 pairing code over `blood-p2p` (`pair_lookup` + `opencode-pair/1`
/// SPAKE2 mutual authentication + device enrollment), reusing the shared [`P2pEndpoint`] for
/// `(client_seed, relays)` so already-connected servers are never kicked with `duplicate_login`.
pub fn pair_with_words(
    code: &str,
    relays: &[String],
    client_seed: &[u8; 32],
    role: &str,
    name: &str,
    platform: &str,
) -> Result<EnrolledServer, P2pError> {
    P2pClient::shared().pair_with_words(code, relays, client_seed, role, name, platform)
}

/// Executes `pair_lookup` + `opencode-pair/1` SPAKE2 + enrollment on an existing shared
/// [`P2pEndpoint`], cleanly aborting only the pairing connection (never shutting down `ep`).
pub(crate) fn pair_on_endpoint(
    ep: &P2pEndpoint,
    code: &str,
    relay_list: &[String],
    client_seed: &[u8; 32],
    role: &str,
    name: &str,
    platform: &str,
) -> Result<EnrolledServer, P2pError> {
    let lib = load_lib()?;
    let canon = parse_pair_code(code)?;
    let identity = Identity::from_seed(*client_seed)?;
    let client_pub = *identity.public_key();

    let mut buckets_raw = [0u8; 24];
    let rc = lib.pair_lookup_buckets(now_unix_secs(), 0, &mut buckets_raw);
    if rc < 0 {
        return Err(P2pError::PairFailed(format!("bp_pair_lookup_buckets failed ({rc})")));
    }
    let buckets = [
        u64::from_le_bytes(buckets_raw[0..8].try_into().unwrap_or([0; 8])),
        u64::from_le_bytes(buckets_raw[8..16].try_into().unwrap_or([0; 8])),
        u64::from_le_bytes(buckets_raw[16..24].try_into().unwrap_or([0; 8])),
    ];

    ep.wait_signal_ready(CONNECT_TIMEOUT)?;

    let mut found = None;
    let mut unavailable_status = None;
    for bucket in buckets {
        let mut derived = [0u8; 96];
        let rc = lib.pair_derive_lookup_key(canon.as_bytes(), bucket, 0, 0, 0, &mut derived);
        let lookup_pub: [u8; 32] = derived[32..64].try_into().unwrap_or([0; 32]);
        derived.fill(0);
        if rc < 0 {
            return Err(P2pError::PairFailed(format!("bp_pair_derive_lookup_key failed ({rc})")));
        }
        match ep.pair_lookup(lookup_pub, LOOKUP_TIMEOUT)? {
            Some(hit) if hit.status == PairStatus::Open => {
                found = Some(hit);
                break;
            }
            Some(hit) => {
                unavailable_status = Some(hit.status);
            }
            None => {}
        }
    }

    let hit = match found {
        Some(h) => h,
        None => {
            if let Some(status) = unavailable_status {
                return Err(P2pError::CodeUnavailable(status));
            }
            return Err(P2pError::NotFound);
        }
    };

    let conn = ep.connect(hit.host_pub, PAIR_ALPN, CONNECT_TIMEOUT)?;
    let stream = conn.open_stream()?;

    let mut x_rand64 = random_bytes::<64>()?;
    let mut nonce_a = random_bytes::<32>()?;
    let mut start_out = [0u8; 106];
    let rc = lib.pair_joiner_start(
        canon.as_bytes(),
        &hit.lookup_pub,
        &client_pub,
        &hit.host_pub,
        &x_rand64,
        &nonce_a,
        &mut start_out,
    );
    x_rand64.fill(0);
    nonce_a.fill(0);
    if rc < 8 {
        start_out.fill(0);
        return Err(P2pError::PairFailed(format!("bp_pair_joiner_start failed ({rc})")));
    }
    let handle = u64::from_le_bytes(start_out[0..8].try_into().unwrap_or([0; 8]));
    let hello_frame = start_out[8..(rc as usize).min(start_out.len())].to_vec();
    start_out.fill(0);
    let joiner = PairJoinerGuard { lib: Arc::clone(&lib), handle };

    // 1. Send JoinerHello -> receive HostHello -> compute JoinerConfirm.
    stream.write_frame(&hello_frame)?;
    let host_hello = stream
        .read_frame(Some(STEP_TIMEOUT))?
        .ok_or_else(|| P2pError::PairFailed("host closed stream before HostHello".into()))?;
    let mut confirm_out = [0u8; 34];
    let rc = lib.pair_joiner_recv_hello(joiner.handle, &hit.host_pub, &host_hello, &mut confirm_out);
    if rc < 0 {
        return Err(P2pError::PairFailed(format!(
            "code verification failed — check the four words ({rc})"
        )));
    }
    let joiner_confirm = &confirm_out[..(rc as usize).min(confirm_out.len())];

    // 2. Send JoinerConfirm -> receive HostConfirm.
    stream.write_frame(joiner_confirm)?;
    let host_confirm = stream
        .read_frame(Some(STEP_TIMEOUT))?
        .ok_or_else(|| P2pError::PairFailed("host closed stream before HostConfirm".into()))?;
    let rc = lib.pair_joiner_recv_confirm(joiner.handle, &hit.host_pub, &host_confirm);
    if rc < 0 {
        return Err(P2pError::PairFailed(format!(
            "host confirmation failed — check the four words ({rc})"
        )));
    }

    // 3. Send EnrollReq -> receive EnrollResp.
    let req_plain = encode_enroll_req(&client_pub, role, name, platform)?;
    let mut enroll_frame = vec![0u8; req_plain.len() + 64];
    let rc = lib.pair_joiner_send_enroll(joiner.handle, &req_plain, &mut enroll_frame);
    if rc < 0 {
        return Err(P2pError::PairFailed(format!("bp_pair_joiner_send_enroll failed ({rc})")));
    }
    stream.write_frame(&enroll_frame[..(rc as usize).min(enroll_frame.len())])?;

    let resp_frame = stream
        .read_frame(Some(STEP_TIMEOUT))?
        .ok_or_else(|| P2pError::PairFailed("host closed stream before EnrollResp".into()))?;
    let mut resp_plain = vec![0u8; resp_frame.len().max(64)];
    let rc = lib.pair_joiner_recv_enroll_resp(
        joiner.handle,
        &hit.host_pub,
        &resp_frame,
        &mut resp_plain,
    );
    if rc < 0 {
        return Err(P2pError::PairFailed(format!("enrollment rejected by server ({rc})")));
    }
    let raw = decode_enroll_resp(&resp_plain[..(rc as usize).min(resp_plain.len())])?;

    stream.half_close();
    drop(stream);
    conn.abort_and_wait(CloseReason::LocalClose, Duration::from_millis(250));
    drop(conn);

    let server_pub_hex = hex_encode(&raw.server_pub);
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
        server_pub: raw.server_pub,
        server_pub_hex,
        device_id: raw.device_id,
        assigned_name: raw.assigned_name,
        relay_urls: final_relays,
        server_name: raw.server_name,
        ext: raw.ext,
    })
}