# O93: what waits for an answer is read by location

**TypeScript.** The session view reads `GET /api/session/:id/permission` and `GET /api/session/:id/form` for the session
and every descendant it knows (`packages/tui/src/routes/session/index.tsx`), again after each reconnect, and the tabs do
for each tab. A parent with 700 finished subagents costs 1,400 requests. The view knows a descendant from the list of
direct children and from `session.created`, so a request of a deeper subagent that started before the client does not show.

**Rust.** The server holds permission requests and forms in memory by location, so the store reads
`GET /api/permission/request` and `GET /api/form` once per location of the family and keeps the answers by location
(`store/src/asks.rs`). Events keep them current. The reads run again after a reconnect, and once after the first
connection, for what was asked between a read and the first event stream.

- A request whose session or an ancestor is not loaded reads that session's info, one ancestor at a time, until it joins
  its family.
- TS finds out about a child deleted while the connection was down when its permission read fails. Rust reads the info of
  a known child that the list of children lacks.

**Reason.** The number of requests follows the locations, not the subagents, and no waiting request is missed.
Property test: `store/tests/all/asks.rs`.
