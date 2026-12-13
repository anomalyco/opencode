# OpenCode Update

The update Worker serves all selected artifacts for a channel.

```sh
curl 'https://opencode.ai/update/api/latest'
curl 'https://opencode.ai/update/api/latest/cli'
curl 'https://opencode.ai/update/api/latest/cli/npm'
```

The Worker serves only `opencode.ai/update/*`; any other host or path returns 404.

## Desktop update feeds

Electron updater manifests are available at `/api/<channel>/desktop/<distribution>/<filename>`:

```sh
curl 'https://opencode.ai/update/api/beta/desktop/opencode/latest-mac.yml'
```

Use `latest.yml` for Windows, `latest-mac.yml` for macOS, `latest-linux.yml` for Linux x64,
and `latest-linux-arm64.yml` for Linux ARM64. The distribution selects the stored download
URLs (`opencode` or `github`). Each manifest includes the selected artifact's version,
file URLs, SHA-512 checksums, sizes, and release date. Existing minimum-version selection
and `current`/User-Agent handling also apply to these feeds.

## Channel rollouts

Set each channel's rollout duration in hours on the admin page. All channels default
to `0` (immediate); fractional hours are supported. For example, `6` makes a release
available to roughly half of IPs after three hours and all IPs after six hours.

Eligibility uses the original publication time (`time_created`) and a SHA-256 hash
of the channel and Cloudflare's `CF-Connecting-IP`. Each IP keeps the same rollout
position across releases in that channel. Requests without this header wait for
the full duration. The retired `next` channel is not configurable; `/api/next`
remains a compatibility alias for `/api/beta`, including its rollout settings.

Until the active release is eligible, callers receive the newest eligible artifact
published before it, for the same name and distribution. This also handles overlapping
rollouts. Earlier inactive releases can be fallbacks, including manually deactivated
releases; releases newer than the active release cannot. If no eligible artifact
exists, it is omitted from listings and individual artifact requests return 404.

Minimum releases bypass rollout for clients that need them, and identified clients
are not sent a fallback below their configured minimum. Standalone engines
(`browser-engine` and `office-engine`) are also exempt from time-ramp rollout and
always serve the active release immediately. Rollout applies to all other JSON
endpoints and desktop manifests. Responses, including unavailable artifacts, are not cached.

Each channel also configures an integer desktop `staging_percentage` (`0`–`100`, default
`100`). When below `100`, desktop YAML feeds (`latest*.yml`) emit `stagingPercentage`
for `electron-updater`; at `100`, `stagingPercentage` is omitted so every machine UUID
is eligible. `staging_percentage` does not affect 3-segment JSON endpoints or 4-segment
direct file 302 redirects, but the channel time ramp (`duration_hours`) still applies to
both routes (except for `browser-engine` and `office-engine`). Set `duration_hours = 0`
when direct website downloads must immediately serve the active release.

Each Worker isolate caches `channel_rollout` reads for 60 seconds. Saving rollout changes
invalidates the handling isolate immediately, and other edge isolates pick up the update
within 60 seconds (including a `0%` desktop halt). Before activating a staged desktop
release, set `staging_percentage` (and `duration_hours = 0` if website downloads must be
immediate) and wait at least 60 seconds for all isolates to refresh. Manual activation uses
the original publication time too; set `duration_hours = 0` to make it immediate.
Apply the `0004_channel_rollout.sql` and `0006_staging_percentage.sql` migrations before deploying.

## Minimum releases

Each `latest` name/distribution can mark one retained artifact as `minimum`, independently
of its `active` artifact. Set or clear it from the admin page. Publishing a new active
release preserves the minimum marker. Preview build numbers reset, so `dev` and `beta`
cannot set a minimum and lookups ignore any existing preview minimum; the admin page
still lets you clear one.

Clients send their running version as `?current=<version>` and use the default
`User-Agent: opencode/<channel>/<version>/(cli|desktop)`. When `current` is absent, the service
parses that User-Agent or the older `opencode/<version>` format.
The caller's channel comes from the default User-Agent, or from a preview version
such as `0.0.0-beta-18955` when that channel is absent. If an identified caller channel
differs from the requested channel, the service serves the active release without
applying the minimum. Historical `next` and `beta` count as the same channel.
A caller below the minimum receives that exact
artifact; callers at or above it receive the active artifact. An unparseable caller
version receives the minimum. Requests with neither version source receive the active
artifact. All three public API paths apply the same selection and use `Cache-Control:
no-store` because responses can depend on the User-Agent.

Version comparison uses semver, normalizing preview run numbers to numeric prerelease
identifiers and historical `next` versions to `beta`. The retired `/api/next`
channel transparently resolves to `beta` for older clients.

Choose a minimum that older clients can install and that can itself consume the active
release. For the CLI package migration, retain a package-aware release published as
`@opencode-ai/cli` as the minimum before activating releases under `@opencode/cli`.

The admin pages are protected by the `update-admin-production` Cloudflare Access application
on `opencode.ai/update/admin*`. The Worker also verifies the Access JWT
(`Cf-Access-Jwt-Assertion` or the `CF_Authorization` cookie) against that application's
audience on every admin route and returns 403 without a valid one. Admin mutations log
the authenticated email.

The Worker has `workers_dev` and preview URLs disabled; it is exposed only through the
`/update` routes.

## Request logging

Every request reaching the Worker emits an unsampled event at request start to the shared production
Cloudflare lake stream through the `EVENTS` Pipelines binding. Events use
`source: "update"`, `type: "request"`, an ISO `timestamp`, and a `payload` containing
the method, path, `useragent`, `ip` (from Cloudflare's `CF-Connecting-IP` header),
country, and Cloudflare colo. The path is recorded without the `/update` prefix. Query strings, request bodies, cookies, and authorization
headers are not included. Response status and duration are not recorded.

Delivery runs in `waitUntil` without delaying the response. Delivery failures are
logged but do not fail requests or retry; this is not lossless audit logging.
Requests blocked before reaching the Worker are not recorded.

The stream ID in `wrangler.jsonc` comes from the `lake.stream` output of the
`anomalyco/platform/production` Pulumi stack. Update the binding if that stream is
replaced. The stream is shared across release channels because the update service
has a single public deployment.

## Publishing

The release workflow also registers direct binary downloads with distribution
`opencode`, after uploading every file to the public files bucket:

```sh
curl 'https://opencode.ai/update/api/dev/cli/opencode'
curl 'https://opencode.ai/update/api/dev/cli-node/opencode'
curl 'https://opencode.ai/update/api/latest/desktop/opencode'
```

`metadata.files` maps each filename to its direct
`https://opencode.ai/files/bin/<version>/<filename>` URL, SHA-256 checksum, and
byte size. Desktop records additionally contain `metadata.manifests`, with
the CDN URLs and SHA-512 checksums computed from the final signed files. Existing `npm`,
`github`, and `aur` distributions are published independently.

GitHub Actions publishes artifacts through `POST https://opencode.ai/update/api/publish`
using a short-lived OIDC token with audience `https://update.opencode.ai` (an identifier only;
that hostname is not served). The Worker accepts only tokens signed by
GitHub for repository ID `975734319`, owner ID `66570915`, `.github/workflows/release.yml`
and environment `release`. Pushes to `dev` may publish only to `dev`; only a
`workflow_dispatch` on `dev` (a versioned release) may publish to `latest`—except
`browser-engine` and `office-engine`, which may also publish to `latest` on `schedule`
from `dev`—and `beta` publishes only to `beta`.

Apply migrations and deploy from this directory:

```sh
bun run db:migrate
bun run deploy
```
