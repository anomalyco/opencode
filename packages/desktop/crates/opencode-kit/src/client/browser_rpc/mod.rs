//! Binary multiplexed WebSocket stream client, explicit proxy state machine, and remote
//! loopback tunnel proxy for the OpenCode server's per-server browser tunnel endpoints
//! (`/api/experimental/browser/tunnel{,/token,/grant}`).

#[cfg(not(target_arch = "wasm32"))]
mod framing;
pub mod http;
pub mod proxy_machine;
#[cfg(not(target_arch = "wasm32"))]
pub mod stream_mux;
#[cfg(not(target_arch = "wasm32"))]
pub mod stream_wire;
#[cfg(not(target_arch = "wasm32"))]
pub mod tunnel;
pub mod types;

pub use http::{AbortHandle, classify_error};
pub use proxy_machine::{ProxyEffect, ProxyEvent, ProxyState, ReadEvent, ReadState};
#[cfg(not(target_arch = "wasm32"))]
pub use stream_mux::{ClientMux, MuxConfig, MuxStream, ReadOutcome};
#[cfg(not(target_arch = "wasm32"))]
pub use stream_wire::{Frame, FrameType, ResetCode, WireProtocolError};
#[cfg(not(target_arch = "wasm32"))]
pub use tunnel::client as tunnel_client;
#[cfg(not(target_arch = "wasm32"))]
pub use tunnel::client::{open_authenticated_websocket, resolve_browser_tunnel_url};
#[cfg(not(target_arch = "wasm32"))]
pub use tunnel::diag::{
    ProxyMethod, ProxyRejectCause, TransportModeTag, TunnelDiag, TunnelDiagSink, UpgradePhase,
    sanitize_token,
};
#[cfg(not(target_arch = "wasm32"))]
pub use tunnel::proxy as tunnel_proxy;
#[cfg(not(target_arch = "wasm32"))]
pub use tunnel::proxy::{PROXY_REALM, ProxyCredentials, TunnelProxy};
pub use types::{
    BROWSER_TUNNEL_GRANT_PATH, BROWSER_TUNNEL_PATH, BROWSER_TUNNEL_TOKEN_HEADER,
    BROWSER_TUNNEL_TOKEN_HEADER_VALUE, BROWSER_TUNNEL_TOKEN_PATH, CLOSE_ATTACHMENT_CLOSED,
    CLOSE_ATTACHMENT_REPLACED, MAX_TUNNELS, MuxCloseInfo, RpcCallError, RpcCallErrorKind,
    STREAM_PROTOCOL_VERSION, TUNNEL_CHUNK_BYTES, TunnelTarget, TunnelTicket, TunnelUpgradeError,
    TunnelUpgradeFailureKind, new_connection_id, uuid_v4,
};
