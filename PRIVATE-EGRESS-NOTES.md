# Private egress review notes

These are investigation notes, not an implemented security policy. The review used
`private-local` at `3add258844582dd0b8a84777bdd2a70e0fb133d2`; it was not an
exhaustive audit of all code or of every change since the earlier review. No sleeper
code was established by the findings below, and absence of such a finding is not
proof that none exists.

## Desired policy

Send model requests only to explicitly approved models and endpoints. Do not
automatically use OpenCode/free models or other unapproved external services.
User-added MCP servers and plugins are intentional exceptions. The proposed
private skill source is a separate approved exception.

An application-level model list alone cannot guarantee this policy. Provider
configuration, plugins, shell commands, native code, redirects, and other
processes can send traffic independently. Enforce an appropriate network egress
policy as well, including DNS and proxy behavior.

## Findings and outstanding work

| Area | Observed behavior | Work still needed |
| --- | --- | --- |
| Model selection | Defaults, recent selections, fallback selection, title generation and media/classification tools can select models automatically, including across providers. Voice has a separate path and may use OpenCode-hosted inference. See `packages/core/src/model.ts`, `model-resolver.ts`, `session/context.ts`, `voice.ts` and `tool/plugin/`. | Enforce explicit model **and actual endpoint** approval across all model, media, title and voice routes, including provider hooks and fallbacks. Test that rejected requests never reach the network. A model identifier alone does not establish endpoint ownership. |
| Free models | `OPENCODE_DISABLE_FREE_MODELS=1` disables relevant OpenCode free-model paths, but is not an endpoint or comprehensive model allowlist. | Make the intended private behavior fail closed and verify every inference route, including paid or custom OpenCode endpoints. |
| Model catalog | CLI server startup normally enables catalog fetching; the default source is `https://models.opencode.ai`. `OPENCODE_DISABLE_MODELS_FETCH=1` disables that CLI fetch; `OPENCODE_MODELS_URL` supplies a different catalog source. See `packages/cli/src/server-process.ts` and `packages/core/src/models-dev.ts`. | Disable unsolicited refresh by default or configure an approved internal catalog, and verify other startup modes independently. |
| Updates | CLI update checks and installer downloads can contact external services; desktop has an independent updater. `OPENCODE_DISABLE_AUTOUPDATE=1` is recognized by both. See `packages/cli/src/services/updater.ts` and `packages/desktop/features/updater/src/config.rs`. | Disable or redirect checks and downloads to an approved internal distribution channel; verify all update entry points. |
| Desktop engines | Browser and Office engine sources include `opencode.ai`. A missing browser engine may be prefetched; the Office engine can download lazily. See `packages/desktop/crates/browser-pane/src/source.rs` and `packages/desktop/features/office/src/engine/`. | Bundle approved engines or use verified internal sources and disable unapproved automatic downloads. Preserve integrity and publisher checks. |
| Remote skills | A configured HTTP(S) skill source fetches `index.json` and listed skill files during discovery, before skill-use approval. Instructions can later enter model context and affect actions. See `packages/core/src/config/plugin/skill.ts` and `packages/core/src/skill/discovery.ts`. | Support an approved private GitHub Enterprise repository at `lph.ghe.com`; see below. Other configured sources are not presently restricted by this proposal. |
| Redirect permissions | The earlier review identified a Code Mode fetch redirect permission issue. An uncommitted proposed fix asks/asserts permission for each redirect hop. | Test and review the fix against the target branch before including it; check other fetch paths independently. |
| Search, fetch and provider services | Web search integrations, web fetch, provider authentication/discovery, and OpenCode Console features can contact their configured or built-in services. | Enumerate and gate each enabled route and its redirects against the approved destinations. Do not assume disabling free models disables these services. |
| Push and telemetry | Push can send notifications to registered relay callback URLs. Desktop can probe loopback for an OTLP collector by default; `OPENCODE_RUNE_OTEL=0` turns that desktop telemetry off. Other configured OTLP exports also require review. | Disable or explicitly approve relay and telemetry destinations; distinguish local loopback from external traffic. |
| Plugins and commands | Plugins, MCP servers, tools, downloaded resources and shell commands can initiate their own traffic. | Treat intentional integrations as explicit trust decisions; constrain their execution and egress outside the application where a hard boundary is required. |

These switches are interim controls, not proof of complete coverage. Verify the
effective environment of the running server and desktop process rather than
assuming a setting in one shell applies to all processes.

## Private GitHub Enterprise skills

Current skill discovery expects a source serving `index.json` and predictable
skill file URLs; it does not add GitHub authentication. A local clone of a
private repository can already be configured as a local skill path and updated
with Git. That is a manual synchronization workflow, not an automatic download.

For automatic private repository access, determine the organization, repository,
ref, directory and credential method. Implement a read-only authenticated
integration for `lph.ghe.com`, keeping credentials out of configuration and
logs, restricting requests to the approved host and repository, and preventing
credentials from following redirects to other destinations. Establish the exact
GitHub Enterprise API/raw-content behavior in that environment, including
redirects, rather than assuming it. Retain skill discovery and permissions, and
test successful downloads, missing access, changed versions and redirect denial.
Approval to contact this host does not authorize unrelated external destinations.

## Work performed and validation status

An earlier checkout contains uncommitted webfetch and Code Mode redirect edits.
A separate worktree based on `private-local` contains uncommitted experimental
model-ID allowlist and voice checks, a Code Mode redirect change, documentation,
and associated tests. These changes are **not in this notes-only PR**, are not
complete endpoint or network enforcement, and should not be treated as shipped.
The experimental allowlist denies all models when unset, which changes existing
behavior and requires deliberate review and test-fixture updates.

The standalone allowlist helper was exercised with Node assertions; Node syntax
checks and `git diff --check` passed for the partial changes. Bun and project
dependencies were unavailable, so Bun tests, integration tests, typechecks,
and a full build were not run. Authenticated private skill support was not
implemented or tested. Complete and validate changes before proposing a
functional security PR.
