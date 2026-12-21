//! The UI kit's integration tests, one module per area, linked into one binary so a suite run links the static
//! OpenTUI and tree-sitter set once. Select an area with `cargo test -p opencode-tui-ui --test all <module>::`.

mod activity;
mod content;
mod dialogs;
mod grammars;
mod motion_frames;
mod motion_oracle;
mod permission_shell;
mod theme_oracle;
mod tool_info_oracle;
