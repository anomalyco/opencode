# Fast Builds

Keep local and multi-machine compile times, RAM usage, and `target/` churn low without changing production release quality.

## 1. Fastest loop (0 s Rust compile)

Most UI features belong in `plugins/*` (Psychoscript JS).

- **Debug builds (non-headless):** automatically load the repository's `plugins/` folders from disk and watch them for live reload on save.
- **Release builds (or external plugin folders):** built-ins run from embedded JS source unless loaded from disk via `--plugin-dir <path>` (or `<config>/plugins-override` / `<data>/plugins`). Pass `--plugin-hot` to watch disk-backed plugin folders and reload edits live in a running app:

```sh
# Debug build (or use scripts/dev-fast.{sh,ps1}, which pass --live --plugin-hot)
opencode-desktop --live --plugin-hot

# Prebuilt release binary watching a local plugins/ folder
opencode-desktop --live --plugin-dir ./plugins --plugin-hot
```

**Across multiple machines:** build once (or pull a dev build), sync only `plugins/` across machines, and launch with `--live --plugin-dir <path> --plugin-hot`. Zero Rust compiles on remote machines.

## 2. Fast Rust dev loop

Skip Vello, BetterOffice, ~6 MB of Office font packs (`office`), and the standalone storybook modules under `apps/desktop/src/stories/{composer,shell,timeline}/` (`stories`) via `--no-default-features --features knobs`, set `debug = 0` on workspace crates (`--profile dev-fast`; Windows MSVC still emits a PDB for std/CRT), and keep JS plugin hot reload on (default builds keep `default = ["embed-plugins", "knobs", "office", "perf-monitor", "stories"]`):

```sh
# macOS / Linux
scripts/dev-fast.sh
scripts/dev-fast.sh --server http://127.0.0.1:4096
OPENCODE_DEV_SCCACHE=1 scripts/dev-fast.sh         # cross-worktree sccache remap (/w)
OPENCODE_DEV_OFFICE=1 scripts/dev-fast.sh          # opt back into Word/Excel/PPT previews
```

```powershell
# Windows (pwsh)
pwsh scripts/dev-fast.ps1
pwsh scripts/dev-fast.ps1 -Sccache                 # cross-worktree sccache remap (/w)
pwsh scripts/dev-fast.ps1 --server http://127.0.0.1:4096
pwsh scripts/dev-fast.ps1 -Office                  # opt back into Word/Excel/PPT previews
```

Workspace `dev` builds default to `debug = "line-tables-only"` (preserving `file:line` backtraces without full local-variable/type debuginfo; pass `--config profile.dev.debug=2` when stepping through locals in a debugger). In Cargo, `[profile.dev.package."*"]` takes precedence over `build-override` for external crates, so `[profile.dev.build-override]` (`opt-level = 0`, `debug = false`) keeps **workspace build scripts** and workspace host build-deps (`opencode-i18n`, `apps/desktop/build.rs`, `crates/terminal/build.rs`, `opencode-ui`, `opencode-plugin-spec`) unoptimized, while `[profile.dev.package."*"]` sets `opt-level = 2`, `debug = false`, and `codegen-units = 32` (unifying host and target external deps in `dev-fast` instead of splitting them at `16` vs `64`; `opt-level = 1` is avoided until the toolchain moves past `rustc 1.99.1`, which miscompiles a safe `#[derive(PartialEq)]` comparison on AArch64 at `-O1`; `0` and `2` are both safe). Explicit `opt-level = 0` overrides drop external proc-macros/build-deps (including `autocfg`, `find-msvc-tools`, `rustversion`, `shlex`, `vcpkg`, `version_check`), cold tooling/OS-shell/non-streaming target crates (`rune-devtools`, `rune-shell`, `rune-headless`, `rune-wgsl`, `rune-update`), event-only/OS-glue/a11y/media-wrapper `rune-*` crates (`rune-media-av`, `rune-window`, `rune-runtime-a11y`, `rune-a11y`, `rune-media-surface`, `rune-transfer`, `rune-notify`, `rune-wayland`, `rune-preview`, `rune-x11`, `rune-win32`, `rune-dbus`, `rune-xkb`, `rune-win-com`, `rune-fs-watch`, `rune-mac`, `rune-wgsl-gpu`), cold cert/OS/file-watch crates (`webpki-roots`, `rustls-native-certs`, `security-framework`, `schannel`, `windows`, `notify`, `notify-types`, `objc2-core-foundation`, `objc2-core-services`), and the background-worker `wasmi*`/`wasmparser`/`libm`/`spin` LaTeX sandbox out of `-O2` in `dev` (`rune-host`, `rune-gpu`, `rune-objc`, `rune-render-*`, `rune-mermaid`, and other hot crates stay at `-O2`/`-O3`; release profiles are unchanged). Full `opt-level = 3` in `dev` stays only on the frame-hot crates (`project-icon`, `rune-cpu-boot`, `rune-paint`, `rune-text`, `rune-image`, `opencode-search`, `memchr`); the `rune` re-export facade inherits `opt-level = 2`.

On macOS, non-`--release` `apps/desktop/scripts/dev.sh` uses `--profile dev-fast` (omitting `embed-plugins` on local builds unless `OPENCODE_RUNE_EMBED_PLUGINS=1`) and defaults `OPENCODE_RUNE_BUNDLE_I18N=1` on local builds (skipped when `OPENCODE_RUNE_PACKAGED=1`, `OPENCODE_RUNE_BUILD_CHANNEL` is set to a value other than `local`, or `OPENCODE_RUNE_BUNDLE_ASSETS=1`; set `OPENCODE_RUNE_BUNDLE_I18N=0` to embed all locales). Because `dev-fast` sets `debug = 0`, it omits workspace `file:line` panic backtraces compared to `dev` (`debug = "line-tables-only"`).

`apps/desktop/build.rs` no longer watches or reads `CI`, so toggling `CI` between interactive and runner shells does not rerun the build script or recompile `opencode-desktop`. It runs `git rev-parse HEAD` and watches `.git/HEAD` and `.git/logs/HEAD` only for packaged builds (`OPENCODE_RUNE_BUILD_CHANNEL` set to a value other than `local`, or `OPENCODE_RUNE_PACKAGED=1`) or explicit `OPENCODE_RUNE_TRACK_GIT_HEAD=1` (an explicit `OPENCODE_RUNE_COMMIT` is still always honored).

## 3. Profile matrix

All profiles defined in `packages/desktop/Cargo.toml` (`dev` and `dev-fast` share `[profile.dev.build-override]` at `opt-level = 0`, `debug = false` for workspace build scripts and workspace host build-deps):

| Profile | Key settings | Peak RAM (`rustc`) | Clean build | Use case / scripts |
| --- | --- | --- | --- | --- |
| `dev` | `opt-level=0` workspace, `debug="line-tables-only"`, `opt-level=0` / `debug=false` workspace build scripts, host proc-macros/build-deps, cold tooling/OS-shell/non-streaming `rune-*` (`rune-devtools`, `rune-shell`, `rune-headless`, `rune-wgsl`, `rune-update`, plus event-only/OS-glue/window/a11y/media-wrapper/notify/transfer crates), cold cert/OS/file-watch crates (`webpki-roots`, `rustls-native-certs`, `security-framework`, `schannel`, `windows`, `notify*`, `objc2-core-{foundation,services}`), & `wasmi*`, `opt-level=2` / `debug=false` / `codegen-units=32` other external deps (`opt-level=3` on hot crates) | ~2–4 GB | ~1–3 min | `file:line` panic backtraces (use `--config profile.dev.debug=2` for full debugger locals) |
| `dev-fast` | `inherits = "dev"`, `debug=0` (omits workspace `file:line` panic backtraces), `codegen-units=64` workspace (external deps inherit `codegen-units=32`) | ~1.5–3 GB | ~1–2 min (fast relink) | Default local Rust iteration (`scripts/dev-fast.sh`, `scripts/dev-fast.ps1`, and non-`--release` `apps/desktop/scripts/dev.sh` with `OPENCODE_RUNE_BUNDLE_I18N=1`) |
| `release-quick` | `inherits = "release"`, `lto=false`, `codegen-units=16` (`opt-level=3`, `incremental=false`) | ~3–5 GB | ~2–5 min | Fast optimized iteration, quick perf checks, Linux release packaging (`.github/workflows/release.yml` + `apps/desktop/scripts/package-linux.sh`) |
| `release-thin` | `inherits = "release"`, `lto="thin"`, `codegen-units=16` (`opt-level=3`, `incremental=false`) | ~4–6 GB | ~4–10 min | Near-release speed for perf checks and daily dogfooding |
| `perf` | `inherits = "release-quick"`, `incremental=false`, `debug=1` | ~3–5 GB | ~2–5 min | Native profiler symbols without fat-LTO cost |
| `release` | `opt-level=3`, `lto="fat"`, `codegen-units=1`, `incremental=false` | ~10 GB | ~25–60 min | Shipped binaries & PGO builds (`apps/desktop/scripts/release.ps1` on Windows x64, `apps/desktop/scripts/build-app.sh` on macOS, `apps/desktop/scripts/dev.sh --release`) |

## 4. Shared build caching, fast linkers, and disk cleanup

Configure `sccache` and linker overrides in your **user** `~/.cargo/config.toml` or environment - do **not** clobber `packages/desktop/.cargo/config.toml` (it pins `git-fetch-with-cli`, Windows `+crt-static` + bundled `rust-lld`, Linux `link-order-linux.sh`, WASM `getrandom_backend="wasm_js"` + `+simd128`, and `LIBSQLITE3_FLAGS`).

### Shared `sccache` (Windows / macOS / Linux)

Install once per machine (`cargo install sccache --locked`, `brew install sccache`, or `winget install Mozilla.sccache`), then enable in `~/.cargo/config.toml`:

```toml
[build]
rustc-wrapper = "sccache"
```

Point each machine at one shared cache backend:

| Backend | Required env vars |
| --- | --- |
| **Cloudflare R2 / S3** | `SCCACHE_BUCKET`, `SCCACHE_ENDPOINT`, `SCCACHE_REGION=auto`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` |
| **LAN WebDAV** | `SCCACHE_WEBDAV_ENDPOINT` (optional `SCCACHE_WEBDAV_USERNAME`, `SCCACHE_WEBDAV_PASSWORD`) |
| **LAN Redis** | `SCCACHE_REDIS=redis://<lan-host>:6379` |

```sh
sccache --show-stats
```

External crates never build incrementally, so `sccache` shares the full dependency graph even during incremental dev builds. With `sccache >= 0.21`, setting `SCCACHE_ALLOW_INCREMENTAL=cache` (as a user env var alongside `SCCACHE_DIR` / `SCCACHE_CACHE_SIZE`) also caches eligible incremental outputs across fresh worktrees without disabling incremental builds globally. If you pass per-invocation `SCCACHE_BASEDIRS=<worktree-root>`, always keep `SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS=CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH` so live plugin discovery stays bound to the active checkout.

### Fast linkers

Fast linkers are enabled automatically out of the box when installed on `$PATH`; add a target block to **`~/.cargo/config.toml`** only if you want to override the default choice:

| OS | Linker | Install | Configuration |
| --- | --- | --- | --- |
| **Windows** | `rust-lld` | Bundled with Rust (zero install) | Enabled by default in `packages/desktop/.cargo/config.toml` |
| **Linux** | `ld.lld`, `ld.mold`, or `wild` | `sudo apt install lld` / `mold` or `cargo install --locked wild-linker` | Auto-detected by `apps/desktop/scripts/link-order-linux.sh` (`ld.lld` → `ld.mold` on Clang/GCC 12+ → `wild` on Clang, falling back to default `cc` if absent or if the auto-selected linker fails). Override in `~/.cargo/config.toml` with `[target.'cfg(target_os = "linux")']` and `rustflags = ["-C", "link-arg=-fuse-ld=..."]` |
| **macOS** | `ld_prime` (default) / `lld` | Built into Xcode 15+ (`brew install lld` optional) | Default is fast; optional `[target.'cfg(target_os = "macos")']`<br>`rustflags = ["-C", "link-arg=-fuse-ld=lld"]` |

For an explicit `wild` override on Linux with Clang, use `rustflags = ["-C", "link-arg=--ld-path=wild"]`. On Windows, **never** set a global `RUSTFLAGS` env var — it overrides `.cargo/config.toml`'s `+crt-static` flags (use `-Sccache` / `OPENCODE_DEV_SCCACHE=1` with `scripts/dev-fast`, which passes `--remap-path-prefix` via a target-triple `--config` array that concatenates with `[target.'cfg(...)']`).

### Reclaim `target/` disk space

```sh
cargo install cargo-sweep --locked
cargo sweep --time 14          # prune build artifacts untouched for 14+ days
cargo sweep --installed        # prune artifacts from old rustc toolchains
```

## 5. Non-generic (`dyn`) crate boundaries

Keep `features/*` entrypoints non-generic (`&dyn Host` / `&mut dyn Host` or concrete data) rather than generic over the host type (`<H: Host>`), leaving thin `H: Host + 'static` wrappers strictly at `rune::El` / `Tx` callback edges:

| Boundary style | Where LLVM compiles feature code | Rebuild cost on `apps/desktop` edit |
| --- | --- | --- |
| Generic (`fn view<H: Host>(h: &mut H)`) | Deferred into `apps/desktop` (re-monomorphized per host) | Re-optimizes feature codegen inside the final crate; breaks parallel leaf caching |
| Dynamic (`fn view(h: &mut dyn Host)`) | Once inside `features/<name>` (`.rlib`) | Leaf crate stays cached (`sccache` + Cargo); `apps/desktop` compiles only the thin adapter |

A vtable call at a feature/surface boundary costs ~1 ns against a multi-millisecond frame. Reserve generics for tiny inner loops (`#[inline]` pixel/glyph helpers) where monomorphization actually pays off.
