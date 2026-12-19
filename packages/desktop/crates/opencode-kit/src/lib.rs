//! A Rune-side OpenCode client: the server connection and event stream (`client`), and the
//! sessions and transcripts they describe (`model`).

// A browser's requests speak ureq's API too (ureq-web), so the request code is the same there.
#[cfg(target_arch = "wasm32")]
extern crate ureq_web as ureq;

pub mod async_task;
pub mod client;
#[cfg(not(target_arch = "wasm32"))]
pub use client::browser_rpc;
pub use client::mcp as client_mcp;
pub mod integration;
pub mod json;
pub mod local_service;
pub mod machine_path;
pub mod mention;
pub mod model;
pub mod pairing;
pub mod path;
pub mod persistent_pty;
pub mod plain_error;
pub mod project;
pub mod prompt;
pub mod pty;
pub mod quote;
pub mod servers;
mod session_ops;
pub mod wire_error;

#[cfg(not(target_arch = "wasm32"))]
static THREAD_TAG: std::sync::OnceLock<fn(&'static str)> = std::sync::OnceLock::new();

/// Registers the host allocator thread-tagging hook (e.g. `procwatch::alloc::tag_thread`)
/// applied when native client worker threads start.
#[cfg(not(target_arch = "wasm32"))]
pub fn configure_thread_tag(tag: fn(&'static str)) {
    THREAD_TAG.set(tag).ok();
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn tag_thread(name: &'static str) {
    if let Some(tag) = THREAD_TAG.get() {
        tag(name);
    }
}

/// Approximate heap bytes retained by process-wide `opencode-kit` sidecar stores (`mention`,
/// `project`, `quote`, `model::inbox`, `model::secret`, `model::cold_chunks`, `user_created`,
/// and `streaming_parts`). Excludes `user_files` and `interners` (reported separately).
pub fn stores_estimated_bytes() -> usize {
    let user_created = model::USER_CREATED_STORE.get().map_or(0, |lock| {
        let map = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.capacity()
            .saturating_mul(size_of::<String>() + size_of::<model::UserCreated>() + 1)
            .saturating_add(map.keys().fold(0usize, |acc, k| acc.saturating_add(k.capacity())))
    });
    mention::estimated_bytes()
        .saturating_add(project::estimated_bytes())
        .saturating_add(quote::estimated_bytes())
        .saturating_add(user_created)
        .saturating_add(model::user_agent_store_bytes())
        .saturating_add(model::inbox::store_bytes())
        .saturating_add(model::secret::store_bytes())
        .saturating_add(model::cold_chunks::store_bytes())
        .saturating_add(model::transcript::streaming_store_bytes())
}
