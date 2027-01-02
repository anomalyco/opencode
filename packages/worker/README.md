# opencode-link

Pure-Blood OpenCode Link daemon for [OpenCode](https://github.com/anomalyco/opencode), built directly on
[`anomalyco/blood-p2p`](https://github.com/anomalyco/blood-p2p) (`p2p_pair`, `p2p_conn`, `p2p_stun`,
`p2p_ice`, `crypto.awslc`). Zero Rust, zero C FFI — compiles to a single ~3.6 MB native binary.

## Install & pair

Run `opencode link` on your OpenCode server, then install and join with the 22-character pairing code:

Linux (x64, arm64) and macOS (arm64, x64):

```sh
curl -fsSL https://opencode.ai/link/install | sh -s -- ABEiM0RVZneImaq7zN3u_w
```

Windows (x64 only; Windows ARM64 is not yet supported):

```powershell
& ([scriptblock]::Create((irm https://opencode.ai/link/install.ps1))) ABEiM0RVZneImaq7zN3u_w
```

Or if `opencode-link` is already installed:

```sh
# pass the 22-character pairing code (case-sensitive):
opencode-link join ABEiM0RVZneImaq7zN3u_w
# or interactively (reads from stdin):
opencode-link join
```

`join` installs the background login service by default (`systemd --user` on Linux, `launchd`
LaunchAgent on macOS, and a per-user `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` entry on
Windows with no admin prompt, storing state in `%LOCALAPPDATA%\opencode-link`); pass `--no-install`
to pair without installing a service.

If you are upgrading from an earlier dev build of `opencode-worker`, run `opencode-worker uninstall`
before installing `opencode-link` and pair again, since the service name and state directory changed.

## Trust model

Every paired server runs commands and filesystem operations under the `opencode-link` daemon's OS
user with full account-level access. Multiple paired servers are not isolated from each other.

## Commands

```sh
opencode-link join [<code>] [--install|--no-install] [--name <name>] [--relay <url>]
opencode-link pubkey [--json]
opencode-link add-server --pub <64-hex> --relay <url> --name <name> [--device-id <id>] [--reload|--no-reload]
opencode-link remove-server (--pub <64-hex> | --name <name>) [--reload|--no-reload]
opencode-link run|serve [--no-udp] [--stun <host:port>]
opencode-link start [--no-udp] [--stun <host:port>]
opencode-link stop
opencode-link status
opencode-link install
opencode-link uninstall
opencode-link version [--json]
```

## Build & test (Blood `v0.0.28`)

```sh
export PATH="$(bash scripts/install-toolchain.sh):$PATH"
blood check --all-errors
blood lint
blood test
blood build worker_app.main --release -o ./opencode-link
```

On Windows x64 (requires LLVM `clang.exe` 16+):

```powershell
$env:PATH = "$(& .\scripts\install-toolchain.ps1);$env:PATH"
blood check --all-errors
blood lint
blood test
blood build worker_app.main --release -o .\opencode-link.exe
```

Live cross-language E2E against Bun `@anomaly/p2p`:

```sh
BLOOD_P2P_LIB=../blood-p2p/.build/libblood_p2p.so \
OPENCODE_LINK_BIN=./opencode-link \
bun interop/blood-p2p-worker.test.ts
```
