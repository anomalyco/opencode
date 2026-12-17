# W01: compact rail tooltip floats above the main column

**TypeScript.** `VerticalSessionTabs` (`packages/tui/src/component/session-tabs.tsx:1228-1268`) renders the compact
rail tooltip with `zIndex={2000}` as a child of the rail `<box>`, which sits before the main column in
`packages/tui/src/app.tsx:1477-1479` with no `zIndex` of its own. Because OpenTUI orders `zIndex` among siblings inside
each parent, the main column (transcript and prompt) paints over the tooltip wherever it has opaque content, leaving
only empty margin cells and blank rows showing through.

**Rust.** `Frame` (`crates/tui/src/frame/mod.rs`) mounts the tooltip as a sibling after the main column with
`z_index(2000)`, so it floats above the screen (transcript, prompt, and resize handle) and beneath toasts, plugin
overlays, and dialogs. In `E.12/tab-tooltip`, `top` matches TypeScript on every cell, and `bottom` differs only in the
135 cells where TypeScript's prompt box and footer overwrite rows 12–14 of the clamped tooltip.

**Reason.** The TypeScript tooltip's `zIndex={2000}` is meant to place it above the screen; trapping it inside the
rail's stacking context makes it unreadable whenever transcript or prompt cells sit beside the rail.
