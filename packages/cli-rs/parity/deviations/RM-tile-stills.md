# RM: a video tile shows a still, not a paused player

TypeScript (`packages/tui/src/context/media.tsx`, `component/media/tile.tsx`): each of the four video tiles that show the
most of themselves keeps a paused player on its poster frame, and up to four more keep theirs for 2 s after they drop out
of those. A player opens on the UI thread, one per frame. A tile reads its whole file to play it, also from a remote
server.

Rust (`crates/tui/src/media/stills.rs`): a tile near the screen shows a still of its poster frame. One still is read at
a time, off the UI thread, on one CPU, once scrolling has stopped for 150 ms or the tile has been near the screen for 1 s;
its decoder closes as soon as the frame is out. Stills are kept at about the size they are drawn at, in a cache of 16 MiB
beyond those on or near the screen, and are read again when the tile is larger than the still or the file changed. Only
the tile the pointer rests on has a player, and it closes when the pointer leaves, the tile leaves the screen or the
viewer opens. A file from a remote server is streamed to the media files, not held in memory, and a tile reads at most
8 MiB of it; a larger one shows its name until the viewer opens it.

Reason: a paused player holds a decoder of up to eight threads with its reference frames for one frame. Eight of them were
456 MB of a 1.5 GB peak in a measured session.