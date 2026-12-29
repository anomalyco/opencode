# W7: the Windows background service owns a hidden console

**TypeScript.** `spawnServiceContender` (`packages/client/src/service-contender.ts:29-34`) spawns `opencode serve --service`
with `detached: true` and `windowsHide: true`. On Windows, libuv maps `detached: true` to `DETACHED_PROCESS`, leaving
the service with no attached console; dropping `detached` is not an option there because libuv places non-detached
children in its kill-on-close job object, terminating the service when the CLI exits.

**Rust.** `build_command` (`crates/service/src/spawn.rs`) spawns the service with
`CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW` and omits `DETACHED_PROCESS`, matching Desktop's sidecar trampoline
(`packages/desktop/apps/desktop/src/workspace/servers/sidecar/trampoline.rs:73`).

**Reason.** `std::process::Command` does not attach children to a kill-on-close job object, so the service still
outlives the CLI and closing the parent terminal does not end it. Owning a private windowless console lets unhidden
in-process children (such as third-party plugins or SDK helpers missing `windowsHide: true`) inherit it instead of
flashing a visible console window, and preserves `AttachConsole` + `CTRL_BREAK_EVENT` graceful shutdown (see #52266).
