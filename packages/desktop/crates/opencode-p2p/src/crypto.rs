//! Ed25519 identity derivation, signing, signature verification, hex encoding, and CSPRNG helpers.

use aws_lc_rs::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};

use crate::error::{P2pError, PairStatus};

const SIG_AUTH_DOMAIN: &[u8] = b"blood-p2p.v1.sig-auth";
const PAIR_PUB_DOMAIN: &[u8] = b"blood-p2p.v1.pair-pub";

/// Ed25519 peer identity derived from a 32-byte seed.
pub struct Identity {
    seed: [u8; 32],
    keypair: Ed25519KeyPair,
    public_key: [u8; 32],
    id_hex: String,
}

impl Identity {
    pub fn from_seed(seed: [u8; 32]) -> Result<Self, P2pError> {
        let keypair = Ed25519KeyPair::from_seed_unchecked(&seed)
            .map_err(|_| P2pError::InvalidArgument("invalid Ed25519 seed".into()))?;
        let mut public_key = [0u8; 32];
        let raw_pub = keypair.public_key().as_ref();
        if raw_pub.len() != 32 {
            return Err(P2pError::InvalidArgument("unexpected Ed25519 public key length".into()));
        }
        public_key.copy_from_slice(raw_pub);
        let id_hex = hex_encode(&public_key);
        Ok(Self { seed, keypair, public_key, id_hex })
    }

    pub fn seed(&self) -> &[u8; 32] {
        &self.seed
    }

    pub fn public_key(&self) -> &[u8; 32] {
        &self.public_key
    }

    pub fn id_hex(&self) -> &str {
        &self.id_hex
    }

    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        let sig = self.keypair.sign(msg);
        let mut out = [0u8; 64];
        let raw = sig.as_ref();
        if raw.len() == 64 {
            out.copy_from_slice(raw);
        }
        out
    }
}

/// Derives the 32-byte Ed25519 public key corresponding to `seed`.
pub fn ed25519_public_key(seed: &[u8; 32]) -> Result<[u8; 32], P2pError> {
    Ok(*Identity::from_seed(*seed)?.public_key())
}

/// Verifies an Ed25519 signature over `msg` using raw 32-byte `public_key`.
pub fn verify_ed25519(public_key: &[u8; 32], msg: &[u8], signature: &[u8; 64]) -> bool {
    UnparsedPublicKey::new(&ED25519, public_key).verify(msg, signature).is_ok()
}

/// Builds the 53-byte relay auth challenge preimage `"blood-p2p.v1.sig-auth" || nonce[32]`.
pub fn build_auth_message(nonce: &[u8; 32]) -> [u8; 53] {
    let mut out = [0u8; 53];
    out[..21].copy_from_slice(SIG_AUTH_DOMAIN);
    out[21..].copy_from_slice(nonce);
    out
}

/// Builds the 63-byte `pair_publish` signing preimage:
/// `"blood-p2p.v1.pair-pub" || 0x00 || u64_be(seq) || status_byte || host_pub[32]`.
pub fn build_pair_publish_message(seq: u64, status: PairStatus, host_pub: &[u8; 32]) -> [u8; 63] {
    let mut out = [0u8; 63];
    out[..21].copy_from_slice(PAIR_PUB_DOMAIN);
    out[21] = 0x00;
    out[22..30].copy_from_slice(&seq.to_be_bytes());
    out[30] = status.wire_byte();
    out[31..63].copy_from_slice(host_pub);
    out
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