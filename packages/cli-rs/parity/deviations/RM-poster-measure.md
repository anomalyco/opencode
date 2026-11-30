# RM: when video tiles are measured for their poster players

TypeScript (`packages/tui/src/context/media.tsx`): the tiles that keep a poster player are measured again the frame after
a scroll box around one scrolls or resizes, the terminal resizes, or tiles come and go, and every frame checks whether
a hidden ancestor hid or showed a tile with a player. A tile counts only the share of it inside the screen and the
viewport of each scroll box around it.

Rust (`crates/tui/src/media/mod.rs`): the same ranking (four players, the most visible first, one new player a frame,
a two-second grace for tiles that drop out, none under the viewer), measured before the frame after the transcript
scrolls, a tile resizes, the terminal resizes, the viewer opens or closes, or tiles come and go. A tile counts only
the share inside the screen and the transcript's scroll box, whose whole box is its viewport. Hiding an ancestor without
moving anything, such as collapsing a group, is not noticed until one of those happens.

Reason: OpenTUI's Rust crate has no per-frame hook a widget can register outside an animation, which would keep the app
painting every frame, and no event for a change of an ancestor's visibility. Collapsing a group in this client unmounts
its rows, which drops their tiles and measures again.
