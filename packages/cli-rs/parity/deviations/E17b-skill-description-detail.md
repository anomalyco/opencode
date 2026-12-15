# E17b: clipped skill description detail in Skills dialog

## TypeScript

`DialogSkill` (`packages/tui/src/component/dialog-skill.tsx`) sets `option.detail` to the normalized description when a
skill's description overflows its row width, clamped to the remaining vertical rows below the list, and omits it on tiny
terminals or when the description fits on the row.

## Rust

`dialogs/skill.rs` (`packages/cli-rs/crates/tui/src/dialogs/skill.rs`) populates only `option.description` and leaves
`option.detail` unset.

## Reason

Added in the TypeScript TUI for #55352 without changing the `E.17b/skills` parity fixtures (whose short descriptions fit
at 100x30). Port the matching `option.detail` logic to `dialogs/skill.rs` in a follow-up native client change.
