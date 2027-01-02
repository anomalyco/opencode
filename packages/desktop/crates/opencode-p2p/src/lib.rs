//! Native `blood-p2p` client transport (`opencode-http/1`) and 128-bit token pairing
//! (`opencode-pair-token/1`) for OpenCode Desktop.
//!
//! All `unsafe` FFI code is strictly isolated inside `crate::ffi`. On `wasm32`, only the shared
//! error and constant definitions are compiled.

pub mod error;

pub use error::{
    BP_VERSION, CloseReason, ConnPhase, DEFAULT_RELAY_URL, DEFAULT_STUN_ADDR, HTTP_ALPN,
    MAX_FRAME_BYTES, PAIR_ALPN, P2pError, PairStatus, PathMode,
};

#[cfg(not(target_arch = "wasm32"))]
mod codec;
#[cfg(not(target_arch = "wasm32"))]
mod crypto;
#[cfg(not(target_arch = "wasm32"))]
mod endpoint;
#[cfg(not(target_arch = "wasm32"))]
mod ffi;
#[cfg(not(target_arch = "wasm32"))]
mod pair;
#[cfg(not(target_arch = "wasm32"))]
mod pool;
#[cfg(not(target_arch = "wasm32"))]
mod signal;
#[cfg(not(target_arch = "wasm32"))]
mod stream;
#[cfg(not(target_arch = "wasm32"))]
mod stun;

#[cfg(not(target_arch = "wasm32"))]
pub use codec::{EnrollResp, PathInfo};
#[cfg(not(target_arch = "wasm32"))]
pub use crypto::{
    Identity, ed25519_public_key, hex_decode_exact, hex_encode, random_bytes, verify_ed25519_strict,
};
#[cfg(not(target_arch = "wasm32"))]
pub use endpoint::{P2pConn, P2pEndpoint};
#[cfg(not(target_arch = "wasm32"))]
pub use ffi::is_library_available;
#[cfg(not(target_arch = "wasm32"))]
pub use pair::{
    EnrolledServer, TokenJoiner, TokenKeys, derive_token_keys, encode_pair_token, pair_with_token,
    parse_pair_token,
};
#[cfg(not(target_arch = "wasm32"))]
pub use pool::{P2pClient, P2pTarget};
#[cfg(not(target_arch = "wasm32"))]
pub use stream::{P2pStream, ReadinessWaker};