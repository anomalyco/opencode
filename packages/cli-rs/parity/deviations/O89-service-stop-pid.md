# O89: `service stop` checks the registered process before signalling it

**TypeScript.** `Service.stop` reads the registration and `terminate` sends SIGTERM, then SIGKILL, to its `pid`
after only comparing the file with a second read of the same file (`packages/client/src/effect/service.ts:129-197`).
A registration left behind by a crash or reboot names a pid that another process may own now, and `service stop`,
`restart`, or a config edit that stops the service signals that process.

**Rust.** `stop::stop` signals a live registered pid only when it is the registered process. On Linux a process
that started no later than the registration file was last written (one second of slack for `/proc` clock ticks)
passes without a request; that start time comes from the wall clock, so a clock stepped forward after the service
started can put it after the file's. Otherwise, as on other platforms or when `/proc` cannot be read, the URL must
answer `/api/info` with the registered pid, or accept the connection and not answer in time (a hung service). A
process that fails both fails the command with "Process N is not the OpenCode server registered in FILE, so it was
not stopped. Remove that file if the server is gone." and leaves the file. A dead pid is handled as before: the stale
file is removed. `ensure` still stops only a process it started itself, which it holds a handle to.

**Reason.** Defects the TS client shares are fixed in Rust and recorded as deviations.
