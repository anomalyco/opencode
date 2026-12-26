# S03: `ensure` removes a stale registration before it starts a service

**TypeScript.** `Service.ensure` (`packages/client/src/effect/service.ts`, `packages/client/src/promise/service.ts`)
skips the spawn delay for a registration whose pid no longer runs (`registrationAlive` in
`packages/client/src/service-probe.ts`), and starts a service at once. The stale file stays until the new service
writes its own registration over it.

**Rust.** `ensure` skips the spawn delay for the same registration too, but first removes the stale file with
`stop::terminate`, as it already does for a registration whose pid is gone after three timed-out probes (S03). If the
start then fails, no stale file is left behind.

**Reason.** The Rust client already removes a dead pid's registration when it finds one (S03, O89); doing it before
the start keeps that rule instead of leaving the file of a process that is gone.
