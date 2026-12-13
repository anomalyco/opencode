# OT2259: the end of a video after a seek

TypeScript: the TUI uses `@opentui/core` 0.9.13 from npm. Seeking a playing video to its end stops it without an end
event, so the player's button keeps showing `⏸`. A video whose paints come more than two frames apart can freeze on its
first frame.

Rust: the client pins OpenTUI 0.9.15, which includes anomalyco/opentui#2259 and #2260. The seek reports the end, so the
button shows `▶`, and a video keeps playing when paints are slow.

Reason: the OpenTUI fixes landed after the npm release that TS uses. The difference goes away when TS moves to
`@opentui/core` 0.9.15.
