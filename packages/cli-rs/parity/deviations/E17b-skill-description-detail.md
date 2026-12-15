# E17b: clipped skill description detail in Skills dialog

## TypeScript

`DialogSkill` (`packages/tui/src/component/dialog-skill.tsx`) passes `clippedDescriptionDetail` to `DialogSelect`
(`packages/tui/src/ui/dialog-select.tsx`), which shows a selected row's description in the detail area when it overflows
the row width, clamped to the remaining dialog height, and omits it on tiny terminals or when every row fits.

## Rust

`dialogs/skill.rs` (`packages/cli-rs/crates/tui/src/dialogs/skill.rs`) populates only `option.description` and leaves
`option.detail` unset.

## Reason

Added in the TypeScript TUI for #55352 without changing the `E.17b/skills` parity fixtures (whose short descriptions fit
at 100x30). Port the matching clipped-description detail behavior to `dialogs/skill.rs` in a follow-up native client
change.
