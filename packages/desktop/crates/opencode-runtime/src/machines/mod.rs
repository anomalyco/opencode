//! Pure headless session, inbox, metadata, resync, hibernation, plugin-dormancy, and memory-reclaim
//! state machines extracted from `apps/desktop`.

pub mod context_window;
pub mod fork;
pub mod location_flags;
pub mod memory_reclaim;
pub mod new_session;
pub mod pages;
pub mod plugin_warmth;
pub mod request_reads;
pub mod resync;
pub mod rewind;
pub mod send_failed;
pub mod send_reason;
pub mod tab_hibernate;
pub mod viewed;
