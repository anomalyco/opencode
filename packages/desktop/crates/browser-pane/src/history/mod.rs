//! Persistent browsing history, frecency omnibox search, and read-only user-explicit browser
//! history import matching upstream `UP-106` (`#65073`, `packages/gui-plugins/src/browser/history/`
//! and `profile/history.ts`).
//!
//! - Stores at most `MAX_PAGES` (`50_000`) `http(s)` web pages in `history.sqlite` (keeping at
//!   most `MAX_INDEX_PAGES` hot rows indexed in RAM and unloading the index after idle TTL) with
//!   `PRAGMA secure_delete = ON` so cleared history leaves zero remnants in free pages.
//! - Never records `file://`, `workspace://`, `artifact://`, `oc-preview://`, `about:`, `data:`,
//!   extension pages, credentialed URLs, or private/isolated preview contexts.
//! - Browser history import copies the source SQLite database into a private scratch directory
//!   and opens the copy strictly read-only (`SQLITE_OPEN_READ_ONLY`, `PRAGMA query_only = ON`)
//!   only on explicit user action, never on startup.

#[cfg(feature = "engine")]
pub mod import;
#[cfg_attr(not(feature = "engine"), allow(dead_code))]
pub mod page;
#[cfg_attr(not(feature = "engine"), allow(dead_code))]
pub mod search;
#[cfg(feature = "engine")]
mod sql;
#[cfg(feature = "engine")]
pub mod store;
#[cfg(feature = "engine")]
mod wal;

#[cfg(feature = "engine")]
pub use import::{ImportEngine, read_profile_history_in, sweep_stale_import_dirs};
pub use page::{FoundPage, MAX_INDEX_PAGES, MAX_PAGES, MAX_TITLE_LENGTH, MAX_URL_LENGTH, PageVisit, bare, page_key, page_title, sanitize_page_title, sanitize_url, web_page};
#[cfg(feature = "engine")]
pub use store::HistoryStore;
