# RM: checking the videos a reply names while disconnected

TypeScript (`packages/tui/src/routes/session/gallery.ts`): a finished reply asks whether each video it names exists
only while the client is connected, and asks again once it reconnects; a check that fails without an answer is retried
after 5 s, doubling up to a minute.

Rust (`crates/tui/src/media/checks.rs`): a reply asks whenever its row renders, connected or not. A check that fails
without an answer, as one sent while disconnected does, is retried on the same schedule, so a file is found within a
minute of the connection coming back rather than at once.

Reason: the transcript's rows do not render again on a reconnect alone, and the retry already covers a check that
failed for want of a connection.
