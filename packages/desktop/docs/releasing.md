# Releasing OpenCode (Rune)

`.github/workflows/release.yml` builds, signs and publishes the desktop app to `https://anoma.ly/release` (app `opencode`, artifact `desktop-rune`: `opencode/desktop-rune/<channel>`).

## Channels

**dev** is the only desktop channel. There is no stable channel.

- **dev**: checks `dev` every six hours (`17 */6 * * *` UTC). A scheduled run skips the builds when no app files changed; dispatching `dev` builds immediately. Each release publishes `0.0.0-dev-<n>` with all 18 targets. A failed build, signing step or package check leaves the previous complete release available. Once the release service has it, the last job tags `v0.0.0-dev-<n>` on the released commit and mirrors the same signed files, byte for byte, to that tag's GitHub release, marked latest, with notes generated since the previous dev tag. The release's `notes_url` points at that GitHub release.
- **check**: dispatch from `dev`. It builds, signs and verifies, and publishes nothing. Its last job pushes and deletes a throwaway `v0.0.0-test-<n>` tag.

```sh
gh workflow run release.yml -R anomalyco/opencode-rune --ref dev -f channel=dev
```

Tags start nothing, and the workflow has no ref input: a run always releases `github.sha` on `dev`.

PR builds (`opencode-rune-pr-build.yml`) are separate: each PR run keeps an ad-hoc signed macOS app and unsigned Windows and Linux x64 builds as workflow artifacts for 7 days, and publishes nothing.

To build Linux packages of any branch or commit without a PR or a publish (x64, and arm64 when asked), run `opencode-rune-linux-build.yml`; its artifact is kept for 7 days:

```sh
gh workflow run opencode-rune-linux-build.yml -R anomalyco/opencode-rune -f ref=<branch> [-f arm64=true]
```

## Latest downloads

Each link redirects to the dev channel's current file. Append `/info` to a link for its version, byte size and SHA-256. The same files are on the newest [GitHub release](https://github.com/anomalyco/opencode-rune/releases/latest).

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

Inside `publish-desktop`, each available platform delta artifact is downloaded non-blockingly and `.github/release/opencode-rune-verify-deltas.py` (non-blocking) merges only verified platform-scoped artifacts (`--merge-dir <platform>=<dir>`), parses each `.ocpatch` header, and verifies that `to_sha256` equals the signed archive SHA-256 and that every file/symlink `{path, size, sha256}`, directory set, and macOS executable bit matches the signed `.tar.zst` or `.zip` tree 1-to-1. Attaching verified `patches[]` to `release.json` is gated behind the repository variable `RELEASE_PUBLISH_PATCHES=true`.

Clients stream the matching `.ocpatch`, verify its exact size and SHA-256 against the HTTPS manifest, fail-closed validate `from_sha256` and `to_sha256` in the patch header, reconstruct the new release directly from the running install directory in O(1) RAM while verifying every output file's exact size and SHA-256 (archive container bytes are never reconstructed), confirm the reconstructed app version, and run full OS code-signature verification (`codesign --verify --deep --strict` + Gatekeeper on macOS; Authenticode `WinVerifyTrust` on every `.exe`/`.dll` on Windows). Any failure falls back cleanly into a fresh staging directory to download the full `.tar.zst` archive, then the legacy `.zip`.

Linux packages are built on Ubuntu 24.04. Set the AppImage's executable bit before launching it (`chmod +x`). Dev AppImages embed `gh-releases-zsync` update information and ship sibling `.AppImage.zsync` files on GitHub releases so external AppImage managers (such as AppImageUpdate and Gear Lever) can check for and delta-update to newer dev builds; `.deb` and `.rpm` packages remain manual downloads. The release registry authorizes the artifact and channels; adding a target requires no registry change.

## Comparison with the official desktop

Source: [official release workflow](https://github.com/anomalyco/opencode/blob/38bd73789a43bf043599d6196af96583228035d7/.github/workflows/release.yml) and [desktop publisher](https://github.com/anomalyco/opencode/blob/38bd73789a43bf043599d6196af96583228035d7/.github/release/publish-desktop.sh).

| | Official | Rune |
| --- | --- | --- |
| Cadence | Six-hour dev schedule; beta on push; dispatch from dev for latest | Six-hour dev schedule with app-change gate; dispatch for dev or check |
| macOS | arm64 + x64 DMG and ZIP; legacy `.app.tar.gz` on latest | arm64 + x64 DMG and ZIP |
| Windows | x64 + arm64 signed installer EXE | x64 + arm64 signed setup EXE and signed application ZIP |
| Linux | x64 + arm64 AppImage, DEB, RPM; per-architecture Electron update feeds | Same architectures and packages; AppImage `.zsync` metadata on GitHub releases, manual DEB/RPM updates |
| Signing | Apple Developer ID and notarization; Azure Authenticode; unsigned Linux packages | Same signing policy; every artifact checked against the producing job's SHA256SUMS digest |
| Publishing | `opencode.ai/files` (R2); `desktop` / distribution `opencode` at `opencode.ai/update`; `dev`, `beta`, `latest` | `anoma.ly/release/opencode/desktop-rune`, `dev` only, mirrored to GitHub releases; target names in the links above |

On a fully active day the schedule can build 24 OS/architecture combinations, up from seven (five Windows x64, one Windows arm64 and one Mac arm64). The change gate keeps idle runs to one Linux planning job, and concurrency lets the active release finish with only the newest pending run per channel. If runner spend exceeds budget, reduce the number of scheduled releases while retaining every target in each publish.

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

- An engine change under `apps/browser-engine/` that must reach users bumps `ENGINE_REVISION` in `crates/browser-pane/src/installer.rs`. `opencode-rune-plan.sh` distinguishes `build-cef` (true only when `browser-engine/stable.json` lacks `*-cef` targets for `<cef>`, or on `check`) from `build-wrapper` (true when `browser-engine/stable.json` lacks `<cef>-<revision>`), refusing to republish a complete version.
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
- The release service authorizes publishes via GitHub OIDC restricted to `anomalyco/opencode-rune`, `.github/workflows/release.yml`, `refs/heads/dev` and the `release` environment.
- Changes to `.github/` require code-owner approval (`.github/CODEOWNERS`).
- PR builds are never signed with release credentials. Their macOS app is ad-hoc signed.
