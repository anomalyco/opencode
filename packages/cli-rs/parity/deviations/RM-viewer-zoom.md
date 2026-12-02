# RM: the media viewer does not use the Kitty file transport

TypeScript (`packages/tui/src/context/media.tsx`, `component/media/viewer.tsx`): while rich media is on, Kitty frames
pass through temporary files (`renderer.kittyImageTransport = "file"`), and the transport asked for before comes back
when it turns off. The details name the transport's state: `kitty · file`, `probing` or `raw`, read again every
second while they show.

Rust (`crates/tui/src/media/viewer.rs`): Kitty frames go inline, as OpenTUI sends them by default, and the details'
protocol row names only the protocol, `kitty`.

Reason: not ported yet; OpenTUI 0.9.12 has the API (`App::set_kitty_image_transport`,
`App::kitty_image_transport_status`).
