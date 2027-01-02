//! 128-bit 1-RTT device token pairing (`opencode-pair-token/1`).
//!
//! Uses 22-character canonical unpadded base64url tokens, RFC 5869 HKDF-SHA256 key derivation
//! (no UTC time bucket), ephemeral X25519 + PSK AES-128-GCM, and strict Ed25519
//! proof-of-possession signatures.

use std::time::Duration;

use aws_lc_rs::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::agreement::{PrivateKey, UnparsedPublicKey, X25519, agree};
use aws_lc_rs::digest::{Context as DigestContext, SHA256, digest};
use aws_lc_rs::hmac::{HMAC_SHA256, Key as HmacKey, sign as hmac_sign};

use crate::codec::{
    EnrollResp, MAX_ENROLL_RESP_BODY_LEN, MIN_ENROLL_RESP_BODY_LEN, decode_enroll_resp,
    encode_enroll_req,
};
use crate::crypto::{
    Identity, ct_eq, ed25519_public_key, hex_encode, random_bytes, verify_ed25519_strict,
};
use crate::endpoint::P2pEndpoint;
use crate::error::{CloseReason, DEFAULT_RELAY_URL, P2pError, PAIR_ALPN, PairStatus};
use crate::ffi::wipe_bytes;
use crate::pool::P2pClient;

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const STEP_TIMEOUT: Duration = Duration::from_secs(10);

const TOKEN_WIRE_VERSION: u8 = 1;
const TOKEN_MSG_REQ: u8 = 1;
const TOKEN_MSG_RESP: u8 = 2;
const TOKEN_LEN: usize = 22;
const TOKEN_REQ_AAD_LEN: usize = 98;
const TOKEN_RESP_AAD_LEN: usize = 66;
const TOKEN_TAG_LEN: usize = 16;
const TOKEN_SIG_LEN: usize = 64;
const TOKEN_RESP_MIN_LEN: usize =
    TOKEN_RESP_AAD_LEN + MIN_ENROLL_RESP_BODY_LEN + TOKEN_SIG_LEN + TOKEN_TAG_LEN;
const TOKEN_RESP_MAX_LEN: usize =
    TOKEN_RESP_AAD_LEN + MAX_ENROLL_RESP_BODY_LEN + TOKEN_SIG_LEN + TOKEN_TAG_LEN;

const TOKEN_SALT: &[u8] = b"opencode-pair-token.v1.salt";
const TOKEN_LOOKUP_INFO: &[u8] = b"opencode-pair-token.v1.lookup";
const TOKEN_LOOKUP_HASH_DOMAIN: &[u8] = b"opencode-pair-token.v1.lookup-hash";
const TOKEN_PSK_INFO: &[u8] = b"opencode-pair-token.v1.psk";
const TOKEN_REQ_INFO: &[u8] = b"opencode-pair-token.v1.req";
const TOKEN_RESP_INFO: &[u8] = b"opencode-pair-token.v1.resp";
const TOKEN_TRANSCRIPT_DOMAIN: &[u8] = b"opencode-pair-token.v1.transcript";
const TOKEN_JOINER_SIG_DOMAIN: &[u8] = b"opencode-pair-token.v1.joiner-sig";
const TOKEN_HOST_SIG_DOMAIN: &[u8] = b"opencode-pair-token.v1.host-sig";

const B64URL_ALPHA: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

const _: () = assert!(TOKEN_RESP_MIN_LEN == 185);
const _: () = assert!(TOKEN_RESP_MAX_LEN == 9820);

/// Result of a successful `opencode-pair-token/1` enrollment with a remote OpenCode server.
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

/// Derived rendezvous lookup keypair, storage hash, and independent 256-bit PSK for a pairing
/// token. Secret fields (`lookup_seed`, `psk`) are volatile-zeroed on drop.
pub struct TokenKeys {
    pub lookup_seed: [u8; 32],
    pub lookup_pub: [u8; 32],
    pub lookup_hash: [u8; 32],
    pub psk: [u8; 32],
}

impl Drop for TokenKeys {
    fn drop(&mut self) {
        wipe_bytes(&mut self.lookup_seed);
        wipe_bytes(&mut self.psk);
    }
}

#[inline]
fn b64url_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// Encodes a 16-byte (128-bit) pairing token as a canonical 22-character unpadded base64url
/// string.
pub fn encode_pair_token(bytes: &[u8; 16]) -> String {
    let mut out = String::with_capacity(TOKEN_LEN);
    for g in 0..5 {
        let off = g * 3;
        let v = (u32::from(bytes[off]) << 16)
            | (u32::from(bytes[off + 1]) << 8)
            | u32::from(bytes[off + 2]);
        out.push(B64URL_ALPHA[((v >> 18) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHA[((v >> 12) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHA[((v >> 6) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHA[(v & 0x3f) as usize] as char);
    }
    let last = bytes[15];
    out.push(B64URL_ALPHA[((last >> 2) & 0x3f) as usize] as char);
    out.push(B64URL_ALPHA[((last & 0x03) << 4) as usize] as char);
    out
}

/// Extracts the candidate token slice from a trimmed ASCII byte slice.
///
/// For URLs/paths (containing `'/'`), prefers a non-empty `#fragment`; otherwise strips `?query`
/// and `#fragment`, strips trailing `'/'`, and takes the final path segment. Rejects scheme-only
/// URLs without a path or non-empty fragment (e.g. `https://<token>`).
fn extract_token_span(trimmed: &[u8]) -> Result<&[u8], P2pError> {
    let mut has_slash = false;
    let mut scheme_end: Option<usize> = None;
    let mut hash_pos: Option<usize> = None;
    for (i, &b) in trimmed.iter().enumerate() {
        if b == b'/' {
            has_slash = true;
        }
        if b == b'#' && hash_pos.is_none() {
            hash_pos = Some(i);
        }
        if scheme_end.is_none()
            && i + 2 < trimmed.len()
            && b == b':'
            && trimmed[i + 1] == b'/'
            && trimmed[i + 2] == b'/'
        {
            scheme_end = Some(i + 3);
        }
    }
    if !has_slash {
        return Ok(trimmed);
    }
    if let Some(hp) = hash_pos
        && hp + 1 < trimmed.len()
    {
        return Ok(&trimmed[hp + 1..]);
    }
    let mut end = trimmed
        .iter()
        .position(|&b| b == b'?' || b == b'#')
        .unwrap_or(trimmed.len());
    let min_end = scheme_end.filter(|&se| se <= end).unwrap_or(0);
    while end > min_end && trimmed[end - 1] == b'/' {
        end -= 1;
    }
    let Some(last_slash) = trimmed[..end].iter().rposition(|&b| b == b'/') else {
        return Err(P2pError::InvalidCode("missing token path segment".into()));
    };
    if scheme_end.is_some_and(|se| last_slash < se) {
        return Err(P2pError::InvalidCode("scheme-only URL has no token path".into()));
    }
    Ok(&trimmed[last_slash + 1..end])
}

/// Parses and strictly validates a case-sensitive 22-character canonical unpadded base64url
/// pairing token (or a URL such as `opencode://link#<token>`, `https://opencode.ai/link#<token>`,
/// or `https://host/auth/connect/<token>?x=1`).
///
/// Rejects non-ASCII bytes, wrong lengths, padding, invalid characters, and non-zero unused
/// trailing 4 bits in the 22nd character (only `A`, `Q`, `g`, or `w` are valid).
pub fn parse_pair_token(input: &str) -> Result<[u8; 16], P2pError> {
    let raw = input.as_bytes();
    if raw.iter().any(|&b| b >= 0x80) {
        return Err(P2pError::InvalidCode("non-ASCII character in pairing token".into()));
    }
    let mut lo = 0usize;
    while lo < raw.len() && is_ascii_ws(raw[lo]) {
        lo += 1;
    }
    let mut hi = raw.len();
    while hi > lo && is_ascii_ws(raw[hi - 1]) {
        hi -= 1;
    }
    if lo >= hi {
        return Err(P2pError::InvalidCode("empty pairing token".into()));
    }

    let seg = extract_token_span(&raw[lo..hi])?;
    if seg.len() != TOKEN_LEN {
        return Err(P2pError::InvalidCode(format!(
            "expected {TOKEN_LEN}-character pairing token, got {}",
            seg.len()
        )));
    }

    let mut vals = [0u8; TOKEN_LEN];
    for (i, &b) in seg.iter().enumerate() {
        let Some(v) = b64url_val(b) else {
            wipe_bytes(&mut vals);
            return Err(P2pError::InvalidCode("invalid base64url character in pairing token".into()));
        };
        vals[i] = v;
    }
    // 22 * 6 = 132 bits for a 128-bit token: the low 4 bits of char 21 must be zero.
    if (vals[21] & 0x0f) != 0 {
        wipe_bytes(&mut vals);
        return Err(P2pError::InvalidCode("non-canonical trailing bits in pairing token".into()));
    }

    let mut out = [0u8; 16];
    for g in 0..5 {
        let ci = g * 4;
        let bi = g * 3;
        let v = (u32::from(vals[ci]) << 18)
            | (u32::from(vals[ci + 1]) << 12)
            | (u32::from(vals[ci + 2]) << 6)
            | u32::from(vals[ci + 3]);
        out[bi] = (v >> 16) as u8;
        out[bi + 1] = (v >> 8) as u8;
        out[bi + 2] = v as u8;
    }
    out[15] = (vals[20] << 2) | (vals[21] >> 4);
    wipe_bytes(&mut vals);
    Ok(out)
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let tag = hmac_sign(&HmacKey::new(HMAC_SHA256, key), data);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

/// RFC 5869 §2.3 HKDF-SHA256-Expand for a single 32-byte block (`T(1) = HMAC(PRK, info || 0x01)`).
fn hkdf_expand_32(prk: &[u8; 32], info: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(info.len() + 1);
    buf.extend_from_slice(info);
    buf.push(0x01);
    let out = hmac_sha256(prk, &buf);
    wipe_bytes(&mut buf);
    out
}

fn hkdf_expand_16(prk: &[u8; 32], info: &[u8]) -> [u8; 16] {
    let mut full = hkdf_expand_32(prk, info);
    let mut out = [0u8; 16];
    out.copy_from_slice(&full[..16]);
    wipe_bytes(&mut full);
    out
}

fn sha256_parts(parts: &[&[u8]]) -> [u8; 32] {
    let mut ctx = DigestContext::new(&SHA256);
    for part in parts {
        ctx.update(part);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(ctx.finish().as_ref());
    out
}

/// Derives [`TokenKeys`] from raw 16-byte token entropy using RFC 5869 HKDF-SHA256.
pub fn derive_token_keys(token: &[u8; 16]) -> Result<TokenKeys, P2pError> {
    let mut prk = hmac_sha256(TOKEN_SALT, token);
    let mut lookup_seed = hkdf_expand_32(&prk, TOKEN_LOOKUP_INFO);
    let lookup_pub = match ed25519_public_key(&lookup_seed) {
        Ok(pk) => pk,
        Err(err) => {
            wipe_bytes(&mut lookup_seed);
            wipe_bytes(&mut prk);
            return Err(err);
        }
    };
    let lookup_hash = sha256_parts(&[TOKEN_LOOKUP_HASH_DOMAIN, &[0x00], &lookup_pub]);
    let psk = hkdf_expand_32(&prk, TOKEN_PSK_INFO);
    wipe_bytes(&mut prk);
    Ok(TokenKeys { lookup_seed, lookup_pub, lookup_hash, psk })
}

fn derive_req_key(psk: &[u8; 32], nonce_j: &[u8; 32], eph_j: &[u8; 32]) -> [u8; 16] {
    let mut info = Vec::with_capacity(TOKEN_REQ_INFO.len() + 64);
    info.extend_from_slice(TOKEN_REQ_INFO);
    info.extend_from_slice(nonce_j);
    info.extend_from_slice(eph_j);
    let key = hkdf_expand_16(psk, &info);
    wipe_bytes(&mut info);
    key
}

fn derive_resp_key(psk: &[u8; 32], dh: &[u8; 32], th: &[u8; 32]) -> [u8; 16] {
    let mut prk = hmac_sha256(psk, dh);
    let mut info = Vec::with_capacity(TOKEN_RESP_INFO.len() + 32);
    info.extend_from_slice(TOKEN_RESP_INFO);
    info.extend_from_slice(th);
    let key = hkdf_expand_16(&prk, &info);
    wipe_bytes(&mut info);
    wipe_bytes(&mut prk);
    key
}

fn x25519_public(secret: &[u8; 32]) -> Result<[u8; 32], P2pError> {
    let sk = PrivateKey::from_private_key(&X25519, secret)
        .map_err(|_| P2pError::PairFailed("invalid X25519 private key".into()))?;
    let pk = sk
        .compute_public_key()
        .map_err(|_| P2pError::PairFailed("failed to compute X25519 public key".into()))?;
    let mut out = [0u8; 32];
    if pk.as_ref().len() != 32 {
        return Err(P2pError::PairFailed("unexpected X25519 public key length".into()));
    }
    out.copy_from_slice(pk.as_ref());
    Ok(out)
}

fn x25519_shared(secret: &[u8; 32], peer: &[u8; 32]) -> Result<[u8; 32], P2pError> {
    let sk = PrivateKey::from_private_key(&X25519, secret)
        .map_err(|_| P2pError::PairFailed("invalid X25519 private key".into()))?;
    let peer_pk = UnparsedPublicKey::new(&X25519, peer);
    let mut out = agree(
        &sk,
        peer_pk,
        P2pError::PairFailed("rejected low-order X25519 peer key".into()),
        |shared| {
            if shared.len() != 32 {
                return Err(P2pError::PairFailed("unexpected X25519 shared secret length".into()));
            }
            let mut buf = [0u8; 32];
            buf.copy_from_slice(shared);
            Ok(buf)
        },
    )?;
    if ct_eq(&out, &[0u8; 32]) {
        wipe_bytes(&mut out);
        return Err(P2pError::PairFailed("rejected all-zero X25519 shared secret".into()));
    }
    Ok(out)
}

fn aead_seal(key: &[u8; 16], aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, P2pError> {
    let unbound = UnboundKey::new(&AES_128_GCM, key)
        .map_err(|_| P2pError::PairFailed("invalid AES-128-GCM key".into()))?;
    let aead = LessSafeKey::new(unbound);
    let mut buf = Vec::with_capacity(plain.len() + TOKEN_TAG_LEN);
    buf.extend_from_slice(plain);
    if aead
        .seal_in_place_append_tag(Nonce::assume_unique_for_key([0u8; 12]), Aad::from(aad), &mut buf)
        .is_err()
    {
        wipe_bytes(&mut buf);
        return Err(P2pError::PairFailed("AES-128-GCM seal failed".into()));
    }
    Ok(buf)
}

fn aead_open(key: &[u8; 16], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, P2pError> {
    let unbound = UnboundKey::new(&AES_128_GCM, key)
        .map_err(|_| P2pError::PairFailed("invalid AES-128-GCM key".into()))?;
    let aead = LessSafeKey::new(unbound);
    let mut buf = sealed.to_vec();
    let plain_len = match aead.open_in_place(
        Nonce::assume_unique_for_key([0u8; 12]),
        Aad::from(aad),
        &mut buf,
    ) {
        Ok(plain) => plain.len(),
        Err(_) => {
            wipe_bytes(&mut buf);
            return Err(P2pError::PairFailed("TokenResp authentication failed (bad MAC)".into()));
        }
    };
    buf.truncate(plain_len);
    Ok(buf)
}

enum JoinerState {
    AwaitingResp {
        psk: [u8; 32],
        eph_j_sk: [u8; 32],
        req_frame: Vec<u8>,
    },
    Completed,
    Failed,
}

/// Joiner-side single-use `opencode-pair-token/1` handshake session.
///
/// Consumes its `AwaitingResp` state on the first [`TokenJoiner::finish`] call (wiping all session
/// secrets on both success and failure) so a second `TokenResp` is always rejected.
pub struct TokenJoiner {
    state: JoinerState,
}

impl Drop for TokenJoiner {
    fn drop(&mut self) {
        if let JoinerState::AwaitingResp { psk, eph_j_sk, req_frame } = &mut self.state {
            wipe_bytes(psk);
            wipe_bytes(eph_j_sk);
            wipe_bytes(req_frame);
        }
    }
}

impl TokenJoiner {
    /// Builds an encrypted, joiner-signed `TokenReq` frame and returns `(session, req_frame)`.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        keys: &TokenKeys,
        client_seed: &[u8; 32],
        role: &str,
        name: &str,
        platform: &str,
        nonce_j: &[u8; 32],
        eph_j_sk: &[u8; 32],
    ) -> Result<(Self, Vec<u8>), P2pError> {
        let identity = Identity::from_seed(*client_seed)?;
        let eph_j = x25519_public(eph_j_sk)?;

        let mut req_aad = [0u8; TOKEN_REQ_AAD_LEN];
        req_aad[0] = TOKEN_WIRE_VERSION;
        req_aad[1] = TOKEN_MSG_REQ;
        req_aad[2..34].copy_from_slice(&keys.lookup_hash);
        req_aad[34..66].copy_from_slice(nonce_j);
        req_aad[66..98].copy_from_slice(&eph_j);

        let mut body = encode_enroll_req(identity.public_key(), role, name, platform)?;
        let inner_digest = sha256_parts(&[&req_aad, &body]);
        let mut sig_msg = Vec::with_capacity(TOKEN_JOINER_SIG_DOMAIN.len() + 33);
        sig_msg.extend_from_slice(TOKEN_JOINER_SIG_DOMAIN);
        sig_msg.push(0x00);
        sig_msg.extend_from_slice(&inner_digest);
        let joiner_sig = identity.sign(&sig_msg);
        wipe_bytes(&mut sig_msg);

        let mut pt = Vec::with_capacity(body.len() + TOKEN_SIG_LEN);
        pt.extend_from_slice(&body);
        pt.extend_from_slice(&joiner_sig);
        wipe_bytes(&mut body);

        let mut k_req = derive_req_key(&keys.psk, nonce_j, &eph_j);
        let ct_res = aead_seal(&k_req, &req_aad, &pt);
        wipe_bytes(&mut k_req);
        wipe_bytes(&mut pt);
        let ct = ct_res?;

        let mut frame = Vec::with_capacity(TOKEN_REQ_AAD_LEN + ct.len());
        frame.extend_from_slice(&req_aad);
        frame.extend_from_slice(&ct);
        let saved = frame.clone();
        let joiner = Self {
            state: JoinerState::AwaitingResp {
                psk: keys.psk,
                eph_j_sk: *eph_j_sk,
                req_frame: saved,
            },
        };
        Ok((joiner, frame))
    }

    /// Decrypts and verifies a `TokenResp` frame, checking strict Ed25519 `host_sig` against
    /// `enroll_resp.server_pub`, and wipes all session secrets.
    pub fn finish(&mut self, resp_frame: &[u8]) -> Result<EnrollResp, P2pError> {
        let prev = std::mem::replace(&mut self.state, JoinerState::Failed);
        let JoinerState::AwaitingResp { mut psk, mut eph_j_sk, mut req_frame } = prev else {
            self.state = prev;
            return Err(P2pError::PairFailed("TokenJoiner already finished".into()));
        };
        let res = finish_inner(&psk, &eph_j_sk, &req_frame, resp_frame);
        wipe_bytes(&mut psk);
        wipe_bytes(&mut eph_j_sk);
        wipe_bytes(&mut req_frame);
        if res.is_ok() {
            self.state = JoinerState::Completed;
        }
        res
    }
}

fn finish_inner(
    psk: &[u8; 32],
    eph_j_sk: &[u8; 32],
    req_frame: &[u8],
    resp_frame: &[u8],
) -> Result<EnrollResp, P2pError> {
    if !(TOKEN_RESP_MIN_LEN..=TOKEN_RESP_MAX_LEN).contains(&resp_frame.len()) {
        return Err(P2pError::PairFailed(format!(
            "invalid TokenResp length: {}",
            resp_frame.len()
        )));
    }
    if resp_frame[0] != TOKEN_WIRE_VERSION || resp_frame[1] != TOKEN_MSG_RESP {
        return Err(P2pError::PairFailed("invalid TokenResp header".into()));
    }
    let resp_aad = &resp_frame[..TOKEN_RESP_AAD_LEN];
    let resp_ct = &resp_frame[TOKEN_RESP_AAD_LEN..];
    let mut eph_h = [0u8; 32];
    eph_h.copy_from_slice(&resp_aad[34..66]);

    let mut dh = x25519_shared(eph_j_sk, &eph_h)?;
    let th = sha256_parts(&[TOKEN_TRANSCRIPT_DOMAIN, &[0x00], req_frame, resp_aad]);
    let mut k_resp = derive_resp_key(psk, &dh, &th);
    wipe_bytes(&mut dh);

    let pt_res = aead_open(&k_resp, resp_aad, resp_ct);
    wipe_bytes(&mut k_resp);
    let mut pt = pt_res?;

    if pt.len() < MIN_ENROLL_RESP_BODY_LEN + TOKEN_SIG_LEN {
        wipe_bytes(&mut pt);
        return Err(P2pError::PairFailed("truncated TokenResp plaintext".into()));
    }
    let body_end = pt.len() - TOKEN_SIG_LEN;
    let mut sig = [0u8; TOKEN_SIG_LEN];
    sig.copy_from_slice(&pt[body_end..]);

    let resp = match decode_enroll_resp(&pt[..body_end]) {
        Ok(r) => r,
        Err(err) => {
            wipe_bytes(&mut pt);
            return Err(err);
        }
    };
    let body_digest = digest(&SHA256, &pt[..body_end]);
    wipe_bytes(&mut pt);

    let mut sig_msg = Vec::with_capacity(TOKEN_HOST_SIG_DOMAIN.len() + 65);
    sig_msg.extend_from_slice(TOKEN_HOST_SIG_DOMAIN);
    sig_msg.push(0x00);
    sig_msg.extend_from_slice(&th);
    sig_msg.extend_from_slice(body_digest.as_ref());
    let valid = verify_ed25519_strict(&resp.server_pub, &sig_msg, &sig);
    wipe_bytes(&mut sig_msg);
    if !valid {
        return Err(P2pError::PairFailed("invalid host signature in TokenResp".into()));
    }
    Ok(resp)
}

/// Redeems a 22-character pairing token over `blood-p2p` (`pair_lookup` + `opencode-pair-token/1`
/// 1-RTT authenticated enrollment), reusing the shared [`P2pEndpoint`] for `(client_seed, relays)`
/// so already-connected servers are never kicked with `duplicate_login`.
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

/// Executes a single `pair_lookup` + `opencode-pair-token/1` 1-RTT enrollment on an existing
/// shared [`P2pEndpoint`], cleanly aborting only the pairing connection (never shutting down `ep`).
pub(crate) fn pair_on_endpoint(
    ep: &P2pEndpoint,
    code: &str,
    relay_list: &[String],
    client_seed: &[u8; 32],
    role: &str,
    name: &str,
    platform: &str,
) -> Result<EnrolledServer, P2pError> {
    let mut raw_token = parse_pair_token(code)?;
    let keys_res = derive_token_keys(&raw_token);
    wipe_bytes(&mut raw_token);
    let keys = keys_res?;

    ep.wait_signal_ready(CONNECT_TIMEOUT)
        .map_err(|err| P2pError::RelayUnavailable(err.to_string()))?;

    let lookup = ep.pair_lookup(keys.lookup_pub, LOOKUP_TIMEOUT).map_err(|err| match &err {
        P2pError::Signal { code, .. } if code == "invalid_signature" || code == "invalid_format" => err,
        _ => P2pError::RelayUnavailable(err.to_string()),
    })?;
    let hit = match lookup {
        Some(hit) if hit.status == PairStatus::Open => hit,
        Some(hit) => return Err(P2pError::CodeUnavailable(hit.status)),
        None => return Err(P2pError::NotFound),
    };

    let conn = ep.connect(hit.host_pub, PAIR_ALPN, CONNECT_TIMEOUT)?;
    let exchange = (|| -> Result<EnrollResp, P2pError> {
        let stream = conn.open_stream()?;
        let mut nonce_j = random_bytes::<32>()?;
        let mut eph_j_sk = match random_bytes::<32>() {
            Ok(b) => b,
            Err(err) => {
                wipe_bytes(&mut nonce_j);
                return Err(err);
            }
        };
        let start_res =
            TokenJoiner::start(&keys, client_seed, role, name, platform, &nonce_j, &eph_j_sk);
        wipe_bytes(&mut nonce_j);
        wipe_bytes(&mut eph_j_sk);
        let (mut joiner, req_frame) = start_res?;

        stream.write_frame(&req_frame)?;
        let resp_frame = stream
            .read_frame(Some(STEP_TIMEOUT))?
            .ok_or_else(|| P2pError::PairFailed("host closed stream before TokenResp".into()))?;
        let raw = joiner.finish(&resp_frame)?;
        if !ct_eq(&raw.server_pub, &hit.host_pub) {
            return Err(P2pError::PairFailed(
                "enrolled server key does not match rendezvous host key".into(),
            ));
        }
        stream.half_close();
        Ok(raw)
    })();
    drop(keys);
    conn.abort_and_wait(CloseReason::LocalClose, Duration::from_millis(250));
    drop(conn);

    let raw = exchange?;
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
