//! Public identity snapshot (derived by `bp_ep_identity`), hex encoding, and OS CSPRNG helpers.

use crate::error::P2pError;

/// Public peer identity derived from a 32-byte Ed25519 seed by `bp_ep_identity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Identity {
    /// Raw 32-byte Ed25519 public key.
    pub public_key: [u8; 32],
    /// Hashed v2 32-byte `peer_id` (`SHA-256("blood-p2p.v2.peer-id\0\x01" || public_key)`).
    pub peer_id: [u8; 32],
}

impl Identity {
    pub fn public_key(&self) -> &[u8; 32] {
        &self.public_key
    }

    pub fn peer_id(&self) -> &[u8; 32] {
        &self.peer_id
    }

    pub fn public_key_hex(&self) -> String {
        hex_encode(&self.public_key)
    }

    pub fn peer_id_hex(&self) -> String {
        hex_encode(&self.peer_id)
    }
}

/// Fills a fixed-size array with OS cryptographic randomness.
pub fn random_bytes<const N: usize>() -> Result<[u8; N], P2pError> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out)
        .map_err(|e| P2pError::InvalidArgument(format!("CSPRNG failure: {e}")))?;
    Ok(out)
}

/// Encodes `bytes` as lowercase ASCII hex.
pub fn hex_encode(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes a fixed-length hex string into `[u8; N]`.
pub fn hex_decode_exact<const N: usize>(s: &str) -> Result<[u8; N], P2pError> {
    let raw = s.as_bytes();
    if raw.len() != N * 2 {
        return Err(P2pError::InvalidArgument(format!(
            "expected {} hex chars, got {}",
            N * 2,
            raw.len()
        )));
    }
    let mut out = [0u8; N];
    for (i, chunk) in raw.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0])
            .ok_or_else(|| P2pError::InvalidArgument("invalid hex character".into()))?;
        let lo = hex_nibble(chunk[1])
            .ok_or_else(|| P2pError::InvalidArgument("invalid hex character".into()))?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}