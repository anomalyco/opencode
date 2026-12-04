# E12: vertical tabs stay vertical at every width

**TypeScript.** `tabs.layout: "vertical"` shows the rail only while `sessionTabsFitVertically`
(`packages/tui/src/ui/layout.ts:11-13`, `packages/tui/src/app.tsx:633-634`) leaves the session 64 columns
(`SESSION_CONTENT_PREFERRED_WIDTH`) beside the rail's width; otherwise it shows the horizontal strip (#49440, test
"vertical session tabs switch to horizontal below readable content width"). The width is clamped by
`clampSessionTabsWidth` (`packages/tui/src/ui/layout.ts:15-20`), which leaves the session only 44 columns, so:

- a drag of the handle into the 20 columns between the two turns the rail into the strip, which has no handle, and the
  rail cannot be dragged back until the terminal is made wider;
- a stored width that no longer fits (a smaller terminal, another client), the double-click reset to 42 in a terminal
  of 105 columns or fewer, and a terminal narrower than 69 columns all show the strip;
- a click on the handle without a drag stores the width shown, so a width clamped to a small terminal replaces the
  stored one (`packages/tui/src/ui/pane-resize.ts:33`).

**Rust.** Only the setting picks the orientation (`crates/tui/src/frame/mod.rs:233`). The rail shows at the stored
width clamped by `layout::clamp_tabs_width` (`crates/tui/src/frame/layout.rs:14`): up to 72 columns and as wide as
leaves the session 64, but never narrower than the 5-column compact rail, which stays even when the session gets fewer
than 64 columns. A drag stops at that width. The stored width is a preference: showing it clamped does not overwrite
it, a click without a drag stores nothing, and the double-click reset stores 42 (`crates/tui/src/frame/resize.rs`,
`commit`, `down`, `finish`), so a wider terminal brings it back.

**Reason.** Simon's call: a width never turns vertical tabs into horizontal ones, because that left the rail stuck
as the strip with no way to drag it back. The TypeScript client keeps its switch for now. No parity scenario relies
on it: the E.12 scenarios run at 120 columns with rails of 42 columns or fewer.