# S03: `ensure` removes a stale registration before it starts a service

**TypeScript.** `Service.ensure` skips the spawn delay for a registration whose PID no longer runs (`registrationAlive` in `packages/client/src/service-probe.ts`) and starts a service at once. The stale file stays until the replacement writes its own registration over it.

**Rust.** `ensure` skips the spawn delay for the same registration and removes the stale file with `stop::terminate` before spawning. If the start then fails, no stale file is left behind.

**Reason.** The Rust client already removes a dead PID's registration when it finds one. Doing it before startup keeps that rule instead of leaving a stale file while retrying.
