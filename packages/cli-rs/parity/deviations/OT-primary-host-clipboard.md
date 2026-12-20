# OT-primary-host-clipboard: primary selection writes use OSC 52 only

TypeScript: in `primary` and `both` modes (`terminal.copy`), `clipboard.ts` calls
`clipboard.writeText(payload, { destination: "all-available", selection: "primary" })`. On local Linux sessions that
writes the host primary selection (X11/Wayland) in addition to sending OSC 52 `p` through the terminal.

Rust: `put_primary` (`crates/tui/src/features/selection.rs`) writes the primary selection only through the terminal via
`app.session().set_clipboard(ClipboardSelection::Primary, ...)` (OSC 52 `p`), and returns `false` on headless apps
(`HeadlessWrite` carries only `Clipboard`). Local terminals that implement OSC 52 `p` (such as Ghostty, kitty, foot,
and xterm) and SSH sessions work as expected, while local Linux terminals without OSC 52 `p` do not receive the primary
selection.

Reason: `opentui` `0.9.18`'s `App` keeps its host `ClipboardService` private and exposes `copy_to_clipboard` only for
`ClipboardSelection::Clipboard`, with no `Primary` write method. This difference goes away once `opentui::App` exposes
host-clipboard writes (and headless writes) for `ClipboardSelection::Primary`.
