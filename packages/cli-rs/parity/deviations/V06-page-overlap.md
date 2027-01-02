# V06 transcript page overlap

The TypeScript TUI reads `scroll.page_overlap` from `cli.json`. Page Up and Page Down
keep that many transcript rows visible and always move at least one row when space permits.

The Rust TUI ignores this setting and moves by the full viewport height in
`crates/tui/src/routes/session/scroll.rs`. Both clients agree when the setting is
omitted or zero. Half-page and line commands are unchanged.
