# I72995: the "Always allow" patterns scroll instead of collapsing

## TypeScript

The permission prompt is capped at 15 rows (`maxHeight: 15`, `packages/tui/src/routes/session/permission.tsx`) and the
"Always allow" body is a plain `<box gap={1}>` of text rows. When the patterns do not fit, the rows shrink to nothing
and only the gaps stay: some patterns are missing, and with about ten the body is empty (#63319).

## Rust

The body is a scroll box as tall as its lines, which the cap shrinks when they do not fit, so the patterns scroll.
A short list draws the same cells as TypeScript.

## Reason

The body says which patterns the user is about to allow for good; hiding them is a bug, not a layout to copy.
Test: `always_shows_many_saved_patterns_in_a_short_terminal` in `crates/tui/tests/all/permission.rs`.
