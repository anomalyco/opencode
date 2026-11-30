# RM: when video tiles are measured for their poster players

TypeScript (`packages/tui/src/context/media.tsx`): the tiles that keep a poster player are measured again the frame after
a scroll box around one scrolls or resizes, the terminal resizes, the viewer opens or closes, or tiles come and go.
After any frame in which the root's layout changed (`LayoutEvents.LAYOUT_CHANGED`), it also compares each tile with
where it was at the last placement, and measures again when one moved, hid or showed without any of those events: an
ancestor hidden or shown, or a tile moving in a scroll box whose content kept its size, as one shorter than the box
does. A tile counts only the share of it inside the screen and the viewport of each scroll box around it.

Rust (`crates/tui/src/media/mod.rs`): the same ranking (four players, the most visible first, one new player a frame,
up to four more kept for a two-second grace, none under the viewer), measured before the frame after the transcript
scrolls, a tile resizes, the terminal resizes, the viewer opens or closes, or tiles come and go. A tile that only
moves or hides without one of those events keeps its player, or stays without one, until the next of them. A tile
counts only the share inside the screen and the transcript's scroll box, whose whole box stands in for its viewport.

Reason: OpenTUI's Rust crate keeps the scene's layout-changed notice to itself (`HostRequest::LayoutChanged` in
`app/mod.rs` does nothing a widget can hear), and a per-frame check through `App::animate` would keep the app painting
every frame. It needs `App::on_layout_changed`, or a widget event for a change of its screen position, in
`anomalyco/opentui`. Collapsing a group in this client unmounts its rows, which drops their tiles and measures again.
