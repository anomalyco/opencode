# E08: an open group's header sticks to the transcript's first line

TypeScript (`routes/session/group-view.tsx`): an open group's header is an ordinary row and scrolls away with the
transcript. Once the reader scrolls into a long open group, nothing on screen closes it; they scroll back up to the
header first. (A click on a Low summary keeps it on its line in both clients.)

Rust (`Stuck` in `crates/tui/src/routes/session/grouping.rs`, `update_stuck` and `unstick` in
`crates/tui/src/routes/session/messages/list.rs`):

- While an open group's header is above the view and its body reaches into it, a one-line copy of the header covers
  the transcript's first line: the same icon, label and spinner, kept in step while the group streams. With nested
  open groups it copies the outermost. It reads as pinned, not as a row: it spans the transcript's width on
  `background.raised.high`, the surface of what sits above the page (toasts, dialogs, the floating overlay), a step
  above the `raised.base` of the tool blocks it covers, with a rule in `border.base` from the label to the right edge.
  On hover the whole line goes to `raised.max` and the label to `text.base`. Where a theme leaves that surface
  transparent, it takes the terminal's own background, so the row beneath never shows through.
- A click on it closes the group and scrolls so the real header is on that line. Where the rows below cannot fill the
  view, the view clamps to the bottom and the header lands lower.
- Scrolling never opens or closes a group. The wheel over the line scrolls the transcript. Hover over it highlights
  the copy as hover highlights the header. A drag from the rows up onto it selects the rows beneath, as if the line
  were not there; a drag that starts on it selects its label.
- "Collapse group" (`session.group.collapse`, in `crates/tui/src/routes/session/scroll.rs`) does what the click does,
  from the command palette. It is listed only while the line shows and has no key, since key names come from
  `packages/tui/src/config/keybind.ts`.
- An open compaction (`experimental.compaction_fold`) sticks and closes the same way. Its copy has the rule on both
  sides, as its line does.

Reason: to close a long group from inside it, which TypeScript cannot do. The web app pins an open group's trigger
under the timeline header the same way (`packages/session-ui/src/components/message-part.css`,
`timeline-next/tools/context-group.tsx`).

`E.6a/reasoning-open` names this file: opening the reasoning pushes the Low summary above the view, and its copy
covers the first line.
