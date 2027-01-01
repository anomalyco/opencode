//! Experimental MCP Apps (`io.modelcontextprotocol/ui`) desktop host.
//!
//! Renders interactive views attached to completed MCP tool calls (and completed Code Mode
//! `execute` inner calls) inside isolated `ContextKind::Private` `browser-pane` tabs backed by a
//! static loopback wrapper page (`server`) with an opaque-origin sandboxed `srcdoc` iframe and a
//! JSON-RPC 2.0 bridge (`protocol`, `bridge`). Views can move to a native transient `"mcp-app"`
//! side-panel tab (`panel`) while staying live. On `wasm32`, `web` exposes zero-sized no-op stubs
//! with no native dependencies.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
pub mod web;

#[cfg(not(target_arch = "wasm32"))]
mod bridge;
#[cfg(not(target_arch = "wasm32"))]
pub mod chat;
#[cfg(not(target_arch = "wasm32"))]
mod group;
#[cfg(not(target_arch = "wasm32"))]
pub mod host;
#[cfg(not(target_arch = "wasm32"))]
mod lifecycle;
#[cfg(not(target_arch = "wasm32"))]
mod machine;
#[cfg(not(target_arch = "wasm32"))]
pub mod panel;
#[cfg(not(target_arch = "wasm32"))]
pub mod poll;
#[cfg(not(target_arch = "wasm32"))]
mod protocol;
#[cfg(not(target_arch = "wasm32"))]
mod reveal;
#[cfg(not(target_arch = "wasm32"))]
mod server;
#[cfg(not(target_arch = "wasm32"))]
pub mod state;
#[cfg(not(target_arch = "wasm32"))]
pub mod view;

#[cfg(target_arch = "wasm32")]
pub use web::{McpApps, PLUGIN};

#[cfg(not(target_arch = "wasm32"))]
pub use panel::PLUGIN;
#[cfg(not(target_arch = "wasm32"))]
pub use chat::McpAppChat;
#[cfg(not(target_arch = "wasm32"))]
pub use state::McpApps;
