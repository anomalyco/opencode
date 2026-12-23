# OT2278: a scroll before a frame stops at the start

TypeScript: the TUI uses `@opentui/core` 0.9.18, whose scroll box adds up `scrollBy` moves made before a frame and
clamps the sum once the frame lays out (anomalyco/opentui#1975). `DialogSelect` centers the selection on every key, so
five `down` presses before a frame scroll by -2, -1, 0, +1 and +2. The sum is 0, and the list does not scroll.

Rust: the client pins OpenTUI 0.9.18, which includes anomalyco/opentui#2278. Each `scroll_by` stops at the start at
once, so the moves past the start do not add up. The same five presses scroll the list by 2 rows, as five presses with
a frame after each do. `U.3/select-scroll-5` matches `U.3/select-scroll-5-frames` instead.

Reason: the OpenTUI fix landed in its Rust scroll box only. The difference goes away when `@opentui/core` fixes
anomalyco/opentui#1975.
