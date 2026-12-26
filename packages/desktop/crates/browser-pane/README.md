# `browser-pane`

Embeddable Chromium browser pane for Rune applications.

Talks over a local Unix socket to the out-of-process `OpenCode Browser Engine` CEF sidecar (`apps/browser-engine`) and streams accelerated frames and input events into a Rune element. The engine isn't part of the app: the first page fetches it from the build's source and checks it against the build's trust rule before anything of it runs (`source.rs`: `SOURCE` and `TRUST`, set with `OPENCODE_BROWSER_ENGINE_SOURCE` and `OPENCODE_BROWSER_ENGINE_TRUST` when the app is built), unpacking it as it downloads (`download.rs`, `unpack.rs`, `trust.rs`). A newer release installs beside a running engine for its next start.

On Windows a development build reads `http://127.0.0.1:47981/index.json`: build the engine with `pwsh apps/browser-engine/scripts/package-windows.ps1` and serve it with `bun apps/browser-engine/scripts/serve.ts`. A release build never reads it: without a source it says the browser isn't published. `OPENCODE_BROWSER_ENGINE_BIN` or `OPENCODE_BROWSER_ENGINE_APP` runs an engine from anywhere instead, in a debug build only; a release build ignores them, as it ignores `OPENCODE_BROWSER_SOCKET`.

Offline and air-gapped networks: the browser and Office engines can come from files instead of the internet. Only where they come from changes: every archive still has to pass the build's trust rule. On a machine with internet, from the sources of the app you ship:

```sh
node scripts/offline-engines.mjs fetch --target linux-x64 --dest /tmp/engines --channel latest
```

Targets: `linux-x64`, `linux-arm64`, `macos-arm64`, `macos-x64`, `windows-x64`, `windows-arm64`. The channel is the one the app is built for (`latest` or `dev`). Node reads `HTTPS_PROXY` only with `NODE_USE_ENV_PROXY=1` (Node 24+). Then use one of:

- **Offline package:** set `OPENCODE_OFFLINE_ENGINES_DIR=/tmp/engines` when packaging (`apps/desktop/scripts/package-linux.sh`, `apps/desktop/scripts/build-app.sh`, `apps/installer/scripts/package.ps1`). The app installs an engine from the package first and looks for updates online, falling back to the package.
- **Mirror:** when the app runs, set `OPENCODE_BROWSER_ENGINE_SOURCE` and `OPENCODE_OFFICE_ENGINE_SOURCE` to the absolute path of `/tmp/engines/browser` and `/tmp/engines/office` (or their `index.json`), or to an `https://` or `file:///` URL. A mirror is the only source read. An archive next to a local index is used by its file name; a web mirror needs the URLs in the index changed to its own.

Per platform:

- **Linux** engines are unsigned, so the app only takes archives whose hashes it was built with. For your own build, load the fetched ones before `cargo build`: `set -a; . /tmp/engines/trust.env; set +a`. `package-linux.sh` refuses a binary built without them.
- **Windows** checks the engines' signatures against its root certificates, and fetches a missing root online. Without internet, install Microsoft Identity Verification Root Certificate Authority 2020 first (for example by Group Policy), or the engine is refused as unsigned.

The app's own updater installs the regular package, without these engines: update an offline machine with a new offline package. The Office viewer's Chinese, Japanese and Korean fonts are a separate download and aren't included.

Privacy: a build with a source and no installed engine makes one request to the engine index (a few KB, no download) after its first frame, and one an hour while the index lists no engine for its platform; with an engine installed it makes none until a page opens.

Each install records the rule that accepted it (`<version>/trust`), and an engine starts only when the build's rule accepts that record, so a release build never runs an engine a development build took from the stand-in.

A Windows release of the engine with a publisher rule: `package-windows.ps1 -Arch <arch> -StageOnly` builds and stages `OpenCode Browser Engine/`; sign every `.exe` and `.dll` in it with the app's Authenticode identity; `package-windows.ps1 -Arch <arch> -ArchiveOnly <stage> -Out <dir>` archives it and writes its `index.json` entry. Build the app with `OPENCODE_BROWSER_ENGINE_SOURCE=<the published index>` and `OPENCODE_BROWSER_ENGINE_TRUST=publisher:<the signer's name>`.

On Linux (`x86_64` and `aarch64`), the installer reads `release.targets.linux-x64` or `release.targets.linux-arm64`. Its `.tar.zst` contains a ustar archive rooted at `OpenCode Browser Engine/`, with `opencode-browser-engine`, `opencode-browser-engine-helper` and CEF's resources together. Both programs must have execute permission in the archive. Until a release source and SHA-256 pin are configured, use `OPENCODE_BROWSER_ENGINE_BIN` or point a debug build at the `file:` URL of `package-linux.sh`'s `index.json` with `OPENCODE_BROWSER_ENGINE_SOURCE` and `OPENCODE_BROWSER_ENGINE_TRUST=local`.

To run from a Linux checkout (the pinned CEF distribution is downloaded on the first build):

```sh
cargo build --locked --release --manifest-path apps/browser-engine/Cargo.toml
OPENCODE_BROWSER_ENGINE_BIN="$PWD/apps/browser-engine/target/release/opencode-browser-engine" cargo run -p opencode-desktop
```

Press Ctrl+Alt+B and enter a URL. Linux CEF renders on the session's GPU with ANGLE on Vulkan, and WebGL and WebGPU run there. When the app's Vulkan device imports dmabufs and an X server answers (XWayland on a Wayland session), the engine uses X11 Ozone, the one backend whose windowless frames come as dmabufs, copies each frame on the GPU (EGL, on the app's render node) into a few linear dmabufs per tab, and passes them over the socket (`SCM_RIGHTS`); the app imports them with `rune::native_surface::linux` and says when its GPU has read each frame. When CEF hands back an implicit-modifier dmabuf (`DRM_FORMAT_MOD_INVALID`, e.g. Mesa/AMD under X11 Ozone) or runs on Wayland Ozone, the engine switches to `bgra-dmabuf`: CEF paints linear BGRA frames uploaded directly into the linear `ARGB8888` dmabuf pool (`mmap` + `DMA_BUF_IOCTL_SYNC`, or `gbm_bo_map`) instead of base64-encoding them over the socket. Otherwise, or once linear buffer allocation, mapping, or import fails, frames come as base64 BGRA paints over the socket (still on X11/XWayland when an X server answers so HiDPI scaling and Vulkan stay active, falling back to Wayland when no X server answers). A fixture that opens a real browser needs access to the compositor and GPU. `OPENCODE_BROWSER_ENGINE_TRACE=1` logs the selected platform and frame transport. Chromium's OS process sandbox (`no_sandbox: 0`) is always enabled on Windows and macOS; on Linux, startup preflight verifies unprivileged user/PID/network namespaces (or a root-owned setuid `chrome-sandbox` helper) before enabling `no_sandbox: 0`, falling back cleanly to `no_sandbox: 1` with an explicit diagnostic and `Ready.os_sandbox = false` when the host kernel, AppArmor, or container restricts both.

If browser pages show corrupted tiles on Linux, try BGRA frames with the same display backend. Quit Rune and wait for its browser engine to exit (it allows 15 seconds for reconnection). Then run `OPENCODE_BROWSER_DISABLE_DMABUF=1 opencode-rune` for a DEB or RPM install. For an AppImage, replace `opencode-rune` with the path to your downloaded AppImage.

Open the same page and look for `browser: page frames over bgra` in the terminal. To restore automatic selection, quit Rune, let its engine exit, and launch it again without the variable.
