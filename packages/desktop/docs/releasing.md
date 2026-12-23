# Releasing OpenCode (Rune)

OpenCode (Rune) lives in `packages/desktop` inside `anomalyco/opencode`.

In `anomalyco/opencode`:
- `.github/workflows/check-desktop.yml` runs the Rune guardrails on pull requests and pushes touching `packages/desktop`.
- `.github/workflows/release.yml` (dispatch inputs: `bump`, `version`, `release_notes`, `staging_percentage`, `dry_run`, `revoke_engine`, `revoke_desktop`) orchestrates the full unified release: `build-web` (embedded WebGPU bundle), `build-cli` (also packing npm tarballs, archives, and on `latest` the OCI image), automated sidecar engines (`plan-engines` -> `_build-engines.yml` -> `sign-engines-*` -> `verify-engines` -> `publish-engines`, plus `revoke-engine`), and the Rune desktop pipeline (build-only `_build-desktop.yml` -> `sign-desktop-macos` / `sign-desktop-windows-app` -> top-level `pack-windows`, `verify-desktop`, and `desktop-deltas` -> `sign-desktop-windows`, plus `revoke-desktop`). Publish jobs run with least-privilege isolation: `publish-docker` (on `latest`/`release`) -> `publish-cli` -> `publish-engines` -> `publish-desktop` -> `publish-github-release` (-> `publish-discord` and `publish-version-pr`), with non-blocking leaf jobs `publish-homebrew` / `publish-aur` fanning out after `publish-cli` and `publish-winget` after `publish-cli` + `publish-desktop`. All-or-nothing publish gates ensure no artifact publishes until CLI, Docker (on `latest`), required sidecar engines, and all 6 desktop targets pass build, signing, and post-sign verification.

Desktop and sidecar engine feeds are served per channel from `https://opencode.ai/update` (`channel=dev` for `OpenCode Dev` and `channel=latest` for `OpenCode`).

## Channels

- **latest**: production `OpenCode` (`ai.opencode.desktop`), triggered by a manual `workflow_dispatch` on `dev` with `bump` (`major`/`minor`/`patch`) or `version` plus `release_notes` (and optional `staging_percentage` `0..100`). Publishes all 20 desktop targets, `ocpatch-v1` deltas, `electron-updater` `latest*.yml` compatibility feeds, WinGet manifests, and GitHub Release assets. To adjust staged rollout on the active `latest` release without rebuilding, dispatch with `bump=none` (default), `version`, `staging_percentage`, and empty `release_notes`:
  `gh workflow run release.yml --ref dev -f version=2.6.0 -f staging_percentage=25`
  `set-staging` runs in ~5 seconds under the `release-desktop-latest` lock: it reads the live `https://opencode.ai/update/api/latest/desktop/opencode` row, enforces an authoritative active row matching `latest/desktop/opencode` and the requested `version`, updates `rollout_percent` and `manifests[*].stagingPercentage` (omitting `stagingPercentage` at `100`), and publishes the updated metadata through `https://opencode.ai/update/api/publish`. Because the update Worker caches public reads for 60 seconds, do not run `set-staging` for an older release within 60 seconds of publishing a newer version.
- **dev**: preview `OpenCode Dev` (`ai.opencode.desktop.dev`), published on schedule or unversioned dispatch on `dev` (`bump=none`) as `0.0.0-dev-<run>` across all 20 desktop targets plus `ocpatch-v1` deltas. Every `dev` and `latest` run builds both CLI and desktop: macOS and Windows desktop builds start immediately after `plan`/`tag` and the trusted sign jobs inject the freshly built CLI at sign time. A failed build, signing step, or package check leaves the previous complete release active.
- **Dry-run rehearsal**: opt-in via `gh workflow run release.yml --ref dev -f dry_run=true`; runs the full build/sign/publish pipeline with no `release` environment, ad-hoc macOS signing, unsigned Windows/Linux outputs, and zero external writes.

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

During `_build-desktop.yml`, the `linux-x64` build compiles `crates/update-delta` (`--locked --profile release-thin --features cli`), and the unprivileged `desktop-deltas` job in `release.yml` runs fail-closed preflight checks (live desktop feed validation + `engine-feed.sh --verify-linux-pins`) before running `.github/release/generate-desktop-deltas.sh` under a hard 15-minute wall-clock timeout (`timeout --kill-after=30s 900`) to generate self-verified `.ocpatch` patches against up to `K = 3` prior non-revoked releases from `https://opencode.ai/update/api/<channel>/desktop/opencode` (self-verifying with `update-delta apply` + 1:1 tree hash equality, discarding patches `>= 75%` of the target `.tar.zst` size, with delta workers writing per-worker manifests merged into `patches.json` on exit so a timeout keeps verified patches without canceling the release). Privileged `publish-desktop` re-checks every `.ocpatch` `OCPTCH01` header, digest, and manifest file list against the signed target `.tar.zst` archive before uploading and attaching `metadata.targets[<target>-zst].patches[]`.

Clients stream the matching `.ocpatch`, verify its exact size and SHA-256 against the HTTPS manifest, fail-closed validate `from_sha256` and `to_sha256` in the patch header, reconstruct the new release directly from the running install directory in O(1) RAM while verifying every output file's exact size and SHA-256 (archive container bytes are never reconstructed), confirm the reconstructed app version, and run full OS code-signature verification (`codesign --verify --deep --strict` + Gatekeeper on macOS; Authenticode `WinVerifyTrust` on every `.exe`/`.dll` on Windows). Any failure falls back cleanly into a fresh staging directory to download the full `.tar.zst` archive, then the legacy `.zip`.

Linux packages (`.tar.zst`, AppImage, DEB, RPM) are built on Ubuntu 24.04 targeting glibc 2.31 and published via `opencode.ai/update`. Set the AppImage's executable bit before launching it (`chmod +x`). Unpacked `.tar.zst` installs and writable AppImages update through `opencode.ai/update` (preferring `ocpatch-v1` deltas on `.tar.zst`); non-writable AppImages, `.deb`, and `.rpm` installs open external download redirects. Legacy `anomalyco/opencode-rune` `gh-releases-zsync` AppImage embedding is disabled by default unless `OPENCODE_RUNE_APPIMAGE_ZSYNC=1` is set.

## Packaging & signing summary

| Platform | Artifacts | Signing & updates |
| --- | --- | --- |
| macOS (arm64, x64) | DMG, update `.tar.zst`, update ZIP | Apple Developer ID signing and notarization; background delta/full auto-updates |
| Windows (x64, arm64) | Setup EXE, update `.tar.zst`, update ZIP | Azure Authenticode signing; background delta/full auto-updates |
| Linux (x64, arm64) | Update `.tar.zst`, AppImage, DEB, RPM | Unsigned packages; `opencode.ai/update` delta/full updates for unpacked `.tar.zst` / writable AppImage, external download links for DEB/RPM |

Every CLI, Docker, desktop, sidecar engine, attestation, WinGet, and GitHub-release artifact download verifies the producing job's `SHA256SUMS` digest (`require-digests: "true"`).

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
- **Channel fail-closed default (`OPENCODE_RUNE_BUILD_CHANNEL`):** `stable`/`latest` selects `api/latest`, `dev` selects `api/dev`, unset/empty/`local` fails closed as empty in release builds (while local debug builds default to `api/dev`), and any unknown channel fails at compile time.
- **Linux (`linux-x64`, `linux-arm64`):** release builds set `OPENCODE_RUNE_BUILD_CHANNEL` and pin `OPENCODE_BROWSER_ENGINE_TRUST=sha256:<wrapper-hex>` and `OPENCODE_BROWSER_CEF_TRUST=sha256:<cef-hex>` at build time for each architecture. A Linux build without both a channel/source and trust pins fails closed at startup as `Fault::NotPublished`.

### Versioning and installed-app updates

An engine release version is `<cef>-<ENGINE_REVISION>` (`crates/browser-pane/src/installer.rs`), and the paired CEF runtime version is `<cef>` (`apps/browser-engine/Cargo.lock`).

- An engine change under `apps/browser-engine/` that must reach users bumps `ENGINE_REVISION` in `crates/browser-pane/src/installer.rs`. On `dev` and `latest` releases, `plan-engines` (`.github/release/engine-feed.sh --plan-all`) checks that channel's live feed (`dev` or `latest`), separating CEF runtime builds (only when the channel feed lacks non-revoked `*-cef` targets for `<cef>`) from wrapper builds (when the channel feed lacks `<cef>-<revision>`), skipping already-complete versions, and refusing to build or activate revoked versions.
- **Higher CEF build at the same revision (`installer.rs`, `prefetch.rs`, `sidecar.rs`):** installed Windows and macOS apps check the index once per run after the first tab opens, download and install the newer engine beside the running one for the next start, and retain the newest version per revision. Installed Linux apps pin a single archive SHA-256 (`source.rs`); when the active entry has a newer hash at the same revision, `source.rs` falls back to `metadata.history` on `Fault::Untrusted(Distrust::Rule)` so older pinned Linux installs still resolve their matching non-revoked build.
- **Bumped `ENGINE_REVISION` (for example, 2 to 3):** apps require exact revision equality (`version.revision == ENGINE_REVISION`); fresh installs of an older app fall back to the newest non-revoked matching entry in `metadata.history` and report `Fault::Incompatible` only when none exists.

### Bumping the CEF pin

CEF comes from Anomaly's prebuilt proprietary-codec releases in `anomalyco/cef-builds`. Bump it with `apps/browser-engine/scripts/bump-cef.sh <cef-builds-release-tag>` (for example `158.0.7+g8900448+chromium-158.0.8127.108`). The script verifies every archive's SHA-256 against its sibling `.sha256` and the GitHub asset digest plus its build-provenance attestation, prints the vendor patch and Chromium diffs, updates the packaging pins and windows-arm64's stock archive, resolves the `cef`/`cef-dll-sys` crates when the CEF build changes, and re-records `scripts/guardrails/engine-inputs.txt` with a `--same-revision` reason. `bump-cef.sh --check` verifies the current pin without editing.

### Testing a local browser engine index

`.github/workflows/release.yml` plans and publishes sidecar engines automatically on `dev` and `latest` releases (gated with CLI and Docker builds/publishes). Local debug builds on macOS/Linux default unset/`local` `OPENCODE_RUNE_BUILD_CHANNEL` to the `dev` feed while release builds strictly fail closed as empty unless `dev`, `stable`, or `latest` is set. To test a locally built or downloaded engine bundle (`index.json`, `.tar.zst`, and `SHA256SUMS`) against a debug desktop build, point the client at the local index:

```sh
OPENCODE_BROWSER_ENGINE_SOURCE=file:$PWD/index.json OPENCODE_BROWSER_ENGINE_TRUST=local cargo run -p opencode-desktop
```

## Office engine

The desktop starts without BetterOffice or Vello and downloads the standalone `opencode-office-engine` sidecar on first `.docx`, `.xlsx`, or `.pptx` open from `https://opencode.ai/update/api/<channel>/office-engine/opencode` (`channel=dev` for `OpenCode Dev`, `channel=latest` for `OpenCode`; `name=office-engine`, `distribution=opencode`). All six desktop targets ship an office engine: `windows-x64`, `windows-arm64`, `macos-arm64`, `macos-x64`, `linux-x64`, and `linux-arm64`.

### Trust defaults (`features/office/src/engine/source.rs`)

- **Windows (`windows-x64`, `windows-arm64`) release builds:** `publisher:Anomaly Innovations, Inc https://anoma.ly/` — verifies the Authenticode signature of `opencode-office-engine.exe` against `features/updater/src/windows.rs` (`EXPECTED_PUBLISHER`). Windows debug builds read `http://127.0.0.1:47982/index.json` (`local`) via `bun apps/office-engine/scripts/serve.ts`.
- **macOS (`macos-arm64`, `macos-x64`):** `publisher:5NZ4Q7NXJ4` — verifies `OpenCode Office Engine.app` with `codesign --verify --deep --strict` against Developer ID team `5NZ4Q7NXJ4`.
- **Channel fail-closed default (`OPENCODE_RUNE_BUILD_CHANNEL`):** matches `browser-pane` (`stable`/`latest` -> `api/latest`, `dev` -> `api/dev`, unset/empty/`local` -> empty in release builds / `api/dev` in debug builds, unknown values -> compile-time error).
- **Linux (`linux-x64`, `linux-arm64`):** release builds set `OPENCODE_RUNE_BUILD_CHANNEL` and pass `OPENCODE_OFFICE_ENGINE_TRUST=sha256:<hex>` at build time for each architecture. A Linux build without both a channel/source and trust pin fails closed as `Fault::NotPublished`.

### Versioning and installed-app updates

An office engine release version is `<betteroffice>-<OFFICE_ENGINE_REVISION>` (`apps/office-engine/Cargo.lock` `betteroffice-opc` version + `OFFICE_ENGINE_REVISION` in `features/office/src/engine/installer.rs`), installed into `co.anomaly.opencode/office-engine/<version>/`.

- Desktop updates never redownload the office engine as long as `OFFICE_ENGINE_REVISION` and the pinned BetterOffice version stay unchanged.
- On `dev` and `latest` releases, `plan-engines` builds and publishes `office-engine` to `https://opencode.ai/update/api/<channel>/office-engine/opencode` only when that channel's live feed lacks the current `<betteroffice>-<revision>`, preserving up to 16 prior entries in `metadata.history` (with `Distrust::Rule` fallback for SHA-256-pinned Linux builds) and refusing revoked versions.

## Revoking or rolling back a desktop release

- **Scope (feed-level revocation — no force-downgrade):** `revoke_desktop` revokes version(s) at the update feed so new checks and downloads stop immediately and CI refuses to republish them. `rune-update` **does not force-downgrade an already-running revoked build**; remediating clients that already installed the bad version requires shipping a newer build or revert.
- **1-click revocation (`revoke_desktop` workflow dispatch):** Trigger `.github/workflows/release.yml` via `workflow_dispatch` on `dev` with `revoke_desktop` set to `<dev|latest>:<ver>[,<ver>...]` (for example `dev:0.0.0-dev-1450` or `latest:2.6.0`). Only releasers (`thdxr`, `Hona`, `rekram1-node`) can run it. The dispatch skips `plan` and all build jobs, runs `.github/release/publish-desktop.sh --revoke` inside the `release` environment (serialized per channel via `release-desktop-<channel>`), validates the live row is authoritative (`active: true` matching `<channel>/desktop/opencode` with `metadata.targets`), and appends the requested version(s) to `metadata.revoked_versions`:
  - **Revoking the active version with complete Rune history:** promotes the newest complete, non-revoked prior Rune entry in `metadata.history` (carrying `targets`, `files`, and `manifests`) to active while preserving `revoked_versions` and removing the promoted entry from `history`.
  - **Revoking the active version without complete prior Rune history** (for example, the very first `dev` Rune cutover): keeps the active row while setting `rollout_percent: 0` and `manifests[*].stagingPercentage = 0` and recording the version in `revoked_versions` so new checks/downloads pause immediately (`RolloutDeferred`).
  - **Revoking a historical version:** keeps the active version and records the version(s) in `revoked_versions` so delta generation and future revokes skip them.
- **Manual `opencode.ai/update/admin` Activate & pausing the 6h `dev` cron:** `https://opencode.ai/update/admin` can **Activate** a previously stored artifact row for an emergency rollback, though activating an older row restores that row's own stored `metadata` (follow up with `revoke_desktop` after the 60-second Worker read-cache TTL so `revoked_versions` stays intact). During an active `dev` incident, pause the 6-hour scheduled `dev` cron with `gh workflow disable release.yml` so it does not publish another broken build before the revert lands, and re-enable with `gh workflow enable release.yml` once fixed.

## Revoking or rolling back a sidecar engine

- **Scope (feed-level revocation):** `revoke_engine` revokes version(s) at the update feed for **new downloads and `metadata.history` fallback** (`source.rs`) and prevents CI (`engine-feed.sh --plan`/`--publish`) from re-activating them. It **does not disable or downgrade already-installed engines** on disk (installed apps launch a trusted installed engine before consulting the feed and skip downgrades). Promoting a history entry with a different `ENGINE_REVISION` / `OFFICE_ENGINE_REVISION` does not make that revision compatible with builds pinned to the revoked revision; remediating already-installed clients may require a desktop release with a bumped engine revision.
- **1-click revocation (`revoke_engine` workflow dispatch — use this for any revocation):** Trigger `.github/workflows/release.yml` via `workflow_dispatch` on `dev` with `revoke_engine` set to `<dev|latest>:<browser|office>:<ver>[,<ver>...]` (for example `dev:browser:158.0.7-60`, or comma-separated `latest:browser:158.0.7-60,158.0.7-58` to revoke multiple versions atomically in one run). Only releasers (`thdxr`, `Hona`, `rekram1-node`) can run it. The dispatch skips `plan` and all CLI/engine build jobs, runs `.github/release/engine-feed.sh --revoke` inside the `release` environment (serialized per channel via `release-engines-<channel>`), verifies the fetched row is authoritative (`active: true` matching `<channel>/<artifact>/opencode`), and appends all requested versions to `metadata.revoked_versions`:
  - **Revoking the active version:** promotes the newest complete, non-revoked entry from `metadata.history` to active while carrying forward the updated `revoked_versions` list. If no complete non-revoked history entry exists, the active row keeps its version and targets while marking the version(s) in `revoked_versions` so new installs fail closed (`Distrust::Rule`) and `engine-feed.sh --plan` refuses to re-activate them until the engine revision is bumped.
  - **Revoking a historical version:** preserves the current active version and targets while recording the historical version(s) in `revoked_versions` so older clients cannot fall back to them.
  - **Confirming the result:** After the update Worker's 60-second read-cache TTL expires, verify the live row with `curl -fsS https://opencode.ai/update/api/<channel>/<browser-engine|office-engine>/opencode | jq '{active, version, revoked: .metadata.revoked_versions}'`.
- **Manual `opencode.ai/update/admin` Activate fallback (emergency row switch only — does not edit revocations):** `https://opencode.ai/update/admin` can **Activate** an already-stored artifact row, set/clear a `minimum` on `latest`, or configure channel rollout duration — it cannot promote entries out of `metadata.history` or edit `metadata.revoked_versions`. Activating an older row restores **that row's own stored `metadata`**, which will not include revocations published later; if you ever use **Activate** for an emergency rollback, immediately follow up with one comma-separated `revoke_engine` dispatch listing every version that must remain revoked and confirm all of them appear in the live JSON feed after the 60-second cache TTL.
- **Legacy `anoma.ly/release` feeds:** `https://anoma.ly/release/opencode-rune/browser-engine/stable.json` and `https://anoma.ly/release/opencode-rune/office-engine/stable.json` remain untouched for existing installs that still read the legacy `anoma.ly/release` index.

## Security boundary

- Build and verify jobs run repository code with no environment, secrets or `id-token`.
- Sign and privileged publish jobs use the protected `release` environment, which can deploy only from `dev`. They sparse-check out only `.github/release/` at `github.sha` and treat artifacts as data, checked against the SHA256SUMS digest the job that built them reported.
- Narrower publish jobs drop unused environments and credentials: `publish-winget` (`contents: read`) and `publish-version-pr` (`contents: write`, `pull-requests: write`) run without the `release` environment or AWS/OIDC access; `publish-github-release` uses `contents: write` only (no `id-token` or AWS credentials); `publish-docker` uses `packages: write` only (no `id-token` or AWS credentials); and `publish-cli` runs `npm publish` strictly before minting AWS/Cloudflare credentials for R2.
- Signing credentials are stored outside the repository and fetched via GitHub OIDC only inside the step that uses them (`.github/release/with-secrets.sh`), never exported into `$GITHUB_ENV`.
- The `release` environment holds only non-secret identifiers (`AZURE_*` and Apple notary IDs); repository and environment secrets stay empty.
- The release service authorizes publishes via GitHub OIDC restricted to `anomalyco/opencode`, `.github/workflows/release.yml`, `refs/heads/dev`, and the `release` environment (wired as part of the unified Rune desktop release pipeline).
- Changes to `.github/` require code-owner approval (`.github/CODEOWNERS`).
- Dry-run rehearsals are never signed with release credentials. Their macOS app is ad-hoc signed.
