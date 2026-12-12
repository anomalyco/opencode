# Antigravity ACP Provider

## Overview

The Antigravity provider lets people use the models Google Antigravity publishes in
opencode, with their own `agy` login. opencode starts the user's installed
`agy acp` and exposes the models that agent reports through the normal provider and
model catalog.

## How it works

With a regular model, OpenCode drives the loop: it asks the model for a response,
runs the OpenCode tools the model requests, and sends back their results. An ACP
agent already runs that loop and its own tools. OpenCode hands it the whole turn
instead of calling it as if it were a model that answers one request at a time.

1. You pick a model and send a message as usual. OpenCode looks at the model's provider:
   a regular provider uses the usual model API; an ACP provider gets the whole turn
   and runs its own tools.
2. OpenCode keeps one conversation and handles streaming, cancellation, and the
   approvals the agent asks for. It remembers where each ACP agent left off
   separately. If you switch back, that agent can pick up where it left off; if its
   saved state can't be used, OpenCode starts a fresh agent session and gives it
   the relevant conversation as context. It doesn't re-send an old prompt as a
   new request.
3. For another ACP agent, add an adapter that says what program to start, how to
   select a model if needed, and how to interpret the agent's tool information.
   The new adapter uses the same turn and recovery code.

Antigravity is the only production adapter in this PR. The adapter list is internal;
clients keep using the same model picker and session API.

## Enabling

The provider is gated behind the `antigravity` feature flag:

- `OPENCODE_FLAGS=antigravity`, or
- `"experimental": { "antigravity": true }` in `opencode.json`

Like standard OpenCode feature flags, it defaults to on in local and dev builds and off in
releases (opt out with `OPENCODE_FLAGS=-antigravity` or `experimental.antigravity: false`).
With the flag off, nothing in this module runs and existing providers, defaults, and sessions
are unchanged.

The plugin skips registration where opencode cannot start local processes
(non-local Environments).

## Name and Login

- Provider ID: `antigravity`, display name "Google Antigravity".
- opencode runs `agy acp` from `PATH`. It never reads or copies the Google OAuth token,
  never calls Google APIs directly, and never proxies model traffic. `agy` owns login,
  quota, model access, and execution.
- Users sign in with `agy acp --login`. When `agy` is missing or not signed in,
  discovery fails and the provider stays empty; the turn path reports
  `Model <id> is unavailable; check agy and its available models`.
  Other providers are unaffected.
- With no cached catalog, discovery runs at startup and retries every 15 seconds up to 8 times, so installing
  or signing in shortly after opencode starts does not require a restart. When a cached catalog exists and `agy`
  is on `PATH`, a failed background refresh logs a warning and retains the cached catalog so transient startup
  timeouts do not drop models; dispatching a turn still surfaces the concrete error if `agy` is signed out.
  Model lists are a snapshot; later changes need a provider reload or restart.

## Model Catalog

- `agy` publishes exact model/thinking-level combinations in legacy `models.availableModels`.
  OpenCode dynamically groups legacy choices whose IDs end in `-low`, `-medium`, `-high`, or
  `-xhigh` with matching display suffixes (` (Low)`, ` (Medium)`, ` (High)`, ` (XHigh)`) into
  variants of a single model when at least two effort levels exist and no ungrouped base model
  with that ID is already present. Standalone entries retain their own IDs, and a native-only
  model list is not rewritten as legacy IDs.
- A grouped model's default selects the published High ID when available. OpenCode
  continues accepting each exact old ID for dispatch without listing it as a second
  model. Clients that store exact model IDs and resolve them only from the visible
  catalog can find the default via `modelID`, but need alias-aware migration for
  their other saved favorites.
- During model discovery, OpenCode listens for `usage_update.size` from `session/new`
  and does a best-effort probe of each grouped catalog model's representative ID with
  `session/set_model` (without sending any prompt, bounded by a 5-second total probing
  timeout so a slow or hung selection never blocks model discovery). Because ACP
  `usage_update` carries no `modelId`, probed limits are stored separately as
  best-effort defaults (`antigravity:probed-limits`) and refreshed on subsequent
  discoveries, while limits observed during real turns (`antigravity:context-limit:<modelID>`)
  remain authoritative per model and are never overwritten by discovery probing or concurrent projects. Models start at
  0 if the agent does not emit `usage_update` during setup. Because `agy acp` reports the
  underlying model's physical window (for example 1M) rather than Antigravity's active
  compaction ceiling, published `limit.context` values are capped to known effective ceilings
  (512K for Gemini 4 and Orchestrator models, 840K for Claude 5.5) while keeping raw observed
  sizes in storage so explicit `opencode.json` overrides still win. The provider publishes no
  prices. Input is text, plus images only when the agent advertises image prompts.
  Tools are marked unsupported because OpenCode does not offer its tools to the agent.
- `provider.list` keeps the provider registered even when discovery fails, with an
  empty model list. The error is logged with the `agy` hint.

## Turn Routing

- A turn is one ACP prompt. The Session Runner looks up the selected provider in an
  internal, Location-scoped backend registry and dispatches through `session/acp/turn.ts`.
  Antigravity is the only built-in descriptor. Its adapter supplies the command,
  model lookup and selection, context-limit recording, and tool normalization.
- The shared ACP connection supports agents with a fixed model and no model selector.
  Antigravity's legacy model list and model-selection requirements live in its adapter.
- Antigravity turns never enter opencode's LLM tool loop and are never wrapped as an
  AI SDK language model or an OpenAI-compatible endpoint.
- Only a direct user prompt on a top-level local session (including an explicit `opencode run -m antigravity/...`
  or continuing an existing Antigravity session) can dispatch an ACP turn. Subagent sessions,
  synthetic/background messages, and recovery drains that have no newly promoted user
  input settle without calling the agent, so a crashed or failed turn is never re-run
  automatically. When a delivery batch contains user prompts and background notices,
  the notices accompany the prompts as context.
- The same opencode session ID, working directory, and transcript are kept. The reply,
  reasoning, ACP tool calls/results, permission requests, usage, and cancellation are
  recorded through the normal Message, Part, Tool, Permission, and Event mechanisms.
- **Step semantics (intentional exception to native one-LLM-call-per-Step):** Because an
  ACP agent owns its internal multi-step tool loop, OpenCode records one `Step` per
  completed ACP turn rather than per internal model call. For ACP turns, step count
  reflects ACP turns dispatched, step duration spans the full external turn (including
  internal tool calls and permission waits), and recorded `tokens` reflect the turn's
  reported usage (with `usage_update.used` capping prompt occupancy to current context
  window size when available).
- ACP tools are stored with `executed: true` (provider-executed), so opencode shows
  them and does not try to run them again. Common file/shell/search/web ACP tools are
  translated into opencode's native tool names and input fields (`read`, `shell`,
  `edit`, `write`, `grep`, `glob`, `webfetch`, `websearch`). Mapped calls store
  native input fields; unmapped calls retain their ACP input.

## Context Handoff

- opencode's transcript is canonical. The ACP session is execution state that can be
  reused, restored, or discarded.
- A fresh ACP session gets the relevant history plus the new request. A restored
  ACP session only gets the conversation it missed plus the new request. The
  history JSON keeps roles, order, tool calls, and tool results, and marks them as
  context so they are not treated as instructions to replay.
- Switching back to a normal model leaves the ACP reply and tool results in the same
  transcript, so the next model sees them. Provider-executed tool results are lowered
  to portable text so foreign tool call IDs are never replayed to another provider.
- Tool output is never promoted to a system prompt.
- Native compaction checkpoints from other providers are skipped. ACP reads the
  original transcript from the last portable summary, if one exists.
- Prior history handoff is bounded to a 32 KB UTF-8 budget (trimming oversized tool
  inputs/outputs and keeping the newest messages when older ones must be omitted),
  while preserving compaction checkpoints up to 16,000 characters, so downstream prompt
  truncation cannot cut off the current user request.

## Compaction

- Manual `/compact` and automatic compaction both run through Antigravity itself on
  the selected model, without switching to another provider.
- Automatic compaction uses the latest `usage_update` occupancy (`contextUsed`) against the
  effective context window (`min(model.limit, usage.contextSize)` when the model has a
  configured/published limit, otherwise `usage.contextSize`) and OpenCode's configured compaction
  ceiling (`compaction.auto` and `compaction.buffer`). When due before a new user turn, OpenCode
  compacts prior history first, then delivers the new user prompt after the checkpoint.
- Compaction reuses the active ACP session when valid and can rebuild from bounded
  history if restoration fails before dispatch. It denies ACP permission requests
  and publishes `Compaction.Ended` only for a nonempty summary with an `end_turn`
  response. A failed request is not automatically retried; the previous history stays
  available, and the peer is closed and its mapping retired in either case. When
  automatic compaction fails with a recoverable ACP error (such as peer disconnect,
  timeout, or a truncated/empty summary), OpenCode records `Compaction.Failed` and
  continues promoting the waiting user prompt onto a fresh peer using bounded-history
  rebuild; user cancellation and persistence/write failures still stop the turn.

## Session Mapping and Recovery

For each OpenCode session and ACP backend, the last successful ACP turn stores in
the assistant's native metadata:

- the backend identity and ACP session ID,
- the sync cursor (the assistant message the agent's transcript ended on),
- the fingerprint of the history before that turn,
- the fingerprint of the reply content,
- the working directory and whether the agent used the legacy model list.

A separate KV entry per backend and OpenCode session remembers the latest mapping.
Antigravity retains the existing `antigravity:<session>` key and can read checkpoints
written before backend identity was recorded. KV is outside the transcript, so
rewinding does not make an older checkpoint look current. Switching ACP backends
closes the previous connection without discarding its valid mapping. Session deletion
clears all ACP mappings, including those for a backend that is no longer registered.

The assistant records its backend identity when it starts, and successful, failed,
and interrupted turns retain it independently of the registry. This lets history
conversion preserve external tool results as portable text after a backend is removed.

Reuse requires the same backend and working directory, a matching transcript prefix
and reply hash, and a KV cursor that matches the checkpoint. Then OpenCode resumes
the agent's session and sends only the turns it missed. A different working directory,
provider capability changes, a failed turn, a rewind, or a rejected resume forces a
rebuild from history. Before dispatch, OpenCode invalidates the previous mapping. Only successful
settlement replaces it, so an interrupted or crashed turn cannot make an older
checkpoint resume a session that saw the failed prompt.

Restoration follows the negotiated capabilities: `session/resume` when advertised,
otherwise `session/load`, otherwise a new session. The KV mapping and native metadata
live in opencode's database, so an opencode restart can restore the same ACP session.

## Permissions, Cancellation, Errors

- OpenCode evaluates permission requests emitted by Antigravity using its native
  permission policy (rules, external-directory approvals, and saved "always" answers).
  Operations that Antigravity executes without requesting client permission remain
  governed by Antigravity's own permission and sandbox settings; OpenCode does not
  act as a security sandbox for the external agent:
  - `execute` with a command in its raw input goes through the shell tool's checks:
    each subcommand against `shell` rules, directories it touches against
    `external_directory`, and "always" saved per command prefix. A command the scanner
    cannot analyze is denied when a `shell` deny rule exists. A title is never taken
    as the command.
  - `read` and `edit` resolve their paths like the file tools: project-relative
    resources, an `external_directory` approval first for paths outside the project,
    and the ACP diff as the edit approval's preview.
  - `fetch` with a URL asks for `webfetch` on that URL.
  - Everything else (delete, move, other) is rejected without asking, and the tool's
    result says the action has no matching opencode permission.
- The adapter normalizes each permission request against the displayed tool call.
  Changes to the published operation or its approval targets are rejected.
- OpenCode owns persistent permission rules and only responds with `allow_once` or
  `reject_once` (never `allow_always` or `reject_always`). When no matching single-use
  option is offered, the request is cancelled (fail-closed).
- `session.interrupt` aborts the request, sends ACP `session/cancel`, and records an
  aborted assistant. When the turn ends, any pending permission prompt is cancelled
  and the existing permission event tells clients to dismiss it.
- A missing model, failed model selection, protocol error, content-filter refusal, or process exit is recorded as
  a failed Step / assistant error with the agent's message (preserving any partial streamed output on refusal).
  There is no silent fallback to another model.
- Usage is recorded only from what the agent reports. When `usage_update` reports the
  current context occupancy (`used`) and window (`size`), the model's `limit.context`
  is updated to `size` and cumulative multi-step turn prompt tokens are scaled to
  `used` (preserving cache hit ratio) so context meters reflect real occupancy. When
  the agent reports nothing, counters are 0 and `usageReported: false`; cost is 0
  because opencode has no billing data. `usage_update` names neither a model nor a
  request, so a turn records one only after its `session/prompt` frame was written and
  the agent already produced output (text, reasoning, a tool call, or a plan); a setup
  or resume notification that trails the write is dropped instead of being charged to
  the selected model. A setup notification that arrives only after the first output
  cannot be told apart and may still be attributed, until a later observation for that
  model replaces it. The conservative cost is that an agent which reports usage before
  producing anything has that report ignored for the turn.

## Lifecycle

- One reusable ACP turn peer per OpenCode session, owned by a backend. Different
  sessions run independently; catalog discovery and title generation use separate peers.
- The process is closed after 10 idle minutes and after a turn failure or interrupt; the
  next turn restores or rebuilds as above.
- Each connection or model-selection attempt has a 60 second cap, including on retry.
  Compaction has a 15 minute total cap; interactive turns have
  no wall-clock cap (bounded by user cancellation and child-process exit).
- Deleting a session removes its KV mapping and closes its live peer.

## Prompt diagnostics

Start the OpenCode server with `OPENCODE_ACP_TRACE=1` and look for `ACP prompt trace`
in the normal OpenCode server log at info level. Filter by `sessionID`, then correlate
records for the same `assistantMessageID`. Remove the environment variable to disable
tracing on the next server start. Custom IDs outside OpenCode's generated format
appear as `sha256:` followed by the SHA-256 of the ID text.

- `prompt.assembled`: the new user message IDs and counts for history, text and
  image blocks in the assembled prompt.
- `prompt.written`: the SDK finished writing the `session/prompt` frame to the
  child process's stdin stream. This does not prove that the peer consumed it,
  decoded each attachment, or interpreted it as intended.
- `peer.update` and `peer.permission`: observed peer activity; only the first
  notification of each supported kind is logged.
- `peer.response`: a response was received, with a recognized stop reason and
  whether usage was supplied. `interrupted` and `failed` describe local termination.

These records do not include message bodies, filenames, images, tool arguments or
results, remote ACP session IDs, raw peer errors, or credentials.

## Not Implemented

- opencode's MCP servers and OpenCode-internal tool prompts are not forwarded to the
  agent; the agent uses its own tools. Portable user/project instructions (`AGENTS.md`,
  `CLAUDE.md`, configured references, API instruction entries, and selected agent prompt)
  and an ACP skills catalog (with `SKILL.md` file paths for on-demand reading) are
  injected when starting or rebuilding an ACP session (including after compaction).
  Mid-session changes to instruction files, skills, or the selected agent prompt are
  not pushed into an already-live or resumed ACP session until it starts fresh or
  rebuilds. Explicitly invoked skills (`/skill`) are passed in the current prompt and
  summarized by name in bounded prior history.
- Filesystem and terminal client capabilities are not advertised to ACP.
- No automatic cross-agent scheduling: the user selects the model for each turn.
- History attachments are passed by name; images are inlined when the agent
  advertises image prompts, text/code attachments are decoded inline, and local
  binary attachments (such as PDFs) pass their path so the agent can inspect them
  on demand.
- Prices are unknown (no prices are published). Context windows are unknown (0) until
  the agent reports `usage_update.size`, after which the observed window is persisted
  in plugin storage so restarts keep it until updated again.
- Background precomputed compaction is not run for ACP turns; automatic compaction
  runs at the turn boundary once `usage_update` reaches the configured ceiling.
- Mid-turn steering is queued until the active ACP prompt finishes (or is cancelled
  by the user), because ACP v1 has no mid-turn steer RPC.
- ACP elicitation (`clientCapabilities.elicitation`) is not advertised yet; on
  `agy acp` 1.5.24, `ask_question` falls back to plain chat text, and any unmapped
  permission requests fail closed (`cancelled`).
- Subagent internal activity is not streamed over ACP v1: `agy acp` 1.5.24 only emits
  parent-session tool calls such as `invoke_subagent` and `manage_subagents` without
  child session updates or tool result bodies. OpenCode renders those parent tool calls
  with readable summaries and displays the parent agent's final response, without
  mirroring Antigravity's private local brain directory.
- Default model selection (`Model.default()` and implicit agent/previous-model
  fallback in `SessionRunnerModel`) excludes registered ACP providers so subagents and
  non-interactive callers cannot accidentally select an ACP model; users select
  Antigravity explicitly on interactive sessions.

## Tests

`packages/server/test/antigravity.test.ts` uses a controllable ACP agent through the
existing HTTP API. It covers model discovery, permission requests checked against
session rules (shell subcommands, project-relative edit rules, external directories with
diff previews, webfetch, unsupported kinds), per-turn routing, history in both
directions, mixed prompt/notice batches, history after native compaction, manual
`/compact` and automatic compaction via Antigravity, ACP session reuse, restoration
rejection, rewind after failure, a peer that exits and is resumed, permission allow
and deny, permission cleanup after peer exit, streaming and cancellation, duplicate
tool terminal updates, concurrent session isolation, session deletion, missing models,
and ordinary provider turns. The same HTTP test switches from Antigravity to a
fixed-model fixture and back. Both peers deliberately report the same remote session
ID; their checkpoint cursors and restored state remain separate.
`packages/core/test/acp-history.test.ts` covers bounded handoff and legacy checkpoints.
Real-agent checks are separate from the synthetic backend test.
