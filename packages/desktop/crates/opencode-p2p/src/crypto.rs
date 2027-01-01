//! Ed25519 identity derivation, signing, strict signature verification, hex encoding, and CSPRNG
//! helpers.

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

/// Returns true iff compressed edwards25519 point `pt` has canonical `y < p` (`p = 2^255 - 19`)
/// and is neither one of the 8 small-order torsion points (orders 1, 2, 4, 8) nor either
/// non-canonical `-0` encoding (`x = 0` occurs only at `y = 1` and `y = p - 1`).
#[inline]
fn ed_point_strict(pt: &[u8; 32]) -> bool {
    let y0 = u64::from_le_bytes([pt[0], pt[1], pt[2], pt[3], pt[4], pt[5], pt[6], pt[7]]);
    let y1 = u64::from_le_bytes([pt[8], pt[9], pt[10], pt[11], pt[12], pt[13], pt[14], pt[15]]);
    let y2 = u64::from_le_bytes([pt[16], pt[17], pt[18], pt[19], pt[20], pt[21], pt[22], pt[23]]);
    let y3 = u64::from_le_bytes([pt[24], pt[25], pt[26], pt[27], pt[28], pt[29], pt[30], pt[31]])
        & 0x7fff_ffff_ffff_ffff;
    // Reject non-canonical y >= p = 2^255 - 19 and y = p - 1 (order 2, plus -0 sign bit).
    if y3 == 0x7fff_ffff_ffff_ffff && (y1 & y2) == u64::MAX && y0 >= 0xffff_ffff_ffff_ffec {
        return false;
    }
    // Reject y = 0 (both order-4 points) and y = 1 (identity, plus -0 sign bit).
    if (y1 | y2 | y3) == 0 && y0 <= 1 {
        return false;
    }
    // Reject all 4 order-8 torsion points (two y-coordinates, both sign bits).
    if y0 == 0xb027_b2c2_8f95_e826
        && y1 == 0xf098_eff2_89f4_c345
        && y2 == 0x3933_c6d3_05ac_dfd5
        && y3 == 0x05fc_536d_8802_38b1
    {
        return false;
    }
    if y0 == 0x4fd8_4d3d_706a_17c7
        && y1 == 0x0f67_100d_760b_3cba
        && y2 == 0xc6cc_392c_fa53_202a
        && y3 == 0x7a03_ac92_77fd_c74e
    {
        return false;
    }
    true
}

/// Returns true iff little-endian 32-byte scalar `sig[32..64]` satisfies `S < L`.
#[inline]
fn ed_scalar_canonical(sig: &[u8; 64]) -> bool {
    let s0 = u64::from_le_bytes([sig[32], sig[33], sig[34], sig[35], sig[36], sig[37], sig[38], sig[39]]);
    let s1 = u64::from_le_bytes([sig[40], sig[41], sig[42], sig[43], sig[44], sig[45], sig[46], sig[47]]);
    let s2 = u64::from_le_bytes([sig[48], sig[49], sig[50], sig[51], sig[52], sig[53], sig[54], sig[55]]);
    let s3 = u64::from_le_bytes([sig[56], sig[57], sig[58], sig[59], sig[60], sig[61], sig[62], sig[63]]);
    if s3 != 0x1000_0000_0000_0000 {
        return s3 < 0x1000_0000_0000_0000;
    }
    if s2 != 0 {
        return false;
    }
    if s1 != 0x14de_f9de_a2f7_9cd6 {
        return s1 < 0x14de_f9de_a2f7_9cd6;
    }
    s0 < 0x5812_631a_5cf5_d3ed
}

/// Strict Ed25519 verification: rejects non-canonical `S >= L`, non-canonical `y >= p`, `-0`,
/// and all 8 small-order torsion points on both `public_key` and `R` before delegating to
/// `aws-lc-rs` (guards against backends accepting `(A = I, R = I, S = 0)`).
pub fn verify_ed25519_strict(public_key: &[u8; 32], msg: &[u8], signature: &[u8; 64]) -> bool {
    if !ed_scalar_canonical(signature) {
        return false;
    }
    let mut r = [0u8; 32];
    r.copy_from_slice(&signature[..32]);
    if !ed_point_strict(public_key) || !ed_point_strict(&r) {
        return false;
    }
    UnparsedPublicKey::new(&ED25519, public_key).verify(msg, signature).is_ok()
}

/// Verifies an Ed25519 signature strictly over `msg` using raw 32-byte `public_key`.
pub fn verify_ed25519(public_key: &[u8; 32], msg: &[u8], signature: &[u8; 64]) -> bool {
    verify_ed25519_strict(public_key, msg, signature)
}

/// Constant-time equality check over fixed-size byte arrays.
#[inline]
pub(crate) fn ct_eq<const N: usize>(a: &[u8; N], b: &[u8; N]) -> bool {
    let mut diff = 0u8;
    for i in 0..N {
        diff |= a[i] ^ b[i];
    }
    diff == 0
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
