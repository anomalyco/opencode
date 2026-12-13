# Releasing OpenCode (Rune)

OpenCode (Rune) lives in `packages/desktop` inside `anomalyco/opencode`.

In `anomalyco/opencode` today:
- `.github/workflows/check-desktop.yml` runs the Rune guardrails on pull requests and pushes touching `packages/desktop`.
- `.github/workflows/release.yml` (dispatch inputs: `bump`, `version`, `release_notes`, `revoke_engine`, `init_engine_feed`) builds `packages/desktop/apps/web` (`build-web`) for the embedded WebGPU browser bundle, and runs automated sidecar engine builds, signing, verification, and publishing (`plan-engines` -> `_build-engines.yml` -> `sign-engines-*` -> `verify-engines` -> `publish-engines`) gated alongside `dev` and `latest` releases (no publish starts until all CLI, Docker on `latest`, and required sidecar build/sign/verify jobs succeed; `publish-engines` runs after `publish-cli` and `publish-docker`, and `publish-github-release`/`publish-version-pr` wait on all of them). Automated Rune desktop packaging, signing, and delta generation remain **paused** (`desktop=false`) while the unified desktop release pipeline lands in a follow-up PR.

Already-published desktop `dev` builds remain served from `https://anoma.ly/release` (app `opencode`, artifact `desktop-rune`: `opencode/desktop-rune/<channel>`), while sidecar engines publish per channel to `https://opencode.ai/update` (`channel=dev` for `OpenCode Dev` and `channel=latest` for `OpenCode`). The desktop sections below document the target desktop release design and client-side update/verification behavior that the desktop binary enforces today.

## Channels (desktop release design)

**dev** is the desktop preview channel for OpenCode (Rune):

- **dev**: target channel publishing `0.0.0-dev-<n>` across all 18 desktop targets (paused in `.github/workflows/release.yml` until the unified desktop release PR lands). A failed build, signing step, or package check leaves the previous complete release available.
- **PR builds**: when desktop PR packaging is enabled, builds are kept ad-hoc signed on macOS and unsigned on Windows/Linux, never signed with release credentials, and never published to `anoma.ly/release`.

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

*(Server-side delta generation and publishing jobs are part of the paused desktop release pipeline; the client-side verifier below is active in `features/updater`.)*

In the Rune desktop release pipeline design, a delta-builder job compiles `crates/update-delta` (`--locked --profile release-thin --features cli`), generates `.ocpatch` entries against up to `K = 4` prior `(version, sha256)` releases from `https://anoma.ly/release/opencode/history/desktop-rune/dev/<seq>.json` (skipping `>= 1 MiB` unchanged spans before `bidiff` + Zstd level 19, `window_log = 23`, self-verifying via `update-delta apply`, and discarding patches `>= 75%` of the target archive size), and verifies every `.ocpatch` header and file tree 1-to-1 against the signed `.tar.zst` or `.zip` before attaching `patches[]` to `release.json` (gated by `RELEASE_PUBLISH_PATCHES=true`).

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
- **Channel fail-closed default (`OPENCODE_RUNE_BUILD_CHANNEL`):** `stable`/`latest` selects `api/latest`, `dev` selects `api/dev`, unset/empty/`local` fails closed with an empty `SOURCE` (`Fault::NotPublished`, never silently querying the `dev` feed), and any unknown channel fails at compile time.
- **Linux (`linux-x64`, `linux-arm64`):** release builds set `OPENCODE_RUNE_BUILD_CHANNEL` and pin `OPENCODE_BROWSER_ENGINE_TRUST=sha256:<wrapper-hex>` and `OPENCODE_BROWSER_CEF_TRUST=sha256:<cef-hex>` at build time for each architecture. A Linux build without both a channel/source and trust pins fails closed at startup as `Fault::NotPublished`.

### Versioning and installed-app updates

An engine release version is `<cef>-<ENGINE_REVISION>` (`crates/browser-pane/src/installer.rs`), and the paired CEF runtime version is `<cef>` (`apps/browser-engine/Cargo.lock`).

- An engine change under `apps/browser-engine/` that must reach users bumps `ENGINE_REVISION` in `crates/browser-pane/src/installer.rs`. On `dev` and `latest` releases, `plan-engines` (`.github/release/engine-feed.sh --plan-all`) checks that channel's live feed (`dev` or `latest`), separating CEF runtime builds (only when the channel feed lacks non-revoked `*-cef` targets for `<cef>`) from wrapper builds (when the channel feed lacks `<cef>-<revision>`), skipping already-complete versions, and refusing to build or activate revoked versions.
- **Higher CEF build at the same revision (`installer.rs`, `prefetch.rs`, `sidecar.rs`):** installed Windows and macOS apps check the index once per run after the first tab opens, download and install the newer engine beside the running one for the next start, and retain the newest version per revision. Installed Linux apps pin a single archive SHA-256 (`source.rs`); when the active entry has a newer hash at the same revision, `source.rs` falls back to `metadata.history` on `Fault::Untrusted(Distrust::Rule)` so older pinned Linux installs still resolve their matching non-revoked build.
- **Bumped `ENGINE_REVISION` (for example, 2 to 3):** apps require exact revision equality (`version.revision == ENGINE_REVISION`); fresh installs of an older app fall back to the newest non-revoked matching entry in `metadata.history` and report `Fault::Incompatible` only when none exists.

### Bumping the CEF pin

CEF comes from Anomaly's prebuilt proprietary-codec releases in `anomalyco/cef-builds`. Bump it with `apps/browser-engine/scripts/bump-cef.sh <cef-builds-release-tag>` (for example `158.0.7+g8900448+chromium-158.0.8127.108`). The script verifies every archive's SHA-256 against its sibling `.sha256` and the GitHub asset digest plus its build-provenance attestation, prints the vendor patch and Chromium diffs, updates the packaging pins and windows-arm64's stock archive, resolves the `cef`/`cef-dll-sys` crates when the CEF build changes, and re-records `scripts/guardrails/engine-inputs.txt` with a `--same-revision` reason. `bump-cef.sh --check` verifies the current pin without editing.

### Testing a local or `dev` browser engine index

`.github/workflows/release.yml` plans and publishes sidecar engines automatically on `dev` and `latest` releases (gated with CLI and Docker builds/publishes). Local debug builds (`cargo run`, `scripts/dev-fast.sh`) leave `OPENCODE_RUNE_BUILD_CHANNEL` unset so `SOURCE` fails closed as empty on macOS/Linux (do **not** set `OPENCODE_RUNE_BUILD_CHANNEL=dev` during local dev, since `apps/desktop/build.rs` treats non-`local` channels as packaged builds and disables `--plugin-hot`).

- To test a locally built or downloaded engine bundle (`index.json`, `.tar.zst`, and `SHA256SUMS`) against a debug desktop build:

```sh
OPENCODE_BROWSER_ENGINE_SOURCE=file:$PWD/index.json OPENCODE_BROWSER_ENGINE_TRUST=local cargo run -p opencode-desktop
```

- To pull live `dev` sidecar engines in a local macOS debug build without switching build channel:

```sh
OPENCODE_BROWSER_ENGINE_SOURCE=https://opencode.ai/update/api/dev/browser-engine/opencode \
OPENCODE_OFFICE_ENGINE_SOURCE=https://opencode.ai/update/api/dev/office-engine/opencode \
  cargo run -p opencode-desktop
```

## Office engine

The desktop starts without BetterOffice or Vello and downloads the standalone `opencode-office-engine` sidecar on first `.docx`, `.xlsx`, or `.pptx` open from `https://opencode.ai/update/api/<channel>/office-engine/opencode` (`channel=dev` for `OpenCode Dev`, `channel=latest` for `OpenCode`; `name=office-engine`, `distribution=opencode`). All six desktop targets ship an office engine: `windows-x64`, `windows-arm64`, `macos-arm64`, `macos-x64`, `linux-x64`, and `linux-arm64`.

### Trust defaults (`features/office/src/engine/source.rs`)

- **Windows (`windows-x64`, `windows-arm64`) release builds:** `publisher:Anomaly Innovations, Inc https://anoma.ly/` — verifies the Authenticode signature of `opencode-office-engine.exe` against `features/updater/src/windows.rs` (`EXPECTED_PUBLISHER`). Windows debug builds read `http://127.0.0.1:47982/index.json` (`local`) via `bun apps/office-engine/scripts/serve.ts`.
- **macOS (`macos-arm64`, `macos-x64`):** `publisher:5NZ4Q7NXJ4` — verifies `OpenCode Office Engine.app` with `codesign --verify --deep --strict` against Developer ID team `5NZ4Q7NXJ4`.
- **Channel fail-closed default (`OPENCODE_RUNE_BUILD_CHANNEL`):** matches `browser-pane` (`stable`/`latest` -> `api/latest`, `dev` -> `api/dev`, unset/empty/`local` -> empty `SOURCE` / `Fault::NotPublished`, unknown values -> compile-time error).
- **Linux (`linux-x64`, `linux-arm64`):** release builds set `OPENCODE_RUNE_BUILD_CHANNEL` and pass `OPENCODE_OFFICE_ENGINE_TRUST=sha256:<hex>` at build time for each architecture. A Linux build without both a channel/source and trust pin fails closed as `Fault::NotPublished`.

### Versioning and installed-app updates

An office engine release version is `<betteroffice>-<OFFICE_ENGINE_REVISION>` (`apps/office-engine/Cargo.lock` `betteroffice-opc` version + `OFFICE_ENGINE_REVISION` in `features/office/src/engine/installer.rs`), installed into `co.anomaly.opencode/office-engine/<version>/`.

- Desktop updates never redownload the office engine as long as `OFFICE_ENGINE_REVISION` and the pinned BetterOffice version stay unchanged.
- On `dev` and `latest` releases, `plan-engines` builds and publishes `office-engine` to `https://opencode.ai/update/api/<channel>/office-engine/opencode` only when that channel's live feed lacks the current `<betteroffice>-<revision>`, preserving up to 16 prior entries in `metadata.history` (with `Distrust::Rule` fallback for SHA-256-pinned Linux builds) and refusing revoked versions.

## Revoking or rolling back a sidecar engine

- **Scope (feed-level revocation):** `revoke_engine` revokes version(s) at the update feed for **new downloads and `metadata.history` fallback** (`source.rs`) and prevents CI (`engine-feed.sh --plan`/`--publish`) from re-activating them. It **does not disable or downgrade already-installed engines** on disk (installed apps launch a trusted installed engine before consulting the feed and skip downgrades). Promoting a history entry with a different `ENGINE_REVISION` / `OFFICE_ENGINE_REVISION` does not make that revision compatible with builds pinned to the revoked revision; remediating already-installed clients may require a desktop release with a bumped engine revision.
- **1-click revocation (`revoke_engine` workflow dispatch — use this for any revocation):** Trigger `.github/workflows/release.yml` via `workflow_dispatch` on `dev` with `revoke_engine` set to `<dev|latest>:<browser|office>:<ver>[,<ver>...]` (for example `dev:browser:158.0.7-60`, or comma-separated `latest:browser:158.0.7-60,158.0.7-58` to revoke multiple versions atomically in one run). Only releasers (`thdxr`, `Hona`, `rekram1-node`) can run it. The dispatch skips `plan` and all CLI/engine build jobs, runs `.github/release/engine-feed.sh --revoke` inside the `release` environment (serialized per channel via `release-engines-<channel>`), waits for the update Worker's 60-second isolate read-cache TTL before reading and after writing, verifies the fetched row is authoritative (`active: true` matching `<channel>/<artifact>/opencode`), and appends all requested versions to `metadata.revoked_versions`:
  - **Revoking the active version:** promotes the newest complete, non-revoked entry from `metadata.history` to active while carrying forward the updated `revoked_versions` list. If no complete non-revoked history entry exists, the active row keeps its version and targets while marking the version(s) in `revoked_versions` so new installs fail closed (`Distrust::Rule`) and `engine-feed.sh --plan` refuses to re-activate them until the engine revision is bumped.
  - **Revoking a historical version:** preserves the current active version and targets while recording the historical version(s) in `revoked_versions` so older clients cannot fall back to them.
  - **Batching vs queuing:** GitHub Actions concurrency groups retain at most one pending run per channel. Always pass multiple versions for the same `<channel>:<kind>` in a **single** comma-separated `revoke_engine` dispatch rather than firing >2 overlapping dispatches on the same channel.
  - **Rollout & bootstrap prerequisites:** Sidecar engine planning, publishing, and revoking require channel rollout duration = `0` hours in `https://opencode.ai/update/admin` (if an active rollout returns an inactive fallback row `active: false`, `engine-feed.sh` stops instead of mutating stale history). Because staged rollouts can also hide a first row as HTTP 404, `engine-feed.sh` refuses to initialize an empty feed automatically on 404; for an intentional first-time channel bootstrap, confirm rollout duration = `0` hours and no existing row in `/update/admin`, then dispatch `release.yml` with `init_engine_feed: true`.
  - **Confirming the result:** `engine-feed.sh --revoke` automatically verifies after cache expiry that `active: true`, the expected active version, and every requested version in `revoked_versions` are live. You can also confirm directly with `curl -fsS https://opencode.ai/update/api/<channel>/<browser-engine|office-engine>/opencode | jq '{active, version, revoked: .metadata.revoked_versions}'`.
- **Manual `opencode.ai/update/admin` Activate fallback (emergency row switch only — does not edit revocations):** `https://opencode.ai/update/admin` can **Activate** an already-stored artifact row, set/clear a `minimum` on `latest`, or configure channel rollout duration — it cannot promote entries out of `metadata.history` or edit `metadata.revoked_versions`. Activating an older row restores **that row's own stored `metadata`**, which will not include revocations published later; if you ever use **Activate** for an emergency rollback, immediately follow up with one comma-separated `revoke_engine` dispatch listing every version that must remain revoked and confirm all of them appear in the live JSON feed after the 60-second cache TTL.
- **Legacy `anoma.ly/release` feeds:** `https://anoma.ly/release/opencode-rune/browser-engine/stable.json` and `https://anoma.ly/release/opencode-rune/office-engine/stable.json` remain untouched for existing installs that still read the legacy `anoma.ly/release` index.

## Security boundary

- Build and verify jobs run repository code with no environment, secrets or `id-token`.
- Sign and publish jobs use the protected `release` environment, which can deploy only from `dev`. They sparse-check out only `.github/release/` at `github.sha` and treat artifacts as data, checked against the SHA256SUMS digest the job that built them reported.
- Signing credentials are stored outside the repository and fetched via GitHub OIDC only inside the step that uses them (`.github/release/with-secrets.sh`), never exported into `$GITHUB_ENV`.
- The `release` environment holds only non-secret identifiers (`AZURE_*` and Apple notary IDs); repository and environment secrets stay empty.
- The release service authorizes publishes via GitHub OIDC restricted to `anomalyco/opencode`, `.github/workflows/release.yml`, `refs/heads/dev`, and the `release` environment (wired as part of the unified Rune desktop release pipeline).
- Changes to `.github/` require code-owner approval (`.github/CODEOWNERS`).
- PR builds are never signed with release credentials. Their macOS app is ad-hoc signed.
