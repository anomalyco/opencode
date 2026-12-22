# V18: forms can't be hidden

TypeScript: `form.minimize` (`ctrl+f`) collapses a pending form to one row so the conversation above it can be read,
and shows it again with its answers kept (`packages/tui/src/routes/session/form.tsx`). While it is hidden, the dismiss
keys show it instead of cancelling it.

Rust: the keybind name and default are generated, so `cli.json` accepts them, but `FormPrompt`
(`crates/tui/src/routes/session/form.rs`) registers no such command. A form always shows in full.

Reason: not ported yet. This difference goes away once `FormPrompt` has the same command.
