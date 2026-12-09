# Testing

## When to add a test, and when not to

Read this before writing a test. Tests are not free: each one is typechecked,
run on every PR that reaches its package, and has to be kept passing by
whoever changes the code next. On 2026-11-12 the repo held 5,700 test files
(1.7M lines), and 285 mounted-DOM files in `freebuff/web` took 590s of that
suite's 820s while guarding almost nothing that had ever been an incident.
They were cut. Do not grow them back.

**The bar: a test earns its place only if its failure would mean a real
incident.** Ask "if this assertion went red in prod instead of CI, would
someone have to be told?" If the honest answer is "someone would notice a
slightly different screen and fix it", do not write the test.

Write a test for:

- **Money**: billing, credits, quotas, ad spend, payouts, refunds, pricing.
- **Access**: auth, sign-in, permissions, bans, rate limits, free-mode gates.
- **Data loss or corruption**: drafts, messages, files, git state, migrations,
  anything that deletes, or that sends twice or to the wrong place.
- **Security**: sandbox and containment, consent, secrets or private code
  reaching a published or client bundle, the DB access boundary.
- **Contracts with something we cannot redeploy together**: the wire format
  between a shipped CLI, SDK or Desktop build and the server, a provider API,
  a persisted row or file format.
- **Logic with real branching**: parsers, reducers, state machines, selection
  and ranking, retries and concurrency. Test the pure function directly.
- **A bug that reached users**, as one test at the lowest level that
  reproduces it. Not a suite, and not for a cosmetic bug.

Do not write a test for:

- **How the UI looks or is arranged**: position, order, size, spacing,
  colour, contrast, class names, CSS rules, icons, DOM structure, which
  element wraps which, animation, scroll offsets, popover placement.
- **Static copy**: labels, tooltips, placeholder and empty-state text.
- **Presentational wiring**: "renders X when prop Y is set", "shows the
  spinner while loading", "the button is disabled when the field is empty".
  Verify these once in the preview or the growth lab when you make the change.
- **Source text**: a test that reads a `.ts`, `.tsx` or `.css` file and
  matches strings in it. It breaks on every refactor and proves nothing about
  behaviour. The exception is a guard for an incident class above (a secret in
  a published folder, a write opened on the wrong database lane), and its
  header must name the incident.
- **Markup snapshots.**
- **Mocks talking to themselves**: asserting that a mock was called the way
  the test set it up, with no logic of ours in between.
- **What the typechecker already proves**: shapes, required props, exhaustive
  switches, constants equal to themselves.
- **Admin-only pages and internal dashboards** rendering their tables.
- **A second copy** of coverage that exists one level down. If the reducer is
  tested, do not also mount the component to watch it call the reducer.

Rules of thumb:

- **Put the logic where it is cheap to test.** Pull the decision out of the
  component into a pure function and test that. A mounted-React test costs
  100 to 1000 times a function test (a jsdom per file, seconds each) and fails
  for reasons unrelated to the change.
- **A mounted-DOM test (`*.dom.test.tsx`) is a last resort**, for a critical
  flow (sending, stopping, sign-in, paying) that cannot be reached any other
  way. One file per flow, not one per component.
- **A change to how something looks needs no new test and may delete one.** If
  an existing test fails only because an element moved or copy changed, delete
  that assertion rather than updating it.
- **No test over a second without a reason** in its header. Real sleeps,
  spawned processes and whole-repo scans belong in an integration or smoke
  lane, if anywhere.
- **Fewer, not more, when fixing a bug.** One failing-then-passing case. Do
  not add the six neighbouring cases "for completeness".
- **Deleting a test is a normal change.** Say which and why in the PR body,
  and lower the floor in `.github/test-baselines.json` ("The CI guard against
  disappearing tests" below).

A PR that only changes UI appearance, copy, docs or admin pages should usually
add zero tests. Reviewers: ask for a test to be removed as readily as you ask
for one to be added.

## How to write the ones that are worth it

- Prefer dependency injection over module mocking; define contracts in `common/src/types/contracts/`.
- Use `spyOn()` only for globals / legacy seams.
- Avoid `mock.module()` for functions; use `@codebuff/common/testing/mock-modules.ts` helpers for constants only. A module mock lasts for the rest of the `bun test` process, and `mock.restore()` does not undo it (see "the FILE ORDER").
- A property-based test (`fast-check`, a devDependency of the package that uses it) runs in the unit lane on a fixed `seed` only, with a modest `numRuns`, both named constants, so it fails the same way on every run; the `fc.interruptAfterTimeLimit` plugin with `failOnInterrupt` keeps a cut-short run from passing. Copy `packages/billing/src/__tests__/cpc-daily-cap.property.test.ts`.

CLI hook testing note: React 19 + Bun + RTL `renderHook()` is unreliable; prefer integration tests via components for hook behavior.

## Test env must come from a fixture, not the developer's `.env`

`@codebuff/common`'s `env.ts` validates the `NEXT_PUBLIC_*` vars at **import** time and throws, and Bun loads `.env` files from the process cwd — so a package-local `bun test` sees none of the repo-root env even when the root run is green. A whole test file then dies with `Invalid environment configuration` before a single test runs, which bun reports as an unhandled error rather than a failure, so the suite silently stops covering that file.

Every package must therefore have a `bunfig.toml` preloading `sdk/test/setup-env.ts` — the one shared fixture, which supplies placeholder values for every var the schemas require. This is not just a local-dev nicety: CI runs `cd <package> && bun test`, i.e. exactly the package-local mode. Placeholders only — tests must never need real credentials, so `bun test` means the same thing in a fresh worktree and in a provisioned checkout.

The unit-test matrix therefore never loads Infisical, and neither does `flake-hunt.yml`, which runs the same suites in the same job environment. This is a correctness boundary, not merely a secrets optimization: production rollout switches are mutable operational state, so importing them makes unrelated commits fail as soon as an operator changes a flag. Tests for non-default modes must set the specific variable in the test or inject the mode explicitly. Secret-bearing integration jobs remain separate.

The shared preload deletes `FREEBUFF_ADS_SLACK_WEBHOOK_URL`, including when
integration CI or a local shell supplies it. Campaign fixtures otherwise send
real review notifications to `#ads-notifs` on every suite run and retry. The
Slack sender also refuses its default transport whenever `NODE_ENV`, `BUN_ENV`
or `NEXT_PUBLIC_CB_ENVIRONMENT` is `test`. Notification tests inject `fetchImpl`
or `postMessage`; the production webhook stays configured for real submissions.

The same rule covers generated inputs. `cli/src/agents/bundled-agents.generated.ts` is gitignored, and importing it at module scope wiped 17 files (~371 tests) in a fresh worktree; `cli/test/setup-agents-artifact.ts` now builds it on demand instead of relying on everyone knowing to run `bun run prebuild:agents`.

A file a preload generates has one more trap. `bun test` given bare file names (CI and `bun run test` pass them that way) scans the tree for test files before any preload runs, and caches each directory's listing. In a fresh checkout `freebuff/web`'s gitignored `desktop-ui.generated.css` is written after that scan, so an import through a tsconfig alias (`@/design-system/...`) threw "Cannot find module" while relative imports found the file. Only the runner's file order decided whether a relative importer ran first, so it read as a flake (`test-freebuff/web (1/3)`, 2026-11-27). `test/setup-desktop-ui-css.ts` now imports the file once by its path after writing it.

That crash did the real damage through the shared jsdom. A mounted suite that throws at import never releases its `installJsdom()` reference, so the DOM stays installed for the rest of the process. That alone slows every later mounted file, since each one's leftovers stay in the document (`workspace-queue.dom.test.tsx` took 44–64s instead of 18s, and its Doc highlight case timed out). A later file that deleted the `window` or `localStorage` it had stubbed, instead of restoring what it found, then removed that DOM's globals, and every mounted suite after it failed: about 350 `localStorage is not defined` and `window.event` failures from one import error. In `freebuff/web`, stub browser globals with `restoreGlobalsAfterEach` (`test/support/globals.ts`). When the reds run to hundreds, read the first `Unhandled error between tests` above them.

Tests that need a **service** rather than a variable should skip cleanly and say why, but never in CI. `@codebuff/internal/testing/test-db` probes Postgres once, skips the DB suites locally with the docker command to fix it, and throws when `CODEBUFF_GITHUB_ACTIONS=true` — otherwise a broken CI service container would read as a pass. Gate on **reachability**, never on `!process.env.DATABASE_URL`: the fixtures supply a placeholder URL, so presence stopped meaning availability.

A unit test that leaks a database call gets the same answer locally as in CI. `test/setup-db-leak-guard.ts`, the first preload in the bunfig of every package whose tests can reach Postgres (the root, `web`, `freebuff/web`, `packages/{internal,billing,auth,jobs}`, and `scripts`, which preloads nothing else), answers CI's `must-not-reach-a-database` URLs with an instant Postgres error that names the leak. When none of `DATABASE_URL`, `DIRECT_DATABASE_URL` and `SCRIPTS_DATABASE_URL` is set, it supplies that URL itself. Without it, a local run fell through to `setup-env.ts`'s localhost placeholder, where postgres-js's reconnect backoff let a swallowed leak time out some later test (2026-10-13). It must stay ahead of `setup-env.ts` in those lists, and `scripts/__tests__/db-leak-guard.test.ts` fails if it does not. Set any of the three, as an integration run does, and it leaves them all alone. `probeTestDb` reports the sentinel as unreachable without connecting, so integration files skip without tripping the guard.

Tests that spawn a server child should race readiness against `proc.exited` and report the child's captured output (see `freebuff-desktop/test/launch-bootstrap.smoke.test.ts`). Polling a dead port surfaces only as "a hook timed out", which names neither the cause nor the process that failed.

### The CI guard against disappearing tests

CI does not run `bun test` directly — it goes through `scripts/ci/test-with-guard.ts`, which fails the build on any of:

1. any error outside a test body — an `Unhandled error between tests` marker (a file that crashed at import) or a non-zero `N errors` in bun's summary,
2. a test or file count **below** the baseline in `.github/test-baselines.json`, including the degenerate case where the caller's glob selects **no files at all** (a renamed directory would otherwise print "no tests found" and pass).

Growth never fails the build, so adding tests needs no baseline change; the guard just notes the baseline is stale. Deleting tests on purpose means re-recording: re-run the job's command with `--update`.

**Refresh the baselines periodically, and act on the "stale" line.** Because growth never fails, a baseline nobody touches quietly becomes a floor far below reality — which is a guard that no longer guards. When this rot was first measured, `freebuff-desktop` was recorded at 971 tests while actually running 1278, so **307 tests could have stopped running and CI would have stayed green** (393 across all suites). Re-record from a real CI run, not locally.

Expect to do it more than once. Desktop moved 1278 → 1282 → 1339 over the two days it took to land that refresh, so on an active package the floor starts sliding immediately. That is fine — a floor 50 tests low still catches the failure this exists for, which is a suite losing *hundreds* at once. It is a floor 300 low that is worthless. Treat the "stale" line as a nudge, not an emergency.

A suite that selects **no files and has no baseline** is not a failure — it can legitimately have no tests yet — but it now emits a `Suite ran no tests` warning annotation rather than passing in silence. `test:.agents`, `test-integration:common` and `test-integration:packages/agent-runtime` sat in that state on every run until they were dropped from `ci.yml`, along with the `test:files*` scripts that existed only for them. Adding a first test there now fails `check-test-coverage` until the package is listed in a matrix again, so it cannot go unrun silently. When the warning fires, either give the suite tests or drop it, but decide rather than letting it read as green.

**A skipped suite and a running suite do not report the same total.** Skipped tests are counted, so it is tempting to assume a baseline recorded locally transfers to CI — it does not when a whole `describe` is skipped. Measured on the billing DB suites: each skipped file reported exactly **two more** than it did when it ran (47 vs 41 across three files), and the guard duly failed a healthy CI run. So a baseline for a suite that skips locally but runs in CI — anything DB-backed — must be taken from a real CI run. Read the observed counts out of the job log and write them into `.github/test-baselines.json`.

Re-record in a CI-equivalent state, which means running `cd sdk && bun run build` first. A few cli tests register a placeholder test *only when* `sdk/dist` is missing, so a baseline seeded without it is inflated and the guard then fails a perfectly healthy CI run. (The guard caught exactly this while being built.)

This exists because every check bun gives you is blind to the failure mode that actually happened here three times: a file stops contributing tests and the summary still reads as mostly-green.

**`[test].exclude` in `bunfig.toml` does nothing on bun 1.3.14.** Verified by pointing it at an ordinary test file, which still ran. That is why the repo-root `exclude` does not keep `*.integration.test.*` out of a root run, and why CI filters them with `find ... ! -name '*.integration.test.ts'`. Gate on a runtime condition instead of trusting the key.

**Never hand a bare postgres.js query to `expect(...).rejects`.** A query is lazy: it runs only when something calls its `.then()`, and bun 1.3.14's `.rejects` never does, so the test waits forever. The per-test timeout does not fire either, so the whole job runs until its 15-minute step timeout. On 2026-09-30, `region-verifier-runs.integration.test.ts` hung `test-integration-packages/internal` this way on every PR until #4595. Await the query inside a function and assert on what it throws (see that test's `rejects` helper), or use ``expect((async () => await client`...`)()).rejects``.

## Verifying a user-facing flow end to end: the growth lab

When a unit test or the browser preview cannot show a change — a complex Desktop
change, signup or onboarding, a referral or experiment arm, a country's tier, a real
turn — run it in the growth lab (`bun lab`, [`growth-lab.md`](./growth-lab.md)): a
private stack from your checkout where personas sign up as brand-new users and
screenshots and video come back as proof.

Which change runs locally against a staging slot (the workspace page, Desktop,
the CLI) and which needs a slot deploy is
[Choosing where to test](./staging-environments.md#choosing-where-to-test).

## Cloud Agent smoke test (no credentials)

A Cloud Agent — or any checkout without Infisical — can confirm the workspace can run a package-local unit test from the placeholder fixture alone. This is one file in `@codebuff/internal`. A pass does not validate the rest of the application, CI, or production runtime.

The repo pins Bun **1.3.14** (`.bun-version`, `package.json` `engines.bun` / `packageManager`) and Node **24.21.0** (`.node-version`, which Render applies to every repo-root service; only `web` runs on Node, the rest start Bun). The smoke test runs under Bun, not Node. If the VM has no Bun, install that pin from the official installer without changing tracked runtime files:

```bash
curl -fsSL https://bun.sh/install | bash -s "bun-v1.3.14"
```

Do not use the repo `.bin/bun` wrapper for this. `.envrc` puts `.bin` first on `PATH`, and the wrapper tries Infisical; with `.env.example` present and no `.env.local` it exits 1 before invoking the real binary.

Resolve the installed Bun **before** `.envrc` prepends `.bin`. If bun is already on `PATH` (mise, a system package, a prior install), capture that path. Use `$HOME/.bun/bin/bun` only when you just ran the official installer above.

```bash
# Before direnv / .envrc, if bun is already installed:
REAL_BUN="$(command -v bun)"
# Only after the official installer, if bun was missing:
# REAL_BUN="$HOME/.bun/bin/bun"

cd packages/internal
"$REAL_BUN" test src/ad-targeting/__tests__/iso-3166-alpha2.test.ts
```

`bun install` is not required for this file. The package `bunfig.toml` preloads `sdk/test/setup-env.ts`. Expect 3 passing tests.

## The production-runtime smoke in `build-web`

Everything else in CI runs under Bun. Production `web` runs under Node (the AWS
ECS `backend` image's `NODE_VERSION` in `infra/aws-compute/docker/Dockerfile`,
kept in step with `.node-version`, which CI and Render's fallback `web` read), and
the two disagree on which JS built-ins exist: on 2026-09-11 a
`Promise.withResolvers()` in the completions handler was green everywhere and
threw on every request in production (#3218). `scripts/check-node-runtime-apis.ts`
catches the known names; `web/scripts/prod-smoke.ts` catches the class. After
the Next build, `build-web` starts `next start` on the pinned Node against a
migrated Postgres container and drives one real client journey — session
admission, agent-run start, a streamed chat completion — with every external
HTTP call stubbed. A request that cannot complete end to end fails the job.

Both smokes are thin: `packages/internal/src/prod-smoke/harness.ts` owns the
loopback-only database guard, the Bun-shim refusal, the seeded fixture (ad-data
lifecycle row, user, session), staging a build outside the repo, the server
spawn with log relay, `/api/healthz` polling with the optional runner gate, the
authenticated request helper and teardown; `upstream-stub.cjs` beside it is the
one table of stubbed upstream endpoints. An app's `scripts/prod-smoke.ts`
supplies only its port, launch command, environment, auth header and journey. The `web` Render service deploys
manually, so this makes `main` red before someone deploys it rather than
blocking the deploy itself.

Run it locally after `bun run build` in `web/` with `DATABASE_URL` pointing at
a loopback Postgres that has the migrations applied (the script seeds rows, so
it refuses any other host):

```bash
cd web && DATABASE_URL=postgresql://postgres:postgres@127.0.0.1:5432/testdb bun run smoke:prod
```

`build-freebuff-web` has the same gate for the builder app,
`freebuff/web/scripts/prod-smoke.ts`, and it matters more there: `freebuff-web`
auto-deploys from `main`. Two differences. The pin is that service's own
`freebuff/web/.node-version`, not the repo root's, because Render applies the
root file to every service and a root pin meant for `web` moved freebuff-web
from 22.x to 20.15.1 on 2026-09-13, breaking its build on a Node 20 flag while
CI stayed green; the job now installs that Node _before_ the compile, since the
app's build script runs `node` itself. And the journey is a chat turn behind a
seeded database session cookie rather than an API-key completion, because that
is the path that `import()`s `@codebuff/sdk` out of the standalone tree at
request time and runs the agent in-process; the SDK's calls to the backend
(`/api/v1/me`, the run ledger, the model) all land in the stub's table.
Hiding `@codebuff/sdk` from the standalone tree makes it fail, which is the
proof that it exercises what the build's import check only approximates. The
embedded agent runner is made _required_ (as on a deployed instance) with
placeholder Convex credentials, so a runner that cannot boot is a 503 from
`/api/healthz` and a fast red rather than a warning; note that Next polyfills
`WebSocket` on its server, so the runner's "Node >= 22 required" bail does not
fire on Node 20 under this app — a Node downgrade is caught by building and
smoking on the pinned version, not by that check.

```bash
cd freebuff/web && DATABASE_URL=postgresql://postgres:postgres@127.0.0.1:5432/testdb bun run smoke:prod
```

## What CI actually spends its time on

`ci.yml` is one flat fan-out: `typecheck`, `build-web`, and three test matrices,
with **no `needs:` edges between them** (all of them wait only on the short
`changes` job, below). Before that, every test job waited on a
combined `build-and-check` gate, and measuring a run showed how badly that
misread the cost:

| | before | after |
|---|---|---|
| **Total run** | **10m40s** | **5m29s** |
| the gate / its replacements | `build-and-check` **441s** | `typecheck` 326s ‖ `build-web` 194s |
| web build's own compile | 330s (`in 5.5min`) | **73s** |
| all test jobs' `bun test` steps, added together | 184s | **110s** |
| `test-common`'s actual test run | **1s** (after 55s of setup) | 1s |

The gate was ~70% of the run, and the thing it gated took under two minutes of
real work. Nothing a test imports is produced by the typecheck or the Next
build, so the edges bought nothing.

Splitting typecheck from the web build was worth more than un-gating: the Next
compile went 330s → 73s purely by not sharing two cores with tsc. Note what did
**not** change — Next still logs `using 1 worker` for page-data collection and
static generation, before and after. On a 2-vCPU runner it always will. The win
came from the webpack compile phase, not from more workers; don't chase the
worker count.

The corollary for anyone optimizing this: **individual tests are not the
problem, and deleting them will not help.** Per-job setup (dependency-cache
restore, SDK build) costs far more than the tests in almost every job.

### Typecheck runs in lanes

`bun --filter='*' run typecheck` scheduled `@codebuff/freebuff-web` last: it did
not start until 114s into a 227s step, then ran ~113s alone while all 17 other
packages had finished and the runner idled on one tsc. So the typecheck job is a
matrix over *lanes* — `freebuff-web` gets its own runner, `rest` takes the other
17 — defined in `scripts/ci/typecheck-lanes.ts`.

Within a lane the script starts each package's `typecheck` itself, heaviest
first, as many at once as the runner's CPUs and memory allow (4 GiB per tsc).
It does not use `bun --filter`, which runs scripts in workspace dependency
order: the only thing a typecheck needs from another package is the shared
declarations below, which the lane emits once before any package starts, yet
that order made `web` wait for internal, billing, auth and jobs and start ~160s
into the lane. `web` has its own lane too, with
internal, jobs, auth and billing, which it imports anyway: cold, `rest` was
~480s of one-at-a-time tsc work, ~255s of it in those five (COD-1899). Unlike
`rest`, which runs on any code change, the `web` lane runs only on PRs whose
files web's imports can reach.

`common` and `packages/internal` are type checked once, by their own
`typecheck`. Every other program reads them as declarations:
`scripts/emit-shared-dts.ts` emits their `.d.ts` into `common/.types/` and
`packages/internal/.types/` without checking (`--noCheck`, a few seconds cold),
and each consumer's `typecheck` script runs `tsc -p tsconfig.typecheck.json`,
which extends its `tsconfig.json` and references the two `tsconfig.dts.json`
projects. Each script runs the emit first; the root `bun run typecheck` and
`typecheck-lanes.ts` run it once and set `SHARED_DTS_READY=1` so the packages
skip it. Editors, Next and Bun still use `tsconfig.json` and the source.

Type checking runs on TypeScript 7 (`@typescript/native`, an alias of
`typescript@7.0.2`), which has no JS API. `typescript` stays at 6.0.3 for
everything that imports it (eslint, dts bundling, our own scripts) and for
builds that emit, which call `node_modules/typescript/bin/tsc` by path. Both
packages ship a `tsc`; `typecheck-lanes.ts` fails if a package's `tsc` is not 7.

`freebuff/web` is one program again, at `--checkers 1`: ~17,000 files, 43.6 s
cold and 7.8 GB RSS on `ubicloud-standard-4`, against 45.3 s and 13.8 GB at the
default 4 checkers (run 46548665223, 2026-11-30; one run each). At 2 checkers,
with build info, no change took 9.8 s and one-line edits 13-46 s. It replaced
24 slices on TypeScript 5.9 (315-436 s cold).

The root `bun run typecheck` (`scripts/typecheck-all.ts`, not used by CI)
schedules for a developer Mac: programs that read no shared declarations,
packages/internal's own check included, run during internal's ~5 s emit;
then `freebuff/web` at 3 checkers (its script's `--checkers 1` is overridden by
an appended flag, so a standalone run stays at 1) beside the small checks; and
`web` and `scripts` only after `freebuff/web` exits. The file's header
has the per-program time and memory table it is built from.

Membership lives in that script rather than in `ci.yml` because both obvious
ways to write it in YAML fail silently:

- **`--filter='*' --filter='!@codebuff/freebuff-web'` does not exclude
  anything.** bun 1.3.14 ignores the negation and runs all 18 packages
  (verified), so the `rest` lane would re-run the package it exists to hand off
  and the split would buy nothing while looking correct.
- **Listing the other 17 by hand** means a newly added package matches no lane
  and is typechecked by nobody — a green build with a hole in it.

So lanes are derived from the workspace at runtime and the derivation is
checked: every package with a `typecheck` script must land in exactly one lane
or the script exits 1. Adding a package needs no change; only moving one
between lanes does.

Everything else in that script exists to make the remaining ways it can quietly
check nothing loud. Each of these **exits 0** on its own:

- **A lane declared in the script but missing from `ci.yml`'s matrix.** Its
  packages leave `rest` and are then run by nobody, while every lane that *does*
  run still passes. This is why the step passes `--expect-lanes`: the two lists
  must match or the build fails. Keep them in sync when adding a lane.
- **A filter that matches nothing, next to filters that do.** Measured on bun
  1.3.14: `--filter=@codebuff/common --filter=@codebuff/nope` runs `common`,
  ignores the bad one and **exits 0**. A lone non-matching filter exits 1, so
  only the multi-package case is silent — which is exactly what `rest` is. The
  script therefore asserts every lane member actually reported a result.
  (Relatedly, write `--filter=NAME`; as separate argv entries the value does not
  bind and bun matches nothing at all.)
- **A lane naming a package** that was renamed or lost its `typecheck` script.
- **`Bun.Glob` skipping dot-directories.** Without `dot: true` the workspace
  scan finds 20 manifests instead of 21 and `.agents` silently leaves every
  lane.

**Beware retry-inflated numbers when you profile this.** The first pass at the
table above recorded `freebuff-desktop` at 130s, which was wrong: the job had
silently failed once (`Boundary result-checkpointed was not reached`, 69.55s)
and passed on attempt 2 (48.78s), and `nick-fields/retry` reported success. Read
bun's own `Ran N tests across M files [Xs]` line, not the step duration, and
grep the log for `Attempt N failed` before trusting any per-job figure.

Unit suites run **once**; integration suites retry and end with a step that
raises a `Flaky suite` warning when a retry rescued them.

The split is measured, not assumed. Across 100 CI runs / 2000 test-job instances
(2026-07-31 → 08-02) the retry rescued a unit suite **zero** times; both real
rescues were `test-integration-packages/internal`, i.e. a Postgres service
container. Retrying infrastructure is what a retry is for; retrying test logic
just moves the bill to whoever hits it next. Unit suites therefore used to keep
three attempts only to fail a pass-on-retry as "flaky", which meant a red unit
suite ran three times and could never come back green: on 2026-10-07 failing
`test-freebuff/web` jobs took 736s against 275s green. Since then a flaky unit
case fails on its first attempt like any other failure, and its `(fail)` line is
the last in the log. Tell "flaky" from "broken" locally with
`scripts/flake-hunt.ts`.

### `sdk/dist` is cached, not rebuilt per job

`./.github/actions/build-sdk` restores `sdk/dist` from a cache keyed on every
input the bundler reads (sdk sources/scripts/vendor, the workspace packages it
inlines via tsconfig `paths`, and `bun.lock`). It has **no `restore-keys`** on
purpose: a prefix match would hand back a dist built from different sources and
every downstream test would silently run against a stale SDK. A miss just costs
the ~18s build.

`freebuff/web`'s `prepare:workspace` shells out to that same SDK build, and it
was the tail of the typecheck job — freebuff/web finishes last, and spent its
first ~65s rebuilding what the job had already restored. It now honours
`SDK_ALREADY_BUILT`, which **only** CI's typecheck job sets, immediately after
`build-sdk` has run. Unset everywhere else, so local runs and Render deploys
still build normally. If you add a job that runs `freebuff/web`'s typecheck or
build, either let it rebuild or set the flag *after* `build-sdk` — never before.

### Small suites share a runner

Per-job setup (checkout, a cold `bun install`, the SDK cache) is about 45s on
Ubicloud and 65s with Postgres. In 40 runs measured on 2026-10-06, seventeen
unit suites took 0.8–1.0 min each as separate jobs, running about 25s of tests
between them. So `ci.yml`'s test matrices are lists of **lanes**, each running
one or more packages (`packages`) one after another. Every package still runs
under its own `test-with-guard` key and baseline, a lane reports every package
that failed rather than stopping at the first, and `check-test-coverage.ts`
reads the packages from the lanes. In the database lane, each package after
the first gets an empty database of its own (`scripts/ci/fresh-test-database.ts`).

Give a suite its own lane when its runtime is a real fraction of the critical
path (the big four: `freebuff/web`, `freebuff-desktop`, `web`, `cli`), and add
it to `small` otherwise. The Windows suites are one `test-windows` job for
the same reason (setup was 75–95% of each area), split into two matrix legs,
`process` and `bash`, once the suites alone outgrew the setup: as one leg it
ran every step in sequence for ~250s (COD-1870).

### Big suites are sharded

The opposite case: a suite too slow for one runner gets several lanes, one per
`shard: i/n`, each naming the same single package. `test-with-guard --shard i/n`
runs the files `scripts/ci/test-shard.ts` assigns to that shard and guards them
under the key `<key>#i/n`. Today the unit suites are `freebuff/web` at five
shards, `web` at three and `freebuff-desktop` at two, and the DB integration
suites are `web` at four, `packages/internal` at three and `freebuff/web` at
two (`ci.yml`, the `test` and `test-db-integration` matrices). The
`freebuff/web` unit shards are a job of their own, `test-freebuff-web`, which
does not wait on `changes`: each shard runs `affected-lanes.ts` itself and
skips its steps when the PR cannot reach the package (`ci.yml` has the
reasoning).

- **Assignment is a hash of the file's path** (FNV-1a over the path
  `test:files` prints, modulo n), unless the suite has measured times. Adding
  or deleting a file changes one shard's count and no other. A split by
  position in the sorted list would move files between shards on every
  addition, and a healthy shard could fall below its file floor.
- **A suite with times in `scripts/ci/test-timings.json` is packed by them**
  (today `test:freebuff/web` and the `packages/internal` and `freebuff/web`
  DB integration suites, `test-db-integration:<package>`): each listed file's median CI time, heaviest
  first onto the lightest shard. The packing reads the manifest, not the disk,
  so a new file is hashed and moves nothing else. Refresh it with
  `bun scripts/ci/update-test-timings.ts` (the last five green `main` runs) when
  the shards drift apart; that moves files between shards, so the same PR
  re-records the suite's shard floors from its CI run. A stale manifest costs
  balance, never coverage. Hand-pinning files was tried first (PR #12381) and
  did not converge: a file's time is close to stable, but one runner is up to
  20% faster than another, so one run's numbers mislead.
- **Each shard has its own baseline**, recorded from a CI log like any other
  (never `--update` locally). Changing n, or the hash, moves files between
  shards, so every shard of that package needs re-recording from the first CI
  run that has the change. `scripts/__tests__/test-shard.test.ts` pins two
  assignments so a hash change cannot happen by accident.
- **The shards must be one complete partition.** `check-test-coverage.ts`
  fails if a sharded package does not declare every index 1..n of one n exactly
  once, appears unsharded in the same job as well, or has a file that hashes to
  no declared shard or to two. Without that check, dropping the `2/2` lane would
  lose half the suite while every remaining lane passed.
- **Some files must share a shard.** `SHARD_TOGETHER` in `test-shard.ts`
  treats a listed directory or file as one unit (a suite is a guard key, so a
  package's unit and integration suites are separate). Giving the group a
  shard to itself was tried on 2026-11-11 (PR #10617) to even out web's DB
  shards, 92s and 267s: alone, the directory ran in ~140s, but
  `device-execution/execution.redis.integration.test.ts` then failed in 3 of
  5 attempts ("Device transport unavailable"), which it does not do with the
  rest of its shard around it. Find that dependency before trying again.
  web's DB suite (`test-db-integration:web`) is four shards.
  `SHARD_TOGETHER` lists `store.integration.test.ts` first, then
  `src/server/desktop-cloud/`, so the file is the whole of shard 3 and the
  rest of the directory is the whole of shard 4. The other files hash across
  shards 1 and 2. Split by file, `store.integration.test.ts` hung for 60s
  after `org-invite-store`, `storage` and `github` ran before it. It now runs
  in its own process, so it never shares one with workerd;
  `storage.integration.test.ts`, the file that starts workerd, stays with the
  rest of the directory. web's unit suite is not grouped: nothing there starts
  workerd in the test process. The Valkey lane (`test-valkey:web`,
  `valkey-lane.yml`) is two shards, and its one group is
  `store.integration.test.ts` alone on shard 2. Add a group only
  for a cross-file hazard you have reproduced, and fix the hazard where you can.
- **A new file order surfaces leaks.** Sharding's first CI run found two
  freebuff/web tests leaving a fake `window` behind (a later server render then
  threw on `window.location.href`) and a process-group test that read `/proc`
  before the killed process had finished exiting. Fix the leaking test; do
  not move files between shards to hide it.
- **Conditions that mean "this package" test `matrix.packages`**, not
  `matrix.lane`: a shard's lane is named `web (1/3)`, so `matrix.lane == 'web'`
  would quietly stop matching (and stop starting its Redis service).

Measured before sharding (8 green main runs, 2026-10-07; median job time):
`test-integration-web` 282s and `test-freebuff/web` 276s were the two slowest
jobs, with ~200s and ~225s of `bun test`. Per-file times from three of those
logs (the gap between consecutive file headers) split 102s/104s for
freebuff/web and, with desktop-cloud kept together, 78s/125s for web; web's
two slowest DB files (~33s and ~22s) land in different shards. With those two
split, `test-freebuff-desktop` (164–267s of tests on its pinned Bun, 255s
median job, 330s in the PR's run) was the slowest job, so it is split too,
96s/98s by per-file time.

A suite stays at two shards when a third would not shorten the run.
`freebuff-desktop` is still two. `freebuff/web`'s DB suite is two: one job
was 181–237s on 2026-11-29, and a third shard would save ~26s of tests for
another ~72s of setup (`ci.yml`). It went past two where one shard was the
long pole. `freebuff/web`'s unit suite is five (2026-12-03): a refreshed
manifest packs three shards to 171s of tests and four to 129s, and setup
outside the test step is about 50s, so five (103s of tests) is the count that
keeps the job under 180s. A sixth saves about 17s of tests. `web`'s unit
suite is three. Its DB suite is four, so
`store.integration.test.ts` and the rest of `src/server/desktop-cloud/` each
have a shard: on 2026-11-28 shard 2/2 spent 319s in the test step (run
46186419277), and as three shards the directory was the whole of shard 3 at
247s of tests (run 46190530104). `packages/internal`'s DB suite is three: one
job's test step ran 220s that day (run 46190530104), and two shards would
still leave ~214s jobs. Each extra shard costs a full job's setup (~50–70s
of runner time). On the
October runs above, runner pickup was the larger delay: up to ~350s before a
job started, which more concurrent jobs make no better.

### A pull request runs only the lanes it can reach

A small `changes` job runs `scripts/ci/affected-lanes.ts` on the PR's merge
commit, and every other job waits on it (the one `needs:` edge). It resolves
every file's imports and repo-path reads into a file-level graph, and a lane
runs when the PR touches its own packages or any file its tests, build or
typecheck can load. Shared config (lockfile, root tsconfig/bunfig, `ci.yml`,
`.github/actions/`, `scripts/ci/`, …), an unknown top-level path, or a failed
`changes` job runs everything; pushes to `main` always run everything, which is
the backstop for an edge the scanner misses.

- **Why did a lane run (or not)?** The `changes` job's step summary names the
  changed file that selected each lane. Locally:
  `bun scripts/ci/affected-lanes.ts --files <path>…`, and
  `AFFECTED_LANES_DEBUG=1` prints the import chain to each package.
- **A matrix row** is picked up from `ci.yml` by its `packages`; nothing to add.
  Shards share `packages`, so a lane's shards are selected together (and a
  shard with no selected file is then dropped; next bullet). In `test` and
  `test-db-integration` the rows are the JSON table inside the matrix's
  `include: ${{ fromJSON(needs.changes.outputs.…_matrix || '[…]') }}`: edit it
  there (no `}}` inside it). `changes` emits the selected rows, every key kept,
  so an unselected leg never starts a runner; a PR that selects none emits `[]`,
  which skips the job (an empty matrix is an error), and a failed `changes`
  emits nothing, so GitHub falls back to that table and every leg runs.
- **A new non-matrix job** that should be filtered needs an entry in
  `SINGLE_JOBS` in the script and its output in the `changes` job; a job with no
  `needs: changes` simply always runs.
- **Inside a selected suite, only the test files that reach the change run.**
  The same graph, walked backwards from each changed file through imports,
  whole-directory imports, test reads and deleted imports, gives the test
  entries that can load it. `changes` emits them as `test_files` (guard key ->
  paths as `test:files` prints them); ci.yml passes it to `test-with-guard.ts`
  as `AFFECTED_TEST_FILES` on `pull_request` only, and the guard runs just
  those files, skips the suite's file and test floors (a partial run cannot
  meet them; import crashes still fail), and passes a shard left with none. A
  sharded leg with none of its suite's files is dropped from the matrix
  (`emptyShards`). A suite runs whole whenever one changed file that selected
  its lane is a load config (`package.json`, `tsconfig*.json`, `bunfig.toml`,
  `.d.ts`), reaches a bunfig preload, or reaches none of the lane's tests (a
  migration, a dev script, a path a test builds at run time); a source file
  named but not imported by non-test code (tailwind's `content` globs) does not
  count as a dependent. Main, the merge path and any non-PR event never get the
  list, so they run and guard every whole suite.

### Known remaining cost

What is left on the critical path is not test time. `test-windows` used to
spend ~130s of its ~264s restoring the whole monorepo's `node_modules`; it now
installs only the workspaces its suites load (see "Windows installs" below).
Typecheck is three lanes, `rest`, `web` and `freebuff-web` (see "Typecheck
runs in lanes"). `web` left `rest` because a cold `rest` was ~480s of
one-at-a-time `tsc` (COD-1899). `typecheck-freebuff-web` was 24 slices: 5-7
min cold, 2-4 min with build info and no source change, the latter nearly all
spent building each slice's program. `build-freebuff-web`'s
~110s Turbopack compile now starts from the previous run's persistent cache
(next section).

Measure test time on CI, not locally. freebuff-desktop's
`src/app/thread-engine.test.ts` once took ~101s on an M-series Mac against
~54s for the entire desktop suite on a runner, so local timings will send you
after the wrong thing.

### Cold Bun installs beat the dependency cache on Ubicloud

Do not cache `node_modules` on the Linux jobs. The first full CI run after the
Ubicloud migration gave a natural cold-cache comparison across all 31 Linux
jobs: cache lookup plus `bun install --frozen-lockfile` took 802 runner-seconds
in total, with a 26.0s median per job. The next three runs restored the same
1.185 GB archive and took 1,038–1,080 runner-seconds for restore plus install,
with 32.9–34.1s medians. A warm cache was therefore about 7–8s slower per job
and cost roughly four extra runner-minutes per full CI run.

The smaller observations agree with the full matrix. The since-deleted
Migration CI installed cold in 23s, while its warm restores took 18–41s. The abuse sweep installed in
17s on a miss and then spent another 24s compressing and saving the cache.
`setup-project` consequently skips dependency caching on Linux, and standalone
Ubicloud workflows use that action instead of carrying their own cache blocks.
The Windows and macOS cache remains until those runners have their own cold/warm
comparison; this measurement says nothing about their install performance.

### Windows installs

Measured on `windows-latest` on 2026-10-07 (Bun 1.4.2, Defender already off):

| Install | Time |
| --- | --- |
| `setup-project`, warm 1.05 GB cache (278k files) | ~110s restore, 95s of it tar unpacking, + 5s install |
| Whole monorepo, cold, Bun cache on its default C: | 647s |
| Whole monorepo, cold, Bun cache on D: | 187s |
| `test-windows`'s workspaces only, cold, cache on D: | 36–54s |
| The same, warm 400 MB cache (~51k files) | 24–27s restore + 5–7s install |

Two separate costs. File count dominates a restore, so `test-windows` installs
with `bun install --filter` for the workspaces its suites load. And the
checkout is on D: while Bun's install cache defaults to C:, so every package
is copied across volumes; pointing `BUN_INSTALL_CACHE_DIR` at `runner.temp`
(on D:) cut a cold install 3–4x. Every other Windows job still uses
`setup-project`, which leaves the cache on C:, so its cold path (a lockfile
change) is the 647s row.

Keep the caches whose transfer cost is materially smaller than the work they
avoid. `sdk/dist` is a roughly 17 MB restore instead of an ~18s build.
`build-freebuff-web` keeps Turbopack's persistent build cache
(`turbopackFileSystemCacheForBuild`, on only on GitHub Actions: off on Render,
where the download cost more than the compile it saved, and in the AWS image
builds, which never keep it): `scripts/render-next-cache.mjs` stashes `.next/cache` in `$RUNNER_TEMP`
on GitHub Actions instead of letting the postbuild prune delete it, and main's
runs save it under a key scoped to `bun.lock` and `next.config.mjs`; pull
requests restore main's newest. The archive is ~1 GB (1.4 GB unpacked).
Measured 2026-10-07 on two runs of #5845: the compile went from 112s cold to
56s warm and the build step from 169s to 86s, against ~16s to restore and ~18s
to save. Past 5 GiB the cache is dropped and a marker file is stashed in its
place: that tiny entry becomes the newest under the key prefix, `restore`
deletes it and the next run builds cold and saves a fresh cache. (Dropping
without a marker saved nothing, so every run kept restoring the last entry
under the cap and outgrowing it again.)
`build-web` has no Next cache: web turns the persistent cache off in
`web/next.config.mjs` because its cold compile is ~30s. `oven-sh/setup-bun`'s
own small runtime cache is independent of dependency installation and also
remains enabled.

## CLI tmux Testing

For testing CLI behavior via tmux, use the helper scripts in `scripts/tmux/`. These handle bracketed paste mode and session logging automatically. Session data is saved to `debug/tmux-sessions/` in YAML format and can be viewed with `bun scripts/tmux/tmux-viewer/index.tsx`. See `scripts/tmux/README.md` for details.

Useful workflow for agents:

```bash
# Start the dev CLI in a detached tmux session.
SESSION=$(./scripts/tmux/tmux-cli.sh start --name cli-check -w 160 -h 40 --wait 6)

# Capture the initial screen. Captures are written to debug/tmux-sessions/$SESSION/.
./scripts/tmux/tmux-cli.sh capture "$SESSION" --label initial

# Send a prompt. The helper uses bracketed paste so text is not dropped.
./scripts/tmux/tmux-cli.sh send "$SESSION" "Search for getAgentBaseName and report what you find" --wait-idle 4

# Capture after the run, then inspect the saved capture text.
./scripts/tmux/tmux-cli.sh capture "$SESSION" --label after-search --wait 2

# Clean up when finished.
./scripts/tmux/tmux-cli.sh stop "$SESSION"
```

If a change can be verified with a small local harness instead of a live model-backed CLI run, run that harness inside tmux too. This still checks terminal rendering and produces a capture:

```bash
SESSION=$(./scripts/tmux/tmux-cli.sh start \
  --name render-check \
  -w 160 -h 20 \
  --wait 1 \
  --command "bun .context/my-render-check.tsx")

./scripts/tmux/tmux-cli.sh capture "$SESSION" --label rendered
./scripts/tmux/tmux-cli.sh stop "$SESSION"
```

When verifying UI output, prefer checking the saved capture file for concrete strings that should and should not appear. For example, after expanding a code-searcher agent, check that the capture shows the search summary but not raw structured payload keys like `results:` or `stdout:`.

## Confirming a suspected flake

CI runs a failing test job up to three times (`nick-fields/retry` in `ci.yml`).
A unit suite that only passes on a later attempt now fails the build; an
integration one still passes with a warning. Either way the interesting question
is the same one, and CI cannot answer it: **CI never applies contention.** Each
package's suite gets its own runner, so the shared-state flakes live below its
resolution entirely. When a suite fails on a busy machine and passes on a quiet
one, the
temptation is to call it the machine's fault. Don't: **load is not a cause, it
is a magnifier.** What it magnifies are real defects that a single run on an
idle laptop cannot show.

`scripts/flake-hunt.ts` reproduces those conditions deliberately — N rounds,
each running the suite several times *simultaneously* while CPU busy-loops
compete for the cores — and names every test that fails.

```bash
# The default hunt: 3 rounds x 2 overlapping runs of the desktop suite, on the
# Bun that suite is tested on (see below).
bunx bun@$(cat freebuff-desktop/.bun-version) scripts/flake-hunt.ts

# Harder, and on a different package.
bun scripts/flake-hunt.ts --dir cli --rounds 5 --concurrency 3 --hogs 8

# Interrogate one suspect file: cheap enough to run 10 times.
bunx bun@$(cat freebuff-desktop/.bun-version) scripts/flake-hunt.ts \
  --cmd "bun test test/launch-bootstrap.smoke.test.ts" --rounds 10
```

It exits non-zero if any run reported a failing test, prints the load average
per round, and writes each run's full output to a log it names for you. If your
shell lacks the repo env (a worktree without direnv), pass it through the
command: `--cmd "bun --env-file=../.env.local test"`.

**freebuff-desktop is hunted on its own Bun.** CI tests it on the Bun the app
ships with (`freebuff-desktop/.bun-version`), not on the monorepo toolchain
(`.bun-version`) that `bun` on your PATH is, and the two are not
interchangeable. On 2026-09-26 a desktop hunt on the toolchain Bun (1.3.14)
failed `mcp-consent-bridge.test.ts` › "an asker that gives up closes its
dialog, so the next approval is not refused busy" on every run, loaded or solo,
while the pin (1.4.2) passed it every time: 1.3.14's `node:http` never emits
`close` on a response whose client hung up. It was a deterministic runtime
difference, and it read as a flake. So `flake-hunt.ts` now refuses a desktop
hunt when the `bun` its runs would get is not the pin, and says how to get it.
`bunx bun@<pin>` is the one-liner because it puts the pin first on PATH for
everything the hunt starts, and the suite spawns its orchestrator as `bun`
from PATH. Pass `--any-bun` to compare versions on purpose. The weekly workflow
and ci.yml's retry-flake annotation both follow the pin.

### When the hunter cannot reproduce it

The hunter is a magnifier, not an oracle, and one open flake is proof of that.
`useProjectSkills` failed on **three separate PRs, on three different cases**,
none of which touched `freebuff-desktop` — and never once under 24 hunted runs
at load 11-16, nor under 12 concurrent runs with CPU hogs, on the fixed and
unfixed versions alike.

Two concrete mechanisms were removed and it flaked again on a head that already
contained both. At that point further guessing costs other people's PRs, so the
file was skipped and tracked in **issue #1899** rather than patched a third time.

#1983 un-skipped it by moving it off the hand-rolled `mount()` entirely, onto
`@testing-library/react` + jsdom instead (the pattern already used by
`UpdatesPage.test.tsx`, `ConnectorsPanel.test.tsx`, …),
on the theory that the class of bug cannot exist there — React's own scheduler
owns the dispatcher for the whole render/effect/continuation lifecycle, instead
of a test file borrowing it by hand.

**That is a theory, not a diagnosis.** The original flake was never reproduced,
so nothing distinguishes "the dispatcher swap was the cause and is now gone"
from "the timing changed and the flake moved". Leave #1899 open until the file
has survived a stretch of CI; if it flakes again, the migration is evidence
*against* the dispatcher hypothesis and the search should widen, not repeat.
The other twelve files named below still use the swap either way.

Two things worth taking from it:

- **A green `gh pr checks` does not mean the job never failed.** CI retries, and
  a successful re-run overwrites the run conclusion. The failures above are only
  visible via `attempts/1/jobs` on the run. Check there before concluding a
  suite is healthy.
- **The suspect is usually shared, so the file that flaked is rarely the fix.**
  Here it is the hand-rolled `mount()` that swaps the process-global
  `React.__CLIENT_INTERNALS…H` dispatcher and restores it in a `finally` —
  while effects, and the fetch continuations they schedule, run *after* that
  restore. 13 desktop UI test files touch that global and at least six define
  their own `mount()` with the same shape, so fixing one file just moves the
  flake to a sibling — as it still can, for the twelve that remain.

**Three things to check before blaming the machine.** Each of these was a real
defect found by this harness on its first outing:

1. **Shared state between concurrent runs.** `server.test.ts` spawned its
   orchestrator on a hardcoded port *and probed that port for readiness*, so two
   overlapping runs did not collide — they merged. The loser's server died with
   `EADDRINUSE`, its readiness probe was answered by the winner's server, and
   its tests then drove a foreign engine with a different `$HOME` and a
   different open project. Two concurrent runs of that one file produced 6 and
   19 failures scattered across unrelated assertions; alone it passes 49/49.
   Spawn servers on port 0 and read back the port they actually got.

   Then check that the server honours 0. Vite's `server.listen()` reads
   `port: 0` as unset and binds 5173, and the repo config's `strictPort` makes
   it exit before listening if anything is already there: an overlapping run,
   or another project's dev server on Vite's default port. `terminal.test.ts`
   passed `port: 0` and still lost one of three overlapping suite runs in every
   hunted round, and 10 of 15 runs when only that file overlapped. It now calls
   `server.httpServer.listen(0)` itself and gives Vite a per-run `cacheDir`,
   because the deps optimizer otherwise commits into the package's shared
   `node_modules/.vite`. That failure also read `Vite exited before listening:`
   with nothing after the colon, because the child's stderr was piped and never
   read. A test that reports a child's death should carry its stderr and exit
   status.

2. **Waits that sample instead of listening.** A fixed count of 10ms polls is a
   budget with no relationship to how long the work takes, and it pays a full
   tick even when the work already finished. Await the signal the system already
   emits (the engine's event bus, a process's own stdout), with a wall-clock
   deadline that names what it was waiting for.

3. **Timers and promises that outlive their test.** A 200ms debounced save in
   the renderer store fired *inside a later test* that had swapped in its own
   `fetch`, landing a stray request in that test's recorded calls. Which test
   becomes the victim is decided by timing, so a loaded machine changes the
   answer. Cancel pending background work between cases.

A fourth pattern worth naming: a test that races two real timers against each
other (a 20ms cadence against a 40ms window) has a 2x margin that starvation
erases. Inject the clock and advance it explicitly rather than sleeping.

A variant of the second that no deadline fixes: **a wait that samples the
middle of the work.** `engines.test.ts` polled for an idle tab's
`node_modules` to vanish, then asserted that the tab's bootstrap marker was
gone. The strip removed the marker in the continuation *after* its async
`rm` resolved, though (the marker now goes first, which fixes a crash window,
not this), so a 5ms poll that woke in the ~0.1ms between the two failed the
test: 1.7% of runs on an idle laptop, 3.4% under load, and red on CI on
2026-09-26. Whatever you wait on has to be the last thing the work
does. For backgrounded work, await the work itself; `EngineRegistry` exposes
`backgroundSettled()` for exactly this.

A flake that rare will not show up in a six-run full-suite hunt; this one
never did. Narrow it to the test and multiply the samples instead:
`bun test <file> -t '<name>' --rerun-each 300` reproduced it 5/300 in about
a minute, and passing the same command as flake-hunt's `--cmd` adds the load.

One shape worth calling out separately, because no amount of isolating the test
fixes it: **a test whose subject is machine-global.** `orphan-reaper` kills any
process on the box stamped with a dead orchestrator — that is the feature — so
two copies of its real-process test reap each other's children, and the victim
fails on `Received: []` with its orphan already dead, for the module doing
exactly its job. Its temp dirs and pids were already unique; the shared state was
the process table itself. An atomic `mkdir` lock around the one section that
spawns stamped children serialises those runs against each other and costs
concurrency nowhere else.

**A fifth, and the reason some of these reports are unreadable rather than
merely red: a polling helper whose deadline is not shorter than the budget of
the test that called it.** Bun's default is 5s per test. A `waitFor` that gives
up after 10s (or exactly 5s) never gets to report anything — bun fails the test
at its own deadline first, moves on, and the helper's rejection surfaces later
with no test to attribute it to. It is printed as `unhandled error outside any
test` and counted *separately* from the failure that caused it, so one slow
shell shows up as two entries naming a file rather than one naming a case. Five
files had this inverted or equal (`terminal`, `loop-health`, `login`,
`orphan-reaper`, `smoke`). Rather than repeat the rule as a comment in each,
`test/support/budgets.ts` hands back the pair and refuses an inverted one at
import, so getting it wrong fails the file loudly instead of only when something
is slow enough for the difference to show:

```ts
const { slowTest, waitMs } = budgets(30_000, 15_000)
// slowTest declares tests carrying the 30s budget; every polling helper in the
// file gives up at waitMs, which is checked to be under it
```

Raising a test's budget is the right move *only* once you know what the test
actually spends it on. Every case above drives a real process — a pty, a bun
child, a `--version` probe — whose latency scales with machine load, so 5s was a
guess about machine speed rather than a statement about correctness. Where the
work was avoidable instead, it was removed: one claude-code test spawned four
stub binaries where one would do, paying a memoized-away `--version` per extra
binary, which made it the file's most expensive test by 2.5x and its first
casualty under load.

The first monorepo-wide sweep found the shared-state pattern twice more, both
in `cli` and both fixed the same way — give the run its own `mkdtemp` directory
instead of a name every run shares. One wrote to a fixed path *inside the
working tree* (`__dirname/temp-test-images`, deleted in `afterEach`, not
gitignored); the other to seven fixed `os.tmpdir()/codebuff-test-*` paths whose
`beforeEach` deleted them recursively. Overlapped they failed 6/10 and 4/10
runs; solo they always passed. Note the asymmetry that hid them: CI gives each
package's suite its own runner, so nothing there ever runs two copies at once —
these bit developers and this harness, not the pipeline.

Prefer these fixes over longer timeouts. A longer timeout makes the symptom
rarer without making the test deterministic, and it slows every honest run to
buy that. The one legitimate use is converting an *iteration count* into a
wall-clock deadline, since only the latter means "this is broken" rather than
"this machine is slow".

Two caveats when reading the results. A clean hunt is evidence, not proof —
absence of failure across six runs bounds the flake rate, it does not disprove
it. And a test of the form "sleep 20ms, then assert nothing has happened yet"
can only pass *vacuously* under load, so this harness will never flag it; those
need rewriting to assert ordering rather than absence.

The weekly `flake-hunt.yml` workflow runs this against `freebuff-desktop` — on
its pin, over the package's own `test:files` as ci.yml runs it — and reports
failures without blocking any PR.

**A sixth shape, and the only one the hunt cannot reproduce: the budget bun
applies to a HOOK.** `beforeEach`/`afterEach` are charged against the same
default a test gets (5s), and one that overruns is reported as a failing *test*
— `a beforeEach/afterEach hook timed out for this test` — so the case named is
never the case at fault, and the file's first test is what takes the hit. On
2026-08-11 that failed main: `engine-lifecycle`'s `beforeEach`, 3.7ms on a
laptop and 28ms on the retry, took 5.313s on a stalled runner and failed
`dispose > closes only this engine instance terminal scope`, a test that asserts
one recorded call. Three overlapping suite runs under four CPU hogs never
reproduced it, because there is nothing in the test to reproduce: the hook opens
a real sqlite database and `rm -rf`s it again, and its latency is the machine's.
Every hook in this package that builds a real fixture (`makeDb`, `makeRepo`,
`makeEngine`, and worktree.test.ts's inline equivalent — 23 files) now carries
`FIXTURE_HOOK_MS` from `test/support/budgets.ts`; the tests themselves keep the
5s default, and a hook that is genuinely stuck still fails at the step timeout.
The line is cost, not the helper: measured per hook pair, `makeRepo` is 77ms and
`makeDb`/`makeEngine` 4.7ms, against 0.1ms for the 60-odd hooks that only
`mkdtemp` and `rm -rf`. The stall that reddened main inflated a hook ~190x (and
the test after it ~42x, which is why it reads as contention decaying rather than
one fixed pause); at 0.1ms you would need ~10,000x, so those are left alone.

That flake also cost more to find than to fix, which is its own lesson: a suite
that fails and then passes leaves the failing attempt's output buried above the
passing one, and `nick-fields/retry` reports only a count. `test-with-guard`
therefore appends each attempt's failing test names to a file under the runner's
`$RUNNER_TEMP`, and ci.yml's flake annotation names them. Before that,
identifying the one `(fail)` line meant reading an 11,014-line log.
`scripts/ci/bun-test-failures.ts` parses the names back out of bun's output,
including the `^ …` reason line, and derives that path at both ends rather than
having ci.yml pass it: `${{ runner.temp }}` is not available in a job-level
`env:`, and a workflow that references it there fails validation and runs ZERO
jobs — which is exactly how this landed the first time.

**A seventh shape, and the one that does not care about load at all: the FILE
ORDER.** The five shapes above are magnified by a busy machine, so the flake hunt
finds them. This one is decided before any test runs, by which file bun loaded
first — and bun does **not** load files in the order the command line lists them
(`test:files` sorts; the CI log does not come out sorted). So the hunt is blind
to it, the full suite passes 3573/3573 on a laptop, and CI still fails with a
different set of tests every run.

What it looked like: `test-freebuff-desktop` red on four `main` commits in a row,
once on a commit with no file changes at all, naming ~20 tests across
`Tab.rename`, `ContextBar.menu`, `AccountMenu.menu`, `AgentPicker.menu` and
`QuotaBadge` (since deleted) — five files with nothing in common except that they were the only
five that mount React against a real DOM. Renderers came back as the empty
string, `fireEvent` was handed nothing to click, and the head of the cascade was
one test sitting on `await new Promise((r) => requestAnimationFrame(r))` until
bun's 5s budget.

The cause is `global-jsdom` deciding **once per process** which globals it
installs. Its `KEYS` list is built on the first call — every own property of the
jsdom window that is not already on `globalThis` — and cached at module scope for
every call after it. Two suites had left `requestAnimationFrame` on `globalThis`:
one assigned a `() => 0` stub at module scope and put back only `fetch`, the
other "restored" it with `Object.assign`, which writes `undefined` rather than
removing the property. `!(k in global)` cannot tell either from a real global, so
whichever mounted suite loaded first inherited a rAF that never fires — and so
did the other four, for the rest of the run.

Note what the loser is not: the file holding the stub passes either way. Fixing
this by chasing the failing tests, or by re-splitting a suite to isolate it (as
#1382 did for the quota timers), treats the victim.

The cascade is worth understanding separately from the poisoning, because the two
were fixed by different PRs. The other four files did not fail because they
needed rAF — they failed because `Tab.rename` was killed mid-`act()` at the 5s
budget and left React's state inconsistent for everything after it. #1569 drives
those frames by hand instead of awaiting a real one, which removes the hang and
therefore the cascade. That is the trigger. The mechanism below is what stays:
verified by probe on top of #1569, a stubbed `getComputedStyle` or
`MutationObserver` is still never replaced by jsdom's, in every mounted suite,
for the whole run. Nothing awaits those today, so nothing is red — which is
exactly the shape of a defect that reappears the next time someone writes a test
that does.

Two rules come out of it:

1. **Restore a global by DELETING the key when there was none.** Capture
   `Object.getOwnPropertyDescriptor` and `Reflect.deleteProperty` if it comes
   back undefined. Assigning the captured `undefined` leaves the property in
   place, which is all any `in` check — including global-jsdom's — looks at.
2. **Get a DOM only from `test/support/jsdom.ts`.** `installJsdom()` clears the
   DOM globals before handing over, so global-jsdom makes that one-shot decision
   against bun's own globals rather than against whatever ran first, and then
   asserts the keys React DOM needs really did come from jsdom. A stub it does
   not know about fails there, naming the key, instead of surfacing as a timeout
   in a file that never touched it.

The general form is worth keeping in mind beyond jsdom: **a library that caches a
decision at module scope turns "who ran first" into behaviour**, and bun's one
process per package makes every test file a candidate for first. Contention is
not required, so neither `flake-hunt.ts` nor a green local run says anything
about it. Reproduce it instead by putting the suspected leak in a `--preload`,
which is exactly "some earlier file did this", and running the affected files:

```bash
echo ';(globalThis as any).requestAnimationFrame = () => 0' > /tmp/leak.ts
cd freebuff-desktop && bun test \
  --preload ../test/setup-scm-loader.ts --preload ../sdk/test/setup-env.ts --preload /tmp/leak.ts \
  src/ui/shell/Tab.rename.test.tsx src/ui/agent/AgentPicker.menu.test.tsx
```

Our own components do it too. Freebuff Web's profile survey card shows once per page load
and keeps that in module state behind a reset seam (`resetWorkspaceProfileSurveySession`).
Any file that renders `WorkspaceApp` can
spend it. So a test that needs the card resets it in `beforeEach`, not only
`afterEach`. Otherwise its first test renders nothing whenever bun loads it after
`workspace-app.dom` or `workspace-queue.dom` (2026-10-13, `sponsored-survey.dom`).

**`mock.module()` is the same hazard, and nothing in bun undoes it.** Measured on
Bun 1.3.14 (2026-10-13):

- **`mock.restore()` does not restore a module mock.** It restores spies. A file
  that ends `afterAll(() => mock.restore())` leaves its module fakes in place for
  every file after it. Only `clearMockedModules()` from
  `@codebuff/common/testing/mock-modules.ts` puts a module back.
- **The fake behaves two ways, depending on whether anything loaded the module
  first.** If nothing did, later importers get only the factory's exports, and
  any file that imports another one fails to load:
  `SyntaxError: Export named 'db' not found in module '.../db/index.ts'`. If an
  earlier file did, bun patches the factory's exports into the loaded module in
  place and keeps the rest. Later files, and earlier importers through their live
  bindings, then run silently against the fake. A two-file run usually shows the
  first; the full suite usually the second.
- **Bun walks directories breadth-first.** Shallower directories come first;
  within a directory, files and subdirectories come in readdir order, which is
  fixed per tree on APFS and ext4 but differs between them. So
  `bun test leaker.test.ts victim.test.ts` runs the pair in that tree order, whatever
  the command line says (`--reporter=junit` lists it). A file can leak only into
  files bun loads after it: at the same depth, later in that order, or deeper.

So inject the dependency instead: a handler that takes its collaborators (the
`_post.ts` + `route.ts` split), or an optional `deps` argument. To reproduce a
suspected module-mock leak, run the leaking file with the victim. If bun orders
the victim first, put the leaking file's `mock.module` calls in a preload beside
it, so relative paths and `@/` resolve the same way. Then run the victim with
web's own preloads, since `--preload` on the command line replaces bunfig's list.
For the in-place case, `await import()` each module in that preload before
mocking it.

**An eighth shape, and one where the wait is fast and the CHECK is slow: a
failing matcher handed a mounted DOM node.** `expect(node).toBe(other)` and
`expect(node).toBeNull()` build their failure message by pretty-printing the
node, and bun's formatter does not stop at the element — it follows React's
`__reactFiber$…` expando through the whole fiber tree into jsdom's `Window`.
Measured on the Composer: one failed `expect(document.activeElement).toBe(input)`
built a **322 MB** message in ~1.7s of synchronous CPU. A passing matcher formats
nothing, so this costs nothing until a check fails, and **`waitFor` exists to
run checks that fail**: it calls its callback once synchronously before
yielding, so any condition that only becomes true after a frame or a fetch pays
that price on every run, with the event loop blocked the whole time (not even
`waitFor`'s own 1000ms timeout can fire).

That was `Composer.skill-submit` › "the Skills picker lets the user add
arguments before Send" (2026-09-24, #3835 and #3927): `placeInComposer` moves
focus in a `requestAnimationFrame` that fires in 17ms, and the test spent 1.7s
of its 5s budget on a laptop formatting the one failed check that preceded it —
and the whole budget on a loaded runner. The same pattern cost
`ProjectSidebar`'s archive/restore case 1.5s. Neither looks slow in the source,
and raising the timeout would only have hidden it.

Both packages now preload a hook that prints any jsdom node as its `outerHTML`
(capped at 500 chars) and a window or document as its URL:
`freebuff/web/test/support/jsdom-inspect.ts` (#5694) and its port
`freebuff-desktop/test/support/jsdom-inspect.ts`. With it, that failed
`expect(node).toBeNull()` is a one-line message built in about a millisecond.
A test run without the package's `bunfig.toml` (from another directory) has no
hook and still prints the whole Window, and the helpers' messages read better,
so the rule stands: **inside `waitFor` (or any retry), prefer
`expectFocused(el)` / `expectAbsent(query, what)` from
`freebuff-desktop/test/support/dom-expect.ts`** over a DOM node in a matcher. To
spot the shape, time the case with `bun test --reporter=junit
--reporter-outfile=…`: a mounted-React case taking over a second with no real
I/O is almost always this.

**A ninth shape, and one that is pure CPU: a role query over the whole page.**
`getByRole('button', { name })` computes the accessible name of every button
under its container, and each name asks jsdom for at least one computed style.
jsdom 20 answered each of those by matching the element, and then every
ancestor (to resolve the inherited `visibility`), against all 120 rules of its
built-in stylesheet: 450 to 650 µs a call in this package's suites, so a
page-wide lookup on a page with ~190 buttons cost ~100 ms on a laptop and
about three times that on CI. Inside `findByRole` or `waitFor` every failed
attempt pays it again. That was `DataPane` › "authoring: …" timing out at 5 s
on unrelated PRs (2026-11-18, #11250), and most of what was left of the
hidden-ads case in `workspace-app.projects-send` (#10286). `hidden: true` does
not help: the cost is the name, not the inaccessibility check.

`freebuff/web/test/support/jsdom-style-rules.ts` now remembers which of those
built-in rules matched an element, until jsdom's own mutation counter for its
tree or the focused element changes. Measured on the eight slowest mounted
files, `getComputedStyle` went from 450-650 µs to 80-280 µs a call; `DataR3`,
`DataPane` and `workspace-app.projects-send` run in less than half the time,
and all 145 mounted files together in 177 s instead of 227 s. What it does not
cover is the page's own stylesheets: their rules are still matched for the
element and each ancestor on every call, so a suite that mounts a hundred
rules of CSS (`CampaignOnboarding`, the file viewer) gains about half as much.
The rule therefore still stands for a page with many controls: **scope the
lookup** with `within(toolbar)`, or use `getByText` / `getByLabelText`, which
compute no styles. jsdom 22 and later cache computed styles themselves (31 is
50 to 100 times faster per call than 20), so that file is deleted when
jsdom moves past 20; it says how it fails when that happens.

A faster DOM also removes slack a test was leaning on without saying so.
`DocTabs` › "a table cell picks up row, column and alignment tools" needed a
zero-delay editor timer to fire before its click's `act()` resolved. That held
while the click never took under 3.4 ms, and stopped holding once its fastest
runs took 0.96 ms, inside the timer's 1 ms. **Wait behind such a timer** (a
`setTimeout` of your own, created after it, inside the same `act`); do not
count on the work before it being slow.
