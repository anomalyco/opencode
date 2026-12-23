//! Pure headless session, inbox, undo, stop, missing-location, metadata, stream-slice, resync,
//! hibernation, plugin drag-and-drop/dormancy/aux-window, VM GC, boot-notice, deep-link, tab-undo,
//! and memory-reclaim state machines extracted from `apps/desktop`.

pub mod archive_trail;
#[cfg(not(target_arch = "wasm32"))]
pub mod aux_window;
pub mod boot_notice;
pub mod composer_undo;
pub mod context_window;
pub mod deep_link;
pub mod fork;
pub mod location_flags;
pub mod location_missing;
pub mod memory_reclaim;
pub mod new_session;
pub mod pages;
pub mod plugin_dnd;
pub mod plugin_warmth;
pub mod request_reads;
pub mod resync;
pub mod rewind;
pub mod send_failed;
pub mod send_reason;
pub mod stop;
pub mod stream_slice;
pub mod tab_hibernate;
pub mod tab_undo;
pub mod viewed;
pub mod vm_gc;
