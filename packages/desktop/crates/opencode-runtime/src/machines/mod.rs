//! Pure headless session, inbox, and memory-reclaim state machines extracted from `apps/desktop`.

pub mod fork;
pub mod memory_reclaim;
pub mod pages;
pub mod rewind;
pub mod send_failed;
pub mod send_reason;
