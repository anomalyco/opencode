//! Native `blood-p2p` client transport (`opencode-http/1`) and 128-bit token pairing
//! (`opencode-pair-token/2`) for OpenCode Desktop, backed by the sans-I/O `bp_ep_*` and
//! `bp_pair_*` C ABI (`blood-p2p` 0.8.0, `BP_VERSION = 0x0003_0100`).
//!
//! All `unsafe` FFI code is strictly isolated inside `crate::ffi`. On `wasm32`, only the shared
//! error and constant definitions are compiled.

pub mod error;

pub use error::{
    BP_VERSION, CloseReason, ConnPhase, DEFAULT_RELAY_URL, DEFAULT_STUN_ADDR, HTTP_ALPN,
    MAX_FRAME_BYTES, PAIR_ALPN, P2pAuthRejected, P2pError, PairStatus, PathMode,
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
mod net;
#[cfg(not(target_arch = "wasm32"))]
mod pair;
#[cfg(not(target_arch = "wasm32"))]
mod pool;
#[cfg(not(target_arch = "wasm32"))]
mod stream;
#[cfg(not(target_arch = "wasm32"))]
mod ws;

#[cfg(not(target_arch = "wasm32"))]
pub use codec::{EnrollResp, PathInfo};
#[cfg(not(target_arch = "wasm32"))]
pub use crypto::{Identity, hex_decode_exact, hex_encode, random_bytes};
#[cfg(not(target_arch = "wasm32"))]
pub use endpoint::{P2pConn, P2pEndpoint};
#[cfg(not(target_arch = "wasm32"))]
pub use ffi::is_library_available;
#[cfg(not(target_arch = "wasm32"))]
pub use pair::{EnrolledServer, pair_with_token, parse_pair_token};
#[cfg(not(target_arch = "wasm32"))]
pub use pool::{P2pClient, P2pTarget};
#[cfg(not(target_arch = "wasm32"))]
pub use stream::{P2pStream, ReadinessWaker};