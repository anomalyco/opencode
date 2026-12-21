//! What a launch draws from the app's saved state before its server answers, each kept in the
//! boot record so the first frame has it with no file read of its own: the session list, the
//! models' names and the scroll bars' gutters; and the tab a restored subagent's page belongs to.

pub mod catalog;
pub mod gutters;
pub mod list;
pub mod page_tab;

/// Stable `(storage_key, server_id)` pair for `saved_list` / `saved_catalog`:
/// - Managed native sidecar (`!wasm32 && !has_explicit_server()`): uses the unhashed key and
///   `"sidecar:local"` so Frame-0 restore hits before an ephemeral port is discovered.
/// - Browser (`wasm32`) and explicit `--server` / `OPENCODE_SERVER_URL`: namespaces the key by
///   the 64-bit FNV-1a hash of canonical `server_base` so switching A -> B -> A retains both caches.
pub(super) fn scope(server_base: &str, base_key: &str) -> (String, String) {
    if !cfg!(target_arch = "wasm32") && !crate::servers::has_explicit_server() {
        return (base_key.to_owned(), "sidecar:local".to_owned());
    }
    let canonical = server_base.trim_end_matches('/');
    let hash = crate::windows::fnv1a_64(canonical.as_bytes());
    (format!("{base_key}.{hash:016x}"), canonical.to_owned())
}
