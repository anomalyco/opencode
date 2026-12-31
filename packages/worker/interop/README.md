# Live Interop Test

`machine-worker.test.ts` proves the compiled `opencode-worker` binary against OpenCode's real TypeScript home (`Machines`, `Link`, `Frames`, and the WebSocket endpoint) over loopback WebSockets and over Iroh in an isolated temporary directory.

## How to run

1. Build the worker binary in this repo:

   ```sh
   cargo build --release --locked
   ```

2. Copy `interop/machine-worker.test.ts` into `packages/server/test/` of an OpenCode checkout whose home accepts Iroh and speaks protocol 3, and run it from `packages/server`:

   ```sh
   cp /path/to/opencode-worker/interop/machine-worker.test.ts packages/server/test/machine-worker.test.ts
   cd packages/server
   OPENCODE_WORKER_BIN=/path/to/opencode-worker/target/release/opencode-worker bun test test/machine-worker.test.ts
   ```

3. Remove the temporary copy from `packages/server/test/machine-worker.test.ts` when finished (do not commit it to OpenCode).

## What it verifies

The first test keeps only WebSocket addresses in its join string, so its socket-cut checks always exercise WebSockets; the last test uses only Iroh. Iroh uses n0's relays and address lookup, so these runs need the internet.

1. `opencode-worker join` pairs in the foreground, hands off to a detached background worker, and exits 0 while the machine stays online.
2. `opencode-worker status` reports running, the machine name, connected state, and log path.
3. A second `opencode-worker start` is a no-op with the same PID and does not disturb the running worker.
4. Running a command after `join` has exited merges stdout/stderr, applies `env`, and returns the exit code.
5. Writing and reading a file through `Machines` round-trips metadata and bytes.
6. Terminating the WebSocket connection (not the worker) leaves a running command alive; output written before, during, and after the drop arrives in order with no gaps or duplicates once the worker reconnects.
7. `opencode-worker stop` reports the running process, stops the background worker, takes the machine offline, and `status` reports stopped.
8. `opencode-worker start` reconnects without a secret and the home reports the earlier process as `Machine.ProcessLost` with `restarted: true`.
9. `kill("SIGTERM")` terminates a running command and reports `KilledBySignal("SIGTERM")`.
10. Removing the machine on the home causes the background worker to stop on its refused reconnect handshake; `status` says the home refused it, and a foreground `run` exits 0 on the refusal so a login service does not restart it.
11. A join string whose first address never answers (`192.0.2.1`, reserved for documentation) still joins and connects within a few seconds, exiting 0.
12. With `OPENCODE_WORKER_ONLY_IROH=1`, the worker pairs over Iroh alone, runs a command, writes and reads a 1 MB file, and is back online over Iroh after the home restarts on the same directory (same key and database, new process and ports).
13. Two workers joined to the same home get a peer link over Iroh: the home copies a 1 MB file from one to the other and forwards a port on one to a TCP echo server on the other.

The WebSocket test also writes two chunks to `cat`, closes stdin, checks exit 0, and checks separate stdout/stderr from `sh`.
