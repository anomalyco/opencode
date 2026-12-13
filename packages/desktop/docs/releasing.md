# Releasing OpenCode (Rune)

OpenCode (Rune) lives in `packages/desktop` inside `anomalyco/opencode`.

In `anomalyco/opencode`:
- `.github/workflows/check-desktop.yml` runs the Rune guardrails on pull requests and pushes touching `packages/desktop`.
- `.github/workflows/release.yml` builds `packages/desktop/apps/web` (`build-web`) for the embedded WebGPU browser bundle; unified Rune desktop packaging, signing, and release jobs in `anomalyco/opencode` are being wired in a follow-up PR (see `.github/workflows/release.yml`).

Desktop `dev` releases publish to `https://anoma.ly/release` (app `opencode`, artifact `desktop-rune`: `opencode/desktop-rune/<channel>`).

## Channels

**dev** is the desktop preview channel for OpenCode (Rune):

- **dev**: publishes `0.0.0-dev-<n>` across all 18 desktop targets. A failed build, signing step, or package check leaves the previous complete release available.
- **PR builds**: kept ad-hoc signed on macOS and unsigned on Windows/Linux, never signed with release credentials, and never published to `anoma.ly/release`.

## Latest downloads

Each link redirects to the dev channel's current file. Append `/info` to a link for its version, byte size, and SHA-256.

| Platform | Dev |
| --- | --- |
| macOS Apple Silicon | [DMG](https://anoma.ly/release/opencode/desktop-rune/dev/macos-arm64-dmg) · [update tar.zst](https://anoma.ly/release/opencode/desktop-rune/dev/macos-arm64-zst) · [update ZIP](https://anoma.ly/release/opencode/desktop-rune/dev/macos-arm64) |
| macOS Intel | [DMG](https://anoma.ly/release/opencode/desktop-rune/dev/macos-x64-dmg) · [update tar.zst](https://anoma.ly/release/opencode/desktop-rune/dev/macos-x64-zst) · [update ZIP](https://anoma.ly/release/opencode/desktop-rune/dev/macos-x64) |
| Windows x64 | [setup](https://anoma.ly/release/opencode/desktop-rune/dev/windows-x64-setup) · [update tar.zst](https://anoma.ly/release/opencode/desktop-rune/dev/windows-x64-zst) · [update ZIP](https://anoma.ly/release/opencode/desktop-rune/dev/windows-x64) |
| Windows arm64 | [setup](https://anoma.ly/release/opencode/desktop-rune/dev/windows-arm64-setup) · [update tar.zst](https://anoma.ly/release/opencode/desktop-rune/dev/windows-arm64-zst) · [update ZIP](https://anoma.ly/release/opencode/desktop-rune/dev/windows-arm64) |
| Linux x64 | [AppImage](https://anoma.ly/release/opencode/desktop-rune/dev/linux-x64-appimage) · [DEB](https://anoma.ly/release/opencode/desktop-rune/dev/linux-x64-deb) · [RPM](https://anoma.ly/release/opencode/desktop-rune/dev/linux-x64-rpm) |
| Linux arm64 | [AppImage](https://anoma.ly/release/opencode/desktop-rune/dev/linux-arm64-appimage) · [DEB](https://anoma.ly/release/opencode/desktop-rune/dev/linux-arm64-deb) · [RPM](https://anoma.ly/release/opencode/desktop-rune/dev/linux-arm64-rpm) |

The Mac and Windows updaters prefer the `<os>-<arch>-zst` (`.tar.zst`) targets (and apply an advertised `ocpatch-v1` binary delta patch first when one matches the running build) before falling back to the full `.tar.zst` archive and then the legacy bare `<os>-<arch>` ZIP target.

### Binary delta updates (`ocpatch-v1`)

`build-update-delta` builds `crates/update-delta` (`--locked --profile release-thin --features cli`) once in parallel with the app builds. Immediately after each platform's signing job (`sign-macos` / `sign-windows`), the non-blocking unprivileged `generate-deltas-macos` and `generate-deltas-windows` matrix jobs (one `blacksmith-8vcpu-ubuntu-2404` leg per `macos-arm64`, `macos-x64`, `windows-x64`, `windows-arm64`) prefetch up to 32 history manifests at `https://anoma.ly/release/opencode/history/desktop-rune/dev/<seq>.json`, select up to `K = 4` unambiguous prior `(version, sha256)` releases, run `update-delta diff` concurrently across prior releases (skipping `>= 1 MiB` aligned or shifted unchanged spans before `bidiff` + Zstd level 19, `window_log = 23`), self-verify via `update-delta apply` and full tree comparison (paths, SHA-256s, symlink targets, and executable bits), and emit `.ocpatch` entries for both `<target>-zst` and legacy `<target>` (`.zip`) via fast `update-delta reheader`, discarding any patch `>= 75%` of its target archive size.

Inside `publish-desktop`, each available platform delta artifact is downloaded non-blockingly and verified before publishing: the verifier merges only verified platform-scoped artifacts (`--merge-dir <platform>=<dir>`), parses each `.ocpatch` header, and confirms that `to_sha256` equals the signed archive SHA-256 and that every file/symlink `{path, size, sha256}`, directory set, and macOS executable bit matches the signed `.tar.zst` or `.zip` tree 1-to-1. Attaching verified `patches[]` to `release.json` is gated behind the repository variable `RELEASE_PUBLISH_PATCHES=true`.

Clients stream the matching `.ocpatch`, verify its exact size and SHA-256 against the HTTPS manifest, fail-closed validate `from_sha256` and `to_sha256` in the patch header, reconstruct the new release directly from the running install directory in O(1) RAM while verifying every output file's exact size and SHA-256 (archive container bytes are never reconstructed), confirm the reconstructed app version, and run full OS code-signature verification (`codesign --verify --deep --strict` + Gatekeeper on macOS; Authenticode `WinVerifyTrust` on every `.exe`/`.dll` on Windows). Any failure falls back cleanly into a fresh staging directory to download the full `.tar.zst` archive, then the legacy `.zip`.

Linux packages are built on Ubuntu 24.04. Set the AppImage's executable bit before launching it (`chmod +x`). Dev AppImages embed `gh-releases-zsync` update information and ship sibling `.AppImage.zsync` files on GitHub releases so external AppImage managers (such as AppImageUpdate and Gear Lever) can check for and delta-update to newer dev builds; `.deb` and `.rpm` packages remain manual downloads. The release registry authorizes the artifact and channels; adding a target requires no registry change.

## Packaging & signing summary

| Platform | Artifacts | Signing & updates |
| --- | --- | --- |
| macOS (arm64, x64) | DMG, update `.tar.zst`, update ZIP | Apple Developer ID signing and notarization; background delta/full auto-updates |
| Windows (x64, arm64) | Setup EXE, update `.tar.zst`, update ZIP | Azure Authenticode signing; background delta/full auto-updates |
| Linux (x64, arm64) | AppImage, DEB, RPM | Unsigned packages; AppImage `.zsync` metadata on GitHub releases, manual DEB/RPM updates |

Every release artifact is verified against the producing build job's `SHA256SUMS` digest before signing and publishing.

## Browser engine

The desktop starts without CEF and downloads the embedded browser engine on first use from `https://anoma.ly/release/opencode-rune/browser-engine/stable.json` (app `opencode-rune`, artifact `browser-engine`, channel `stable`). Each release atomically publishes 18 targets across all six desktop architectures:

- **CEF runtime (`<os>-<arch>-cef`, ~127–142 MB):** `windows-x64-cef`, `windows-arm64-cef`, `macos-arm64-cef`, `macos-x64-cef`, `linux-x64-cef`, `linux-arm64-cef`. Built, signed, and uploaded only when the pinned `cef-dll-sys` CEF version in `apps/browser-engine/Cargo.lock` changes; subsequent `ENGINE_REVISION` bumps carry forward the already-stored R2 files atomically via `release-client.sh --existing-target` with zero re-upload and zero publish gap. Cached once on disk under `browser-engine/cef/<cef>/`.
- **Engine wrapper (`<os>-<arch>-wrapper`, ~1.8–3.4 MB):** `windows-x64-wrapper`, `windows-arm64-wrapper`, `macos-arm64-wrapper`, `macos-x64-wrapper`, `linux-x64-wrapper`, `linux-arm64-wrapper`. When `ENGINE_REVISION` bumps without a CEF update, rev-31+ clients download only the lightweight wrapper and pair it with their cached `browser-engine/cef/<cef>/` runtime:
  - **macOS:** APFS `clonefile(2)` (instant CoW, zero extra disk space; recursive copy fallback) places the independently verified `Chromium Embedded Framework.framework` inside `OpenCode Browser Engine.app/Contents/Frameworks/`, preserving native Seatbelt V2 `BUNDLE_PATH` containment.
  - **Windows:** NTFS hard links pair cached CEF (`libcef.dll`, `dxcompiler.dll`, resources, locales) beside the wrapper's three leaf-cert-coupled PEs (`opencode-browser-engine.exe`, `chrome_elf.dll`, `opencode-browser-engine.dll`) signed together for CEF's `CheckDllCodeSigning`.
  - **Linux:** POSIX hard links pair cached CEF beside `opencode-browser-engine` and `opencode-browser-engine-helper` (`$ORIGIN` RPATH).
- **Legacy combined (`<os>-<arch>`):** `windows-x64`, `windows-arm64`, `macos-arm64`, `macos-x64`, `linux-x64`, `linux-arm64`. Real signed and verified combined bundles published alongside `*-cef` and `*-wrapper` so un-updated rev-30 clients (which look up `targets[TARGET]` before comparing `ENGINE_REVISION`) cleanly show `Fault::Incompatible` ("update OpenCode") instead of `Fault::NotPublished`, and legacy fallback continues to work.

### Trust defaults (`crates/browser-pane/src/source.rs`)

- **Windows (`windows-x64`, `windows-arm64`) release builds:** `publisher:Anomaly Innovations, Inc https://anoma.ly/` — verifies the Authenticode signature of every `.exe` and `.dll` in both the CEF runtime and wrapper archives against `features/updater/src/windows.rs` (`EXPECTED_PUBLISHER`). Windows debug builds keep the local stand-in (`http://127.0.0.1:47981/index.json`, `local`).
- **macOS (`macos-arm64`, `macos-x64`):** `publisher:5NZ4Q7NXJ4` — verifies `OpenCode Browser Engine.app` before cloning CEF and independently verifies `Chromium Embedded Framework.framework` with `codesign --verify --deep --strict` against Developer ID team `5NZ4Q7NXJ4`.
- **Linux (`linux-x64`, `linux-arm64`):** defaults to the index URL with empty trust rules; the release workflow pins `OPENCODE_BROWSER_ENGINE_TRUST=sha256:<wrapper-hex>` and `OPENCODE_BROWSER_CEF_TRUST=sha256:<cef-hex>` at build time for each architecture. A Linux build without trust pins fails closed at startup as `Fault::NotPublished`.

### Versioning and installed-app updates

An engine release version is `<cef>-<ENGINE_REVISION>` (`crates/browser-pane/src/installer.rs`), and the paired CEF runtime version is `<cef>` (`apps/browser-engine/Cargo.lock`).

- An engine change under `apps/browser-engine/` that must reach users bumps `ENGINE_REVISION` in `crates/browser-pane/src/installer.rs`. Release planning distinguishes `build-cef` (true only when `browser-engine/stable.json` lacks `*-cef` targets for `<cef>`, or on `check`) from `build-wrapper` (true when `browser-engine/stable.json` lacks `<cef>-<revision>`), refusing to republish a complete version.
- **Higher CEF build at the same revision (`installer.rs`, `prefetch.rs`, `sidecar.rs`):** installed Windows and macOS apps check the index once per run after the first tab opens, download and install the newer engine beside the running one for the next start, and retain the newest version per revision. Installed Linux apps pin a single archive SHA-256 (`source.rs`), so they ignore a different archive hash and keep running their installed engine until the desktop app updates (fresh installs of an older pinned Linux build also need the updated desktop build).
- **Bumped `ENGINE_REVISION` (for example, 2 to 3):** apps require exact revision equality (`version.revision == ENGINE_REVISION`), so an installed revision-2 app ignores revision 3 and continues running its installed revision-2 engine; a fresh install of an older app reports `Fault::Incompatible` until the desktop app updates.

### Bumping the CEF pin

CEF is Magnetite's prebuilt proprietary-codec build. Bump it with `apps/browser-engine/scripts/bump-cef.sh <magnetite-release-tag>` (for example `156.0.31-22`). The script verifies every archive's SHA-256 against its sibling `.sha256` and the GitHub asset digest plus its build-provenance attestation, prints the vendor patch and Chromium diffs, updates the packaging pins and windows-arm64's stock archive, resolves the `cef`/`cef-dll-sys` crates when the CEF build changes, and re-records `scripts/guardrails/engine-inputs.txt` with a `--same-revision` reason. `bump-cef.sh --check` verifies the current pin without editing.

### Linux preview dispatch

Dispatch `release.yml` from `dev` with `channel=engine-linux` to build the x86_64 CEF sidecar and publish a private GitHub prerelease. Its `index.json`, `.tar.zst` and `SHA256SUMS` can be downloaded together with `gh release download <tag>`. A debug desktop build accepts that local index with `OPENCODE_BROWSER_ENGINE_SOURCE=file:$PWD/index.json OPENCODE_BROWSER_ENGINE_TRUST=local`.

## Office engine

The desktop starts without BetterOffice or Vello and downloads the standalone `opencode-office-engine` sidecar on first `.docx`, `.xlsx`, or `.pptx` open from `https://anoma.ly/release/opencode-rune/office-engine/stable.json` (app `opencode-rune`, artifact `office-engine`, channel `stable`). All six desktop targets ship an office engine: `windows-x64`, `windows-arm64`, `macos-arm64`, `macos-x64`, `linux-x64`, and `linux-arm64`.

### Trust defaults (`features/office/src/engine/source.rs`)

- **Windows (`windows-x64`, `windows-arm64`) release builds:** `publisher:Anomaly Innovations, Inc https://anoma.ly/` — verifies the Authenticode signature of `opencode-office-engine.exe` against `features/updater/src/windows.rs` (`EXPECTED_PUBLISHER`). Windows debug builds read `http://127.0.0.1:47982/index.json` (`local`) via `bun apps/office-engine/scripts/serve.ts`.
- **macOS (`macos-arm64`, `macos-x64`):** `publisher:5NZ4Q7NXJ4` — verifies `OpenCode Office Engine.app` with `codesign --verify --deep --strict` against Developer ID team `5NZ4Q7NXJ4`.
- **Linux (`linux-x64`, `linux-arm64`):** defaults to the index URL with an empty trust rule; the release workflow passes `OPENCODE_OFFICE_ENGINE_TRUST=sha256:<hex>` at build time for each architecture. A Linux build without it fails closed as `Fault::NotPublished`.

### Versioning and installed-app updates

An office engine release version is `<betteroffice>-<OFFICE_ENGINE_REVISION>` (`apps/office-engine/Cargo.lock` `betteroffice-opc` version + `OFFICE_ENGINE_REVISION` in `features/office/src/engine/installer.rs`), installed into `co.anomaly.opencode/office-engine/<version>/`.

- Desktop updates never redownload the office engine as long as `OFFICE_ENGINE_REVISION` and the pinned BetterOffice version stay unchanged.
- The release workflow builds and publishes `office-engine` only when `stable.json` lacks the current `<betteroffice>-<revision>` (or on `check` / `office-engine` workflow dispatch).
- Publishing requires the `office-engine` artifact on `stable` to be registered in `anomalyco/release` (`registry/opencode-rune.json`).

## Security boundary

- Build and verify jobs run repository code with no environment, secrets or `id-token`.
- Sign and publish jobs use the protected `release` environment, which can deploy only from `dev`. They sparse-check out only `.github/release/` at `github.sha` and treat artifacts as data, checked against the SHA256SUMS digest the job that built them reported.
- Signing credentials are stored outside the repository and fetched via GitHub OIDC only inside the step that uses them (`.github/release/with-secrets.sh`), never exported into `$GITHUB_ENV`.
- The `release` environment holds only non-secret identifiers (`AZURE_*` and Apple notary IDs); repository and environment secrets stay empty.
- The release service authorizes publishes via GitHub OIDC restricted to `anomalyco/opencode`, `.github/workflows/release.yml`, `refs/heads/dev`, and the `release` environment (wired as part of the unified Rune desktop release pipeline).
- Changes to `.github/` require code-owner approval (`.github/CODEOWNERS`).
- PR builds are never signed with release credentials. Their macOS app is ad-hoc signed.
