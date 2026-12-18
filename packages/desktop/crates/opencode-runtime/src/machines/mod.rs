//! Pure headless session, inbox, resync, and memory-reclaim state machines extracted from
//! `apps/desktop`.

pub mod fork;
pub mod memory_reclaim;
pub mod new_session;
pub mod pages;
pub mod resync;
pub mod rewind;
pub mod send_failed;
pub mod send_reason;
