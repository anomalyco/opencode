# S03: the Rust client replaces only a running service older than its server binary

**TypeScript.** `Service.ensure` (`packages/client/src/effect/service.ts:45-127`) replaces a
service whose version does not match (`decide` returns `replace`, then `stop` with a PTY handoff),
and stops a registered service that times out nine probes in a row (with a longer final 3-second probe) before it starts another. The TUI
and `mini` ask for a match (`mismatch: "replace"`, `commands/handlers/default.ts:35-52`); the other
commands use any version.

**Rust.** The TUI and `mini` restart a service that is older than the resolved TS binary
(`connect::Options::replace`, `docs/architecture.md`), with TS's message (`Restarting background server
(version mismatch)...` in the TUI, nothing in `mini`) and failure (the start's error). The differences:

- Only a service in the client's own channel's registration is restarted, as TS reads only that one;
  one discovery found in another channel's is used as before.
- TS compares the service with itself. The Rust client compares it with the binary it would start (`OPENCODE_TS_BIN`,
  the bundled `opencode`, or the one on `PATH`), as Desktop does with its bundled CLI: a release ships a published
  `opencode` under that server's version, which is not the client's.
- TS, like Desktop, replaces a service of any other version. The Rust client uses a newer one, and one whose order is
  unknown (`local`, other `0.0.0-*` builds, or a `0.0.0-dev-*` build compared with a release or another channel):
  replacing it would put an older server on a database it may not know. Two `0.0.0-dev-<n>` (or
  `0.0.0-dev-<n>.<m>`) builds are ordered numerically by run and attempt, so a newer dev build replaces an older one
  without downgrading. A service
  that reports no version is left running too, as is any service when the binary's version cannot be read in time,
  because the client cannot tell that the service is older.
- A `local` build (no `OPENCODE_VERSION`) restarts only in channel `local`. TS's `local` build registers in
  `service-local.json` and never sees the shared service; this client defaults to channel `latest` and shares
  `service.json`, where no TS binary reports `local`, so it uses that service of any version and logs the mismatch.
- An older service that is still starting is waited for, then restarted; TS replaces it at once.
- An open window of an older client can start its own service again first. Both clients replace that one too, but this one
  takes it after five.

Every other command uses a service of any version (`ensure` gets no version requirement). A service
that keeps timing out is left running, and `ensure` fails with "Background service at <url> (pid
<pid>) is not responding. Stop it with `opencode service stop`, or pass --server." Only an unresponsive
contender this `ensure` call started itself, or a registration whose pid no longer runs, is stopped and
replaced, as TS does.

**Reason.** User decisions Q2 ("this is a client we build and ship, not a server") and Q3 ("it
should work with the running server"), and the run notes of F.9: the client never replaces or stops
a service it did not start. An older service is the exception: an upgrade left it running, or the user's own
`opencode` is behind the one this client was tested with, and TS's client and Desktop restart it too.
