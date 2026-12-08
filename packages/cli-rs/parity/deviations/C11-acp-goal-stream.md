# C11: a malformed goal event drops one update, not the goal stream

**TypeScript.** The ACP adapter subscribes to the Goal RPC's `changed` event on its own stream
(`packages/cli/src/acp/sessions.ts`, #68394). Each event is decoded against the Goal schema. An event that does not
decode fails that stream: the adapter logs "ACP goal event stream failed" and sends no goal update for any session
until the agent restarts. Renames and model and agent selections keep arriving on their own stream.

**Rust.** `opencode-native acp` reads goal changes from the one event stream it also uses for renames, selections
and shutdowns (`Sessions::follow` in `crates/acp/src/sessions.rs`). An `rpc.opencode.goal.changed` event with no
string `sessionID`, or with a goal that is neither an object nor `null`, is dropped (`goal_update`), and the stream
goes on. Later goal changes still reach the client. A well-formed event sends the same `session_info_update` as TS.

**Reason.** One stream serves every session event in the Rust adapter, so ending it on one bad event would also stop
renames and selections. The server sends only events that decode, so a malformed one comes from a broken or newer
server, and losing one update is better than losing them all. `sessions::tests::goal_changes_become_session_info_metadata`
pins which events are dropped.