# C11: standard subagent updates are gated on the client's `subagents` capability

**TypeScript.** The ACP adapter parses only the `opencode/child-session-updates` extension
(`packages/cli/src/acp/capabilities.ts`); the standard `clientCapabilities.subagents` capability of the "Subagent
Sessions" RFD is not read. Child work reaches the client through that extension or through the parent-stream
projection, never as `subagent_update`.

**Rust.** `opencode-native acp` also parses `clientCapabilities.subagents` (`crates/acp/src/capabilities.rs`) and,
when the client advertised it, reports each child session's lifecycle as standard `subagent_update` session updates on
the immediate parent's session: the announce with its title and a running state, then idle with the child's stop
reason (`crates/acp/src/translate.rs`). The `subagent` tool call additionally carries
`_meta.subagent_session_info` (`crates/acp/src/update.rs`) naming the child session, once the tool's metadata knows
it. The extension keeps serving clients that opted in through `_meta`, and the projection is unchanged for everyone
else; a client advertising both capabilities receives both forms.

**Hold.** The delegation tool call stays in progress — the card spins — until the child settles, not when the
delegation returns (`crates/acp/src/translate.rs`). A child with open background work of its own (a grandchild or
a shell) only sleeps between rounds, so the card keeps spinning until the last wake source closes. Each held call
records the session it belongs to, and the completion is routed there, so a nested delegation completes on its own
session rather than the root. A child this connection does not know (resumed after a restart, so its events never
reach the fold) and one that already ended for good during this prompt complete the call at once; a child that
ended in an earlier prompt is held, because it may be resumed and start only after the tool success. A follow-up
call (its input carries `sessionID`) re-prompts the child, so it is held even when the child ended earlier in the
same prompt: that outcome is stale for the restart the call itself causes, whatever order the tool success and
the restart's `execution.started` arrive in. The success is emitted at the call's return, before that restart can
end; a follow-up that joins an already-running child adds no new start and is settled by that run's own end, which
the enqueued prompt keeps waking. An interrupted child sends no report and a cancelled shell notice
never wakes its session, so the waiting ancestors are re-evaluated from that point up and complete their held
calls with each ancestor's own last outcome; a succeeded grandchild's report wakes the child instead, so normal
success cascades on its own.

**Limits.** The re-evaluation triggers on an interrupted execution and a cancelled shell notice only: a failed
grandchild is left to the server's report, and a cancelled subagent report cannot be told apart from a cancelled
user item (the event carries no item metadata), so both can leave a card spinning until the next prompt.

**Reason.** Generic ACP v1 clients understand neither OpenCode extension, so background subagent work is invisible to
them once the parent's turn ends (#67598). The RFD's capability-gated updates are the standard way to announce child
sessions, and the Rust adapter implements them ahead of the TypeScript client, whose clients opt in through `_meta`
today. Zed's card UI anchors the child's card on the delegation tool call's `subagent_session_info` meta
(`acp_thread::SubagentSessionInfo`); without the link the announcements alone render no card there.
