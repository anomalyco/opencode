# Releasing OpenCode (Rune)

OpenCode (Rune) lives in `packages/desktop` inside `anomalyco/opencode`.

In `anomalyco/opencode`:
- `.github/workflows/check-desktop.yml` runs the Rune guardrails on pull requests and pushes touching `packages/desktop`.
- `.github/workflows/release.yml` (dispatch inputs: `bump`, `version`, `release_notes`, `staging_percentage`) orchestrates the full unified release: `build-web` (embedded WebGPU bundle), `build-cli`, automated sidecar engines (`plan-engines` -> `_build-engines.yml` -> `sign-engines-*` -> `verify-engines` -> `publish-engines`), and the modular Rune desktop pipeline (`_build-desktop.yml` `phase=build` -> `sign-desktop-macos` / `sign-desktop-windows-app` -> `_build-desktop.yml` `phase=post-sign` [`pack-windows`, `verify-signed`, `deltas`] -> `sign-desktop-windows` -> `publish-desktop` -> `publish-winget` & `publish-github-release`). All-or-nothing publish gates ensure no artifact publishes until CLI, Docker (on `latest`), required sidecar engines, and all 6 desktop targets pass build, signing, and post-sign verification.

Desktop and sidecar engine feeds are served per channel from `https://opencode.ai/update` (`channel=dev` for `OpenCode Dev` and `channel=latest` for `OpenCode`).

## Channels

- **latest**: production `OpenCode` (`ai.opencode.desktop`), triggered by a manual `workflow_dispatch` on `dev` with `bump` (`major`/`minor`/`patch`) or `version` plus `release_notes` (and optional `staging_percentage` `0..100`). Publishes all 20 desktop targets, `ocpatch-v1` deltas, `electron-updater` `latest*.yml` compatibility feeds, WinGet manifests, and GitHub Release assets. To adjust staged rollout on the active `latest` release without rebuilding, dispatch with `bump=none` (default), `version`, `staging_percentage`, and empty `release_notes`:
  `gh workflow run release.yml --ref dev -f version=2.6.0 -f staging_percentage=25`
  The job runs under the `release-desktop-latest` lock, verifies `.active == true` and `.version == <version>` against `/update/api/latest/desktop/opencode`, and preserves original build provenance in `metadata.release_github`. Because `services/update` caches public reads per Worker isolate for 60 seconds and `/api/publish` upserts unconditionally, clients may observe changes up to 60 seconds after the job completes, and operators should wait >60 seconds after any manual `/update/admin/activate` rollback before dispatching `set-staging`.
- **dev**: preview `OpenCode Dev` (`ai.opencode.desktop.dev`), published on schedule or unversioned dispatch on `dev` (`bump=none`) as `0.0.0-dev-<run>` across all 20 desktop targets plus `ocpatch-v1` deltas. A failed build, signing step, or package check leaves the previous complete release active.
- **Dry-run rehearsal**: opt-in via `gh workflow run release.yml --ref dev -f dry_run=true` (or planner `pull_request` mode); runs the full build/sign/publish pipeline with no `release` environment, ad-hoc macOS signing, unsigned Windows/Linux outputs, and zero external writes.

## Latest downloads

Each link redirects via `https://opencode.ai/update/api/<channel>/desktop/opencode/<slug>` (`channel` = `latest` or `dev`):

| Platform | Slugs |
| --- | --- |
| macOS Apple Silicon | `macos-arm64-dmg` · `opencode-desktop-mac-arm64.tar.zst` · `opencode-desktop-mac-arm64.zip` |
| macOS Intel | `macos-x64-dmg` · `opencode-desktop-mac-x64.tar.zst` · `opencode-desktop-mac-x64.zip` |
| Windows x64 | `windows-x64-setup` · `opencode-desktop-win-x64.tar.zst` · `opencode-desktop-win-x64.zip` |
| Windows arm64 | `windows-arm64-setup` · `opencode-desktop-win-arm64.tar.zst` · `opencode-desktop-win-arm64.zip` |
| Linux x64 | `linux-x64-appimage` · `linux-x64-deb` · `linux-x64-rpm` · `opencode-desktop-linux-x86_64.tar.zst` |
| Linux arm64 | `linux-arm64-appimage` · `linux-arm64-deb` · `linux-arm64-rpm` · `opencode-desktop-linux-arm64.tar.zst` |

The updaters prefer the `<os>-<arch>-zst` (`.tar.zst`) targets (applying an advertised `ocpatch-v1` binary delta patch first when one matches the running build) before falling back to the full `.tar.zst` archive and then the legacy bare `<os>-<arch>` ZIP target.

### Binary delta updates (`ocpatch-v1`)

During `_build-desktop.yml`, the `linux-x64` build compiles `crates/update-delta` (`--locked --profile release-thin --features cli`), and the unprivileged `deltas` job runs `.github/release/generate-desktop-deltas.sh` to generate self-verified `.ocpatch` patches against up to `K = 3` prior non-revoked releases from `https://opencode.ai/update/api/<channel>/desktop/opencode` (self-verifying with `update-delta apply` + 1:1 tree hash equality and discarding patches `>= 75%` of the target `.tar.zst` size). Privileged `publish-desktop` re-checks every `.ocpatch` `OCPTCH01` header and digest before uploading and attaching `metadata.targets[<target>-zst].patches[]`.

Clients stream the matching `.ocpatch`, verify its exact size and SHA-256 against the HTTPS manifest, fail-closed validate `from_sha256` and `to_sha256` in the patch header, reconstruct the new release directly from the running install directory in O(1) RAM while verifying every output file's exact size and SHA-256 (archive container bytes are never reconstructed), confirm the reconstructed app version, and run full OS code-signature verification (`codesign --verify --deep --strict` + Gatekeeper on macOS; Authenticode `WinVerifyTrust` on every `.exe`/`.dll` on Windows). Any failure falls back cleanly into a fresh staging directory to download the full `.tar.zst` archive, then the legacy `.zip`.

Linux packages (`.tar.zst`, AppImage, DEB, RPM) are built on Ubuntu 24.04 targeting glibc 2.31 and published via `opencode.ai/update`. Set the AppImage's executable bit before launching it (`chmod +x`). Unpacked `.tar.zst` installs and writable AppImages update through `opencode.ai/update` (preferring `ocpatch-v1` deltas on `.tar.zst`); non-writable AppImages, `.deb`, and `.rpm` installs open external download redirects. Legacy `anomalyco/opencode-rune` `gh-releases-zsync` AppImage embedding is disabled by default unless `OPENCODE_RUNE_APPIMAGE_ZSYNC=1` is set.

## Packaging & signing summary

| Platform | Artifacts | Signing & updates |
| --- | --- | --- |
| macOS (arm64, x64) | DMG, update `.tar.zst`, update ZIP | Apple Developer ID signing and notarization; background delta/full auto-updates |
| Windows (x64, arm64) | Setup EXE, update `.tar.zst`, update ZIP | Azure Authenticode signing; background delta/full auto-updates |
| Linux (x64, arm64) | Update `.tar.zst`, AppImage, DEB, RPM | Unsigned packages; `opencode.ai/update` delta/full updates for unpacked `.tar.zst` / writable AppImage, external download links for DEB/RPM |

Every desktop, sidecar engine, attestation, WinGet, and GitHub-release artifact download verifies the producing job's `SHA256SUMS` digest (`require-digests: "true"`).

## Browser engine

The desktop starts without CEF and downloads the embedded browser engine on first use from `https://opencode.ai/update/api/<channel>/browser-engine/opencode` (`channel=dev` for `OpenCode Dev`, `channel=latest` for `OpenCode`; `name=browser-engine`, `distribution=opencode`). Each release atomically publishes 18 targets across all six desktop architectures alongside up to 16 prior releases in `metadata.history` and a normalized `revoked_versions` array:

- **CEF runtime (`<os>-<arch>-cef`, ~127–142 MB):** `windows-x64-cef`, `windows-arm64-cef`, `macos-arm64-cef`, `macos-x64-cef`, `linux-x64-cef`, `linux-arm64-cef`. Built, signed, and uploaded only when the pinned `cef-dll-sys` CEF version in `apps/browser-engine/Cargo.lock` changes; subsequent `ENGINE_REVISION` bumps reuse the already-published non-revoked R2 CEF targets atomically via `.github/release/engine-feed.sh` with zero re-upload and zero publish gap. Cached once on disk under `browser-engine/cef/<cef>/`.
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

- An engine change under `apps/browser-engine/` that must reach users bumps `ENGINE_REVISION` in `crates/browser-pane/src/installer.rs`. On `dev` and `latest` releases, `plan-engines` (`.github/release/engine-feed.sh --plan-all`) checks that channel's live feed (`dev` or `latest`), separating CEF runtime builds (only when the channel feed lacks non-revoked `*-cef` targets for `<cef>`) from wrapper builds (when the channel feed lacks `<cef>-<revision>`), skipping already-complete versions, and refusing to build or activate revoked versions.
- **Higher CEF build at the same revision (`installer.rs`, `prefetch.rs`, `sidecar.rs`):** installed Windows and macOS apps check the index once per run after the first tab opens, download and install the newer engine beside the running one for the next start, and retain the newest version per revision. Installed Linux apps pin a single archive SHA-256 (`source.rs`); when the active entry has a newer hash at the same revision, `source.rs` falls back to `metadata.history` on `Fault::Untrusted(Distrust::Rule)` so older pinned Linux installs still resolve their matching non-revoked build.
- **Bumped `ENGINE_REVISION` (for example, 2 to 3):** apps require exact revision equality (`version.revision == ENGINE_REVISION`); fresh installs of an older app fall back to the newest non-revoked matching entry in `metadata.history` and report `Fault::Incompatible` only when none exists.

### Bumping the CEF pin

CEF comes from Anomaly's prebuilt proprietary-codec releases in `anomalyco/cef-builds`. Bump it with `apps/browser-engine/scripts/bump-cef.sh <cef-builds-release-tag>` (for example `158.0.7+g8900448+chromium-158.0.8127.108`). The script verifies every archive's SHA-256 against its sibling `.sha256` and the GitHub asset digest plus its build-provenance attestation, prints the vendor patch and Chromium diffs, updates the packaging pins and windows-arm64's stock archive, resolves the `cef`/`cef-dll-sys` crates when the CEF build changes, and re-records `scripts/guardrails/engine-inputs.txt` with a `--same-revision` reason. `bump-cef.sh --check` verifies the current pin without editing.

### Testing a local browser engine index

`.github/workflows/release.yml` plans and publishes sidecar engines automatically on `dev` and `latest` releases (gated with CLI and Docker builds/publishes). To test a locally built or downloaded engine bundle (`index.json`, `.tar.zst`, and `SHA256SUMS`) against a debug desktop build, point the client at the local index:

```sh
OPENCODE_BROWSER_ENGINE_SOURCE=file:$PWD/index.json OPENCODE_BROWSER_ENGINE_TRUST=local cargo run -p opencode-desktop
```

## Office engine

The desktop starts without BetterOffice or Vello and downloads the standalone `opencode-office-engine` sidecar on first `.docx`, `.xlsx`, or `.pptx` open from `https://opencode.ai/update/api/<channel>/office-engine/opencode` (`channel=dev` for `OpenCode Dev`, `channel=latest` for `OpenCode`; `name=office-engine`, `distribution=opencode`). All six desktop targets ship an office engine: `windows-x64`, `windows-arm64`, `macos-arm64`, `macos-x64`, `linux-x64`, and `linux-arm64`.

### Trust defaults (`features/office/src/engine/source.rs`)

- **Windows (`windows-x64`, `windows-arm64`) release builds:** `publisher:Anomaly Innovations, Inc https://anoma.ly/` — verifies the Authenticode signature of `opencode-office-engine.exe` against `features/updater/src/windows.rs` (`EXPECTED_PUBLISHER`). Windows debug builds read `http://127.0.0.1:47982/index.json` (`local`) via `bun apps/office-engine/scripts/serve.ts`.
- **macOS (`macos-arm64`, `macos-x64`):** `publisher:5NZ4Q7NXJ4` — verifies `OpenCode Office Engine.app` with `codesign --verify --deep --strict` against Developer ID team `5NZ4Q7NXJ4`.
- **Linux (`linux-x64`, `linux-arm64`):** defaults to the index URL with an empty trust rule; the release workflow passes `OPENCODE_OFFICE_ENGINE_TRUST=sha256:<hex>` at build time for each architecture. A Linux build without it fails closed as `Fault::NotPublished`.

### Versioning and installed-app updates

An office engine release version is `<betteroffice>-<OFFICE_ENGINE_REVISION>` (`apps/office-engine/Cargo.lock` `betteroffice-opc` version + `OFFICE_ENGINE_REVISION` in `features/office/src/engine/installer.rs`), installed into `co.anomaly.opencode/office-engine/<version>/`.

- Desktop updates never redownload the office engine as long as `OFFICE_ENGINE_REVISION` and the pinned BetterOffice version stay unchanged.
- On `dev` and `latest` releases, `plan-engines` builds and publishes `office-engine` to `https://opencode.ai/update/api/<channel>/office-engine/opencode` only when that channel's live feed lacks the current `<betteroffice>-<revision>`, preserving up to 16 prior entries in `metadata.history` (with `Distrust::Rule` fallback for SHA-256-pinned Linux builds) and refusing revoked versions.

## Security boundary

- Build and verify jobs run repository code with no environment, secrets or `id-token`.
- Sign and publish jobs use the protected `release` environment, which can deploy only from `dev`. They sparse-check out only `.github/release/` at `github.sha` and treat artifacts as data, checked against the SHA256SUMS digest the job that built them reported.
- Signing credentials are stored outside the repository and fetched via GitHub OIDC only inside the step that uses them (`.github/release/with-secrets.sh`), never exported into `$GITHUB_ENV`.
- The `release` environment holds only non-secret identifiers (`AZURE_*` and Apple notary IDs); repository and environment secrets stay empty.
- The release service authorizes publishes via GitHub OIDC restricted to `anomalyco/opencode`, `.github/workflows/release.yml`, `refs/heads/dev`, and the `release` environment (wired as part of the unified Rune desktop release pipeline).
- Changes to `.github/` require code-owner approval (`.github/CODEOWNERS`).
- PR builds are never signed with release credentials. Their macOS app is ad-hoc signed.
