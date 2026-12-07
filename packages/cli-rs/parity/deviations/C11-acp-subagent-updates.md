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

**Reason.** Generic ACP v1 clients understand neither OpenCode extension, so background subagent work is invisible to
them once the parent's turn ends (#67598). The RFD's capability-gated updates are the standard way to announce child
sessions, and the Rust adapter implements them ahead of the TypeScript client, whose clients opt in through `_meta`
today. Zed's card UI anchors the child's card on the delegation tool call's `subagent_session_info` meta
(`acp_thread::SubagentSessionInfo`); without the link the announcements alone render no card there.
