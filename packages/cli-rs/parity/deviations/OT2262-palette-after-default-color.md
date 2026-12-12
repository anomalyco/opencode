# OT2262: no palette from a terminal that reports no default color

TypeScript: `renderer.getPalette` asks for the palette (OSC 4) whether or not the terminal reports its default colors
(OSC 10 and 11). A terminal that answers only OSC 4 still gives the `system` theme its colors: the background from slot
0 and the foreground from slot 7.

Rust: the client pins OpenTUI 0.9.15, which includes anomalyco/opentui#2262. It asks for the default colors first, and
for the palette only once one of them comes back. A terminal that reports neither, such as PuTTY (going by its source),
gives no palette. `system` then has no colors of its own: the TUI keeps the palette it cached earlier, else it shows
`opencode`, and `mini` shows `opencode`. `M.2/system-theme-no-defaults` runs `mini` under such a terminal.

Reason: Windows 10's built-in console is reported to send no default color, to cut a long palette answer short and to
type the rest of it into the app. The rule is OpenTUI's, for every Rust app.
