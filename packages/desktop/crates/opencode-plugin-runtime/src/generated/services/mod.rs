//! Typed PsychoScript host service traits, static key tables, and registrars.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]

pub mod sessions;
pub mod models;
pub mod server;
pub mod servers;
pub mod http;
#[cfg(not(target_arch = "wasm32"))]
pub mod process;
pub mod store;
pub mod contracts;
pub mod console;
pub mod toast;
pub mod popover;
pub mod dialog;
pub mod tabs;
pub mod menu;
pub mod layout;
pub mod links;
pub mod commands;
pub mod theme;
pub mod app;
pub mod system;
pub mod notifications;
pub mod workspace;
pub mod diff;
pub mod terminal;
#[cfg(not(target_arch = "wasm32"))]
pub mod browser;
pub mod composer;
#[cfg(not(target_arch = "wasm32"))]
pub mod office;
#[cfg(not(target_arch = "wasm32"))]
pub mod updater;
pub mod diagnostics;
#[cfg(not(target_arch = "wasm32"))]
pub mod power;
#[cfg(not(target_arch = "wasm32"))]
pub mod qr;
#[cfg(not(target_arch = "wasm32"))]
pub mod askpass;
pub mod images;
pub mod video;
pub mod audio;
pub mod i18n;
pub mod web_socket;
pub mod plugins;
#[cfg(not(target_arch = "wasm32"))]
pub mod embeds;
#[cfg(not(target_arch = "wasm32"))]
pub mod windows;
pub mod timeline;
pub mod comments;
pub mod secrets;
