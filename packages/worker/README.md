# opencode-worker

Pure-Blood worker for [OpenCode](https://github.com/anomalyco/opencode) Devices, built directly on
[`anomalyco/blood-p2p`](https://github.com/anomalyco/blood-p2p) (`p2p_pair`, `p2p_conn`, `p2p_stun`,
`p2p_ice`, `crypto.awslc`). Zero Rust, zero C FFI — compiles to a single ~3.6 MB native binary.

## Install & pair

Run `opencode pair` on your OpenCode server, then pass the link or 22-character pairing token to `opencode-worker join`:

```sh
opencode-worker join https://opencode.ai/pair#ABEiM0RVZneImaq7zN3u_w
# or just the pairing token (case-sensitive):
opencode-worker join ABEiM0RVZneImaq7zN3u_w
# or interactively (reads from stdin):
opencode-worker join
```

`join` installs the background login service by default (`systemd --user` on Linux, `launchd`
LaunchAgent on macOS); pass `--no-install` to pair without installing a service.

## Commands

```sh
opencode-worker join [<link>|<token>] [--install|--no-install] [--name <name>] [--relay <url>]
opencode-worker pubkey [--json]
opencode-worker add-server --pub <64-hex> --relay <url> --name <name> [--device-id <id>] [--reload|--no-reload]
opencode-worker remove-server (--pub <64-hex> | --name <name>) [--reload|--no-reload]
opencode-worker run|serve [--no-udp] [--stun <host:port>]
opencode-worker start [--no-udp] [--stun <host:port>]
opencode-worker stop
opencode-worker status
opencode-worker install
opencode-worker uninstall
opencode-worker stdio
opencode-worker version [--json]
```

## Build & test (Blood `v0.0.28`)

```sh
export PATH="$(bash scripts/install-toolchain.sh):$PATH"
blood check --all-errors
blood lint
blood test
blood build worker_app.main --release -o ./opencode-worker
```

Live cross-language E2E against Bun `@anomaly/p2p`:

```sh
BLOOD_P2P_LIB=../blood-p2p/.build/libblood_p2p.so \
OPENCODE_WORKER_BIN=./opencode-worker \
bun interop/blood-p2p-worker.test.ts
```