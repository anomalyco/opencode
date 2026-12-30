# O90: the interrupt take-back spares a prompt queued meanwhile

**TypeScript.** A double Escape on a prompt the model has not answered interrupts the session, waits for it to settle,
and stages and commits a revert to the prompt (`interrupt` in `packages/tui/src/component/prompt/index.tsx`). The
interrupt resumes the queue, and the commit deletes every inbox row enqueued at or after the boundary, so a prompt
admitted while the interrupt settled is deleted without a trace.

**Rust.** The take-back gives up when the store's inbox holds anything once the session settles, and again when the
server's (`session.inbox.list`) does after the stage; it then clears the staged revert, and the prompt stays sent
(`commit_take_back` in `prompt/editor.rs`). The take-back only starts with an empty composer and an empty inbox,
so anything there came since.

**Reach.** A prompt admitted, by this client or another, between the second Escape and the commit. One round trip
remains open between the server's inbox read and the commit; a guard in the server's commit would close it for both
clients.

**Reason.** Defects the TS client shares are fixed in Rust and recorded as deviations.
