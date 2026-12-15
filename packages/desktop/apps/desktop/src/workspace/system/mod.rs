#[cfg(bundle_assets)]
pub mod bundle;
pub mod crash_notice;
pub mod deep_links;
pub mod dirs;
pub mod errors;
pub mod export_logs;
pub mod folder_drop;
#[cfg(windows)]
pub mod install;
pub mod install_cli;
pub mod jump_list;
pub mod notifications;
pub mod open_in;
pub mod sounds;
pub mod speech;
