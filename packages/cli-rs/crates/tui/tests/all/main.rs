//! The TUI's integration tests, one module per area, linked into one binary so a suite run links the static
//! OpenTUI and tree-sitter set once. Select an area with `cargo test -p opencode-tui --test all <module>::`.

mod support;

#[global_allocator]
static HEAP: support::heap::Counting = support::heap::Counting;

mod actions;
mod animations;
mod app;
mod attach;
mod attention;
mod automations;
mod click_focus;
mod cold_catalogs;
mod complete;
mod composer;
mod config_live;
mod diffs;
mod drive;
mod editor;
mod find;
mod form;
mod go_upsell;
mod home_footer;
mod hover_pointer;
mod integrations;
mod mcp;
mod media;
mod messages;
mod models;
mod navigate;
mod perf;
mod permission;
mod plugin_behave;
mod plugin_builtins;
mod plugin_canvas;
mod plugin_claim;
#[cfg(feature = "ts")]
mod plugin_compat;
#[cfg(feature = "ts")]
mod plugin_fences;
mod plugin_fetch;
mod plugin_field_echo;
mod plugin_flood;
pub mod plugin_input;
mod plugin_limits;
mod plugin_machines;
mod plugin_mail;
mod plugin_manager;
#[cfg(feature = "ts")]
mod plugin_npm;
#[cfg(feature = "ts")]
mod plugin_ownership;
mod plugin_p0a;
mod plugin_pending_focus;
#[cfg(feature = "ts")]
mod plugin_pipe;
mod plugin_reads;
mod plugin_reconcile;
mod plugin_routing;
#[cfg(script)]
mod plugin_script;
mod plugin_surface;
mod plugin_timers;
#[cfg(script)]
mod plugin_twins;
mod plugins;
// ConPTY may not pass the reports on.
#[cfg(unix)]
mod program_resume;
mod prompt;
mod prompt_footer;
mod pump;
mod queue;
mod quiet;
mod reconnect;
mod resize;
mod review_ms1;
mod review_ms34;
mod root;
mod session_links;
mod session_view;
mod sessions;
mod settings;
mod shared_state;
mod shell;
mod sidebar;
mod system;
mod system_commands;
mod tabs;
mod terminal;
mod tools;
mod transcript;
mod tui_drop;
mod user_keys;
mod worktrees;
