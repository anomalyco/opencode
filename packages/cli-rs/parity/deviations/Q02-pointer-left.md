# Q02: nothing stays hovered under a pointer that left

**TypeScript.** Hover follows the mouse reports alone. No terminal in use reports that the pointer left its window, so
what it was last over stays hovered: a pane's bar (`packages/tui/src/ui/pane-resize.ts`), a tab, a tooltip, a row.

**Rust.** The pointer counts as gone, and every hover ends, until its next report (`crates/tui/src/frame/pointer.rs`):

- when the terminal loses or gains the focus, and after each report while it has none. Ghostty and kitty report moves
  over a window without focus, but not that they end;
- after 1 s without a report on a pane's bar, and after 5 s on the bottom two rows (the session footer has a blank row under it), whose context tooltip takes time to
  read. The window may keep the focus while the pointer is on the desktop or over another window.

Clicks do not depend on hover, so one on a bar that just hid still works. A drag goes on without focus and outside the
window: Ghostty keeps reporting it, kitty reports its release when the focus goes, and both report a release outside.

**Measured** in Ghostty (2026-11-16) and kitty 0.49.2, with mouse modes 1003 and 1006. Both send nothing when the pointer
leaves. kitty reports it in mode 1016 only (SGR pixels, button bits 288); Ghostty does not. The bars stay two columns wide:
in Ghostty a pointer that stops at the edge, however fast, is reported in the outermost column, and one that was last
seen further in has left.

**Reason.** Simon's call: a bar that stays after the mouse left the window looks stuck.