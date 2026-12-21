//! The store's integration tests, one module per area, linked into one binary. Select an area with
//! `cargo test -p opencode-store --test all <module>::`.

mod common;

mod asks;
mod compaction;
mod data;
mod eviction;
mod fold_oracle;
mod history;
mod inbox_race;
mod jobs;
mod live;
mod live_rest;
mod location;
mod model;
mod pending_status;
mod reconnect;
mod refresh;
mod replay;
mod review_fixes;
mod target_oracle;
