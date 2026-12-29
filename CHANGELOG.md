# Changelog

Release notes for OpenCode V2, newest first.

## v2.7.0 — 2026-12-29

### Highlights

- **Call OpenCode from Code Mode**: Scripts can now call allowlisted OpenCode API routes with `fetch("opencode:///api/...")`, controlled by the new `opencode_api` permission. ([#76688](https://github.com/anomalyco/opencode/pull/76688), [#76081](https://github.com/anomalyco/opencode/pull/76081), [#77067](https://github.com/anomalyco/opencode/pull/77067), [#77072](https://github.com/anomalyco/opencode/pull/77072))
- **Web fetching moves into Code Mode**: Replaced the standalone `webfetch` tool with `fetch()` inside Code Mode, still gated by the `webfetch` permission, and enabled `execute` on `explore` by default. ([#75741](https://github.com/anomalyco/opencode/pull/75741), [#75480](https://github.com/anomalyco/opencode/pull/75480), [#77063](https://github.com/anomalyco/opencode/pull/77063))
- **Subagents and background jobs stay in sync**: Subagents now wait for their background work before reporting, `persistent: true` keeps servers running, and compaction checkpoints retain subagents and active jobs. ([#75744](https://github.com/anomalyco/opencode/pull/75744), [#75467](https://github.com/anomalyco/opencode/pull/75467))
- **Cleaner Markdown tables on Desktop**: Tables now use balanced column sizing, break out of narrow prose columns with soft edge fades, and reflow live as you resize panes. ([#75195](https://github.com/anomalyco/opencode/pull/75195), [#76767](https://github.com/anomalyco/opencode/pull/76767), [#77029](https://github.com/anomalyco/opencode/pull/77029))

### Upgrade notes

- **Removed `webfetch` tool**: Web fetching now goes through Code Mode `fetch`, still gated by the `webfetch` permission. Built-in `explore` now allows `execute` by default; custom agents that deny `execute` need to allow it to fetch URLs directly. ([#75741](https://github.com/anomalyco/opencode/pull/75741), [#77063](https://github.com/anomalyco/opencode/pull/77063))
- **New `opencode_api` permission**: `opencode://` requests use `opencode_api` (for example `POST /api/session`) instead of `shell` rules for `opencode api`. The built-in `plan` agent denies `opencode_api` by default, requests targeting other directories check `external_directory`, and saved approvals match the specific route pattern. Add an `opencode_api` rule if you restrict `shell` or run locked-down custom agents. ([#76081](https://github.com/anomalyco/opencode/pull/76081), [#76688](https://github.com/anomalyco/opencode/pull/76688), [#77067](https://github.com/anomalyco/opencode/pull/77067), [#77072](https://github.com/anomalyco/opencode/pull/77072))
- **Graduated and removed flags**: `subagent_join`, `codemode_shell_timeout`, `opencode_api`, `compaction_jobs`, and `litellm_gateways` are now always on, and `no_project` was replaced by the experimental Desktop Home folder setting. Leftover `experimental.<flag>` entries in config are ignored, so `false` opt-outs no longer apply. ([#75744](https://github.com/anomalyco/opencode/pull/75744), [#75726](https://github.com/anomalyco/opencode/pull/75726), [#75467](https://github.com/anomalyco/opencode/pull/75467), [#75096](https://github.com/anomalyco/opencode/pull/75096), [#75716](https://github.com/anomalyco/opencode/pull/75716))
- **Normalized Git project IDs**: Repositories with mixed-case remotes on major hosts or userless SCP remotes now share one project ID. Sessions, automations, saved permissions, and local artifacts move automatically. ([#75880](https://github.com/anomalyco/opencode/pull/75880), [#77079](https://github.com/anomalyco/opencode/pull/77079))
- **CLI and header changes**: `opencode api` no longer appends a trailing newline when stdout is not a TTY, and custom provider/model `headers` now override default auth and `content-type` headers. ([#75796](https://github.com/anomalyco/opencode/pull/75796), [#76675](https://github.com/anomalyco/opencode/pull/76675))

### Core

#### Improvements

- Subagents now wait for their background work before reporting, and `persistent: true` keeps long-running shell processes alive afterward. ([#75744](https://github.com/anomalyco/opencode/pull/75744))
- Code Mode shell commands now default to a 10-minute `timeout` (pass `0` to disable), and `fetch` accepts an `AbortSignal`. ([#75726](https://github.com/anomalyco/opencode/pull/75726), [#75480](https://github.com/anomalyco/opencode/pull/75480))
- Compaction checkpoints now record subagents and running background jobs, and interrupting a session stops background compaction. ([#75467](https://github.com/anomalyco/opencode/pull/75467), [#76460](https://github.com/anomalyco/opencode/pull/76460))
- Connect multiple named LiteLLM gateways with separate sign-in and model catalogs. ([#75096](https://github.com/anomalyco/opencode/pull/75096))
- Session and worktree tools now enforce permission checks, including `edit` for `worktree_create` and `external_directory` for `session.create`. ([#77044](https://github.com/anomalyco/opencode/pull/77044), [#77048](https://github.com/anomalyco/opencode/pull/77048), [#77050](https://github.com/anomalyco/opencode/pull/77050))
- Decoded session history is cached across steps for faster long sessions, and SSE streams now support events up to 64 MiB while draining trailing bodies in the background for connection reuse. ([#76317](https://github.com/anomalyco/opencode/pull/76317), [#76687](https://github.com/anomalyco/opencode/pull/76687), [#76914](https://github.com/anomalyco/opencode/pull/76914))
- Added effort variants for MiniMax Messages models, preserved full output room when capping 1M-context Claude models, applied the 500k default input cap for GPT-6.1+ Sol and Terra across providers, and refreshed bundled `models.dev` catalogs. ([#76508](https://github.com/anomalyco/opencode/pull/76508), [#76283](https://github.com/anomalyco/opencode/pull/76283), [#77073](https://github.com/anomalyco/opencode/pull/77073), [#77087](https://github.com/anomalyco/opencode/pull/77087))

#### Bug fixes

- Show Copilot Auto before the full model list finishes loading. Thanks @OpeOginni. ([#71639](https://github.com/anomalyco/opencode/pull/71639))
- Retry Gemini per-minute 429 rate limits using `RetryInfo` delays, and guard Gemini stream continuations against repeated tokens. ([#76761](https://github.com/anomalyco/opencode/pull/76761), [#76258](https://github.com/anomalyco/opencode/pull/76258))
- Only finalize and run tool calls on valid completion reasons, discarding unclosed calls, and fix Anthropic/Bedrock cache-breakpoint counting, effort resets, `thinking-display-updates` beta headers, and empty tool inputs. ([#75446](https://github.com/anomalyco/opencode/pull/75446), [#75447](https://github.com/anomalyco/opencode/pull/75447), [#76515](https://github.com/anomalyco/opencode/pull/76515), [#76513](https://github.com/anomalyco/opencode/pull/76513), [#71662](https://github.com/anomalyco/opencode/pull/71662))
- Improve provider error handling and usage accounting across OpenAI-compatible streams, Groq non-reasoning models, Bedrock payload-too-large errors, `http.body` cost overlays, and models without per-token text pricing. ([#74440](https://github.com/anomalyco/opencode/pull/74440), [#76511](https://github.com/anomalyco/opencode/pull/76511), [#71775](https://github.com/anomalyco/opencode/pull/71775), [#75907](https://github.com/anomalyco/opencode/pull/75907), [#76076](https://github.com/anomalyco/opencode/pull/76076), [#77052](https://github.com/anomalyco/opencode/pull/77052))
- Resume active turns after a location reload, keep slow OAuth credential refreshes, and detect changed or removed default shells without restarting. ([#76358](https://github.com/anomalyco/opencode/pull/76358), [#70441](https://github.com/anomalyco/opencode/pull/70441), [#75515](https://github.com/anomalyco/opencode/pull/75515))
- Match absolute-path permission rules against relative project files, treat custom command arguments as plain text, and keep global `experimental` flags when a project config sets its own. ([#75588](https://github.com/anomalyco/opencode/pull/75588), [#69806](https://github.com/anomalyco/opencode/pull/69806), [#75956](https://github.com/anomalyco/opencode/pull/75956))
- Move automations with their session across projects, only auto-warm models with explicit prompt caching (skipping late pings after expiry), and stop prompt-cache warming for archived, moved, or failed sessions. ([#72715](https://github.com/anomalyco/opencode/pull/72715), [#75749](https://github.com/anomalyco/opencode/pull/75749), [#75746](https://github.com/anomalyco/opencode/pull/75746), [#68720](https://github.com/anomalyco/opencode/pull/68720), [#76044](https://github.com/anomalyco/opencode/pull/76044))
- Fail fast in `opencode models` and `opencode debug agents` when plugins do not load, honor `--title` with `run --fork`, and redact secret flag values from CLI logs. ([#67954](https://github.com/anomalyco/opencode/pull/67954), [#76368](https://github.com/anomalyco/opencode/pull/76368), [#72487](https://github.com/anomalyco/opencode/pull/72487))
- Respect case-insensitive environment variable overrides on Windows. Thanks @Rishav5505. ([#76133](https://github.com/anomalyco/opencode/pull/76133))
- Provide `nmedit` for Ghostty in the Nix build on Darwin. Thanks @bujishx. ([#75250](https://github.com/anomalyco/opencode/pull/75250))

### TUI

#### Improvements

- Added `Revert (keep files)` to the message dialog. Thanks @maharshi365. ([#76246](https://github.com/anomalyco/opencode/pull/76246))
- Added `/side` as an alias for `/btw`, and replaced the deprecated `model.dialog.usage` keybind (`ctrl+u`) with `/usage`. ([#76909](https://github.com/anomalyco/opencode/pull/76909), [#69819](https://github.com/anomalyco/opencode/pull/69819))
- Added a guided `claude auth login` setup step and readiness check for Claude Agent in `/connect`, and improved search matching for Google AI Ultra. ([#76361](https://github.com/anomalyco/opencode/pull/76361), [#75797](https://github.com/anomalyco/opencode/pull/75797))

#### Bug fixes

- Fixed full-page and half-page scrolling, math rendering in `/btw` and reasoning blocks, `@skill-id` mentions without the popup, and stash titles. ([#69374](https://github.com/anomalyco/opencode/pull/69374), [#71493](https://github.com/anomalyco/opencode/pull/71493), [#71331](https://github.com/anomalyco/opencode/pull/71331), [#67988](https://github.com/anomalyco/opencode/pull/67988))
- Fixed stale busy indicators after failed runs, background subagent activity summaries, staged-revert messages appearing in fork dialogs, and queued config saves. ([#73288](https://github.com/anomalyco/opencode/pull/73288), [#71540](https://github.com/anomalyco/opencode/pull/71540), [#71885](https://github.com/anomalyco/opencode/pull/71885), [#68405](https://github.com/anomalyco/opencode/pull/68405))
- Fixed ACP session handling: remove MCP servers on close, assign unique IDs per assistant text part, emit text/reasoning from end events, report legacy `modes` and default pinned variants, and preserve slash-command argument whitespace. ([#71965](https://github.com/anomalyco/opencode/pull/71965), [#76172](https://github.com/anomalyco/opencode/pull/76172), [#76121](https://github.com/anomalyco/opencode/pull/76121), [#68550](https://github.com/anomalyco/opencode/pull/68550), [#71015](https://github.com/anomalyco/opencode/pull/71015), [#69012](https://github.com/anomalyco/opencode/pull/69012))

### Desktop

#### Improvements

- Long user prompts now fold behind `Read more` by default, and pastes over 16 KiB or 200 lines attach as text files to keep the composer responsive. ([#75303](https://github.com/anomalyco/opencode/pull/75303))
- Reduced Desktop and Web bundle size, startup latency, and per-frame allocations across the session view, terminal, pickers, and Markdown renderer. ([#75404](https://github.com/anomalyco/opencode/pull/75404), [#75406](https://github.com/anomalyco/opencode/pull/75406), [#75426](https://github.com/anomalyco/opencode/pull/75426), [#75437](https://github.com/anomalyco/opencode/pull/75437))
- Automatically fall back to the CPU renderer after repeated GPU launch crashes with a recovery notice, and gate `Slug` text rendering on a settled hardware GPU. ([#75985](https://github.com/anomalyco/opencode/pull/75985), [#75968](https://github.com/anomalyco/opencode/pull/75968))
- Flattened the project switcher, added middle-click to close drafts or quick-hide sessions, added non-image file paste on Web, and preserved scroll positions in Markdown preview and Media panels. ([#75706](https://github.com/anomalyco/opencode/pull/75706), [#75782](https://github.com/anomalyco/opencode/pull/75782), [#76855](https://github.com/anomalyco/opencode/pull/76855), [#76811](https://github.com/anomalyco/opencode/pull/76811))
- Switched TLS to `aws-lc-rs` with P-521 root certificate support, bumped the embedded browser engine, and added OS 24-hour clock timestamps and Windows system spellcheck language defaults. ([#76933](https://github.com/anomalyco/opencode/pull/76933), [#76729](https://github.com/anomalyco/opencode/pull/76729), [#76571](https://github.com/anomalyco/opencode/pull/76571), [#75098](https://github.com/anomalyco/opencode/pull/75098))
- Improved accessibility, screen-reader labels, reduced-motion spinners, terminal touch scrolling, and F10 / Left Alt menu handling on Windows and Linux. ([#74217](https://github.com/anomalyco/opencode/pull/74217), [#75155](https://github.com/anomalyco/opencode/pull/75155), [#76575](https://github.com/anomalyco/opencode/pull/76575), [#75356](https://github.com/anomalyco/opencode/pull/75356), [#76554](https://github.com/anomalyco/opencode/pull/76554))

#### Bug fixes

- Render plugin images inside virtual list rows. Thanks @zishuQ. ([#76588](https://github.com/anomalyco/opencode/pull/76588))
- Fixed `/fork` when older history is unloaded, preserved mention pills and comments across queued prompt undo/edit, and fixed history gap detection, timeline scroll jumps, and full-text search matches past 400 bytes. ([#75053](https://github.com/anomalyco/opencode/pull/75053), [#75412](https://github.com/anomalyco/opencode/pull/75412), [#76589](https://github.com/anomalyco/opencode/pull/76589), [#76558](https://github.com/anomalyco/opencode/pull/76558), [#77001](https://github.com/anomalyco/opencode/pull/77001))
- Showed nested subagents and idle subagent parents in the activity list, and hid the open-tab bar while showing shortcut hints in recent sidebar mode. ([#77065](https://github.com/anomalyco/opencode/pull/77065), [#77069](https://github.com/anomalyco/opencode/pull/77069), [#77070](https://github.com/anomalyco/opencode/pull/77070), [#77078](https://github.com/anomalyco/opencode/pull/77078))
- Kept Web replies marked unread while the tab is hidden or unfocused, and fixed the free-usage-limit notice text. ([#77024](https://github.com/anomalyco/opencode/pull/77024), [#77055](https://github.com/anomalyco/opencode/pull/77055))

### SDK

#### Bug fixes

- Narrowed `VoiceWebSocketTransport.expiresAt` to a finite number of Unix seconds, and returned a decode error instead of throwing on out-of-range timestamps. ([#76013](https://github.com/anomalyco/opencode/pull/76013), [#75521](https://github.com/anomalyco/opencode/pull/75521))
- Removed the experimental `client.experimental.location.scratch` endpoint. ([#75716](https://github.com/anomalyco/opencode/pull/75716))

### Extensions

#### Improvements

- Disk and MCP skills now load before external plugins so plugins can inspect or override them, and MCP skills include servers from attached clients. ([#76371](https://github.com/anomalyco/opencode/pull/76371), [#77016](https://github.com/anomalyco/opencode/pull/77016))
- Added polling fallback for MCP event streams on servers without push delivery. ([#75813](https://github.com/anomalyco/opencode/pull/75813))

#### Bug fixes

- Improved MCP recovery for stdio negotiation, pooled catalog refresh on reconnect, and rejected OAuth `invalid_client` registrations. ([#70483](https://github.com/anomalyco/opencode/pull/70483), [#76647](https://github.com/anomalyco/opencode/pull/76647), [#76199](https://github.com/anomalyco/opencode/pull/76199))
- Fixed local plugin reloads through symlinked folders, preserved plugin sign-in rejection errors, and stopped listing native TUI plugins as GUI plugins. ([#76149](https://github.com/anomalyco/opencode/pull/76149), [#68734](https://github.com/anomalyco/opencode/pull/68734), [#74971](https://github.com/anomalyco/opencode/pull/74971))

## v2.6.7 — 2026-12-22

### Highlights

- **Persistent mode on more models**: The `Persistent` variant is now available on Responses API models that support it, keeping the agent working through a task to a verified result. ([#74258](https://github.com/anomalyco/opencode/pull/74258))
- **Export sessions as Markdown**: Export full transcripts as Markdown or JSON from the `Export` menu or command palette on Desktop and OpenCode Web. ([#74448](https://github.com/anomalyco/opencode/pull/74448))
- **Inline HTML previews**: Preview local HTML files right inside `Files` instead of leaving the panel, with live CSS, JS, assets, and links on Desktop. ([#72714](https://github.com/anomalyco/opencode/pull/72714))
- **Screen-reader mode**: Choose `Auto`, `On`, or `Off` under `Settings → Appearance → Screen reader` for native browse mode and thinking or stopping cues. ([#74793](https://github.com/anomalyco/opencode/pull/74793), [#74804](https://github.com/anomalyco/opencode/pull/74804))

### Core

#### Improvements

- Offer `Persistent` on Responses API models declaring `disabled` effort, with per-API effort lists and no subagent inheritance. ([#74258](https://github.com/anomalyco/opencode/pull/74258))
- Support Azure OpenAI and Google Vertex AI in `decision()` and `decisions` using existing auth. ([#74378](https://github.com/anomalyco/opencode/pull/74378))
- Graduate OpenID Connect sign-in status in `/connect` and Desktop out of `experimental.identity_status`. ([#74415](https://github.com/anomalyco/opencode/pull/74415))
- Enrich built-in LiteLLM models from `models.dev` (keeping overrides), and add opt-in separate sign-ins and catalogs for named gateways (`experimental.litellm_gateways`). Thanks [@alilxxey](https://github.com/alilxxey). ([#71623](https://github.com/anomalyco/opencode/pull/71623), [#74424](https://github.com/anomalyco/opencode/pull/74424))
- Raise the Code Mode `tools.shell` output cap to 1 MiB and remove its line cap. ([#74292](https://github.com/anomalyco/opencode/pull/74292))
- Add `"titles"` and `"updates"` to Claude `thinking.display` on Anthropic Messages and Bedrock Converse. ([#74847](https://github.com/anomalyco/opencode/pull/74847))
- Refresh bundled `models.dev` catalogs (Anthropic, OpenCode, and built-in snapshot). ([#75028](https://github.com/anomalyco/opencode/pull/75028))
- Remove the opt-in `env_secrets` (including `Settings → Secrets`, `/secret`, and stored values on upgrade), `idle_compaction`, and `wait` experiments. ([#74135](https://github.com/anomalyco/opencode/pull/74135), [#74413](https://github.com/anomalyco/opencode/pull/74413), [#74716](https://github.com/anomalyco/opencode/pull/74716), [#74736](https://github.com/anomalyco/opencode/pull/74736))

#### Bug fixes

- Watch local plugins' `./gui-experimental` folders for edits so remote and OpenCode Web clients reload without restarting. ([#73905](https://github.com/anomalyco/opencode/pull/73905))
- Report exhausted quotas to ACP as `-32003`, forward updates after background work resumes, and route permissions to the nearest listener. Thanks [@maharshi365](https://github.com/maharshi365). ([#73743](https://github.com/anomalyco/opencode/pull/73743), [#74441](https://github.com/anomalyco/opencode/pull/74441))
- Read `reasoning_effort_levels` and `default_reasoning_effort` from LiteLLM's `/v1/model/info`. Thanks [@ms1design](https://github.com/ms1design). ([#69752](https://github.com/anomalyco/opencode/pull/69752))
- Keep MCP OAuth sessions intact on refresh: invalidate refused credentials in place after a 401, accept `code` error fields, retry `invalid_scope` without `scope`, and avoid starting new refreshes while closing. ([#74368](https://github.com/anomalyco/opencode/pull/74368))
- Omit `?codemode=false` on `agenttools.wolfram.com` and `mcp.launchdarkly.com` MCP URLs. ([#74439](https://github.com/anomalyco/opencode/pull/74439))
- Allow `apiKey: false` on Amazon Bedrock so caller `authorization` headers pass through, and keep Vertex and inherited Bedrock settings out of unrelated providers. ([#70736](https://github.com/anomalyco/opencode/pull/70736), [#74596](https://github.com/anomalyco/opencode/pull/74596), [#74896](https://github.com/anomalyco/opencode/pull/74896))
- Keep Chat Completions history valid for strict templates and separate streamed parallel tool calls that reuse an `index` with a new `id`. ([#74387](https://github.com/anomalyco/opencode/pull/74387))
- Fail Anthropic Messages streams on retryable `schema_enforcement_failed` errors, and keep caller system prompts on stateless Claude Agent `llm()` calls. ([#73127](https://github.com/anomalyco/opencode/pull/73127), [#74842](https://github.com/anomalyco/opencode/pull/74842))
- Reuse one `claude` process per connection for Claude Agent web searches in an empty cache folder (5 min idle, separate 1 min startup and search timeouts), evicting failed startups and surfacing errors. ([#74882](https://github.com/anomalyco/opencode/pull/74882), [#74993](https://github.com/anomalyco/opencode/pull/74993), [#75024](https://github.com/anomalyco/opencode/pull/75024))
- Keep the prior catalog when `models.dev` returns no usable providers, and show specific errors when web search is disabled or unconfigured. ([#70497](https://github.com/anomalyco/opencode/pull/70497), [#74828](https://github.com/anomalyco/opencode/pull/74828))
- Stop `opencode run` hanging on queued unwoken prompts (2 s grace period), and keep ID ordering past 4,095/ms. ([#74358](https://github.com/anomalyco/opencode/pull/74358), [#74399](https://github.com/anomalyco/opencode/pull/74399))
- Render empty enums as `never` in Code Mode signatures, avoid duplicate `UnknownTool` suggestions, reject `read` `limit: 0` before permissions, and keep wrapped tool error messages on truncation. ([#72674](https://github.com/anomalyco/opencode/pull/72674), [#73502](https://github.com/anomalyco/opencode/pull/73502), [#74435](https://github.com/anomalyco/opencode/pull/74435), [#74479](https://github.com/anomalyco/opencode/pull/74479))

### TUI

#### Improvements

- Add `primary` and `both` to `terminal.copy` (`Settings → Terminal → Copy behavior`) for middle-click pasting (defaults to `both` on Linux), ignoring rejecting secondary selections. Thanks [@bornmw](https://github.com/bornmw). ([#32370](https://github.com/anomalyco/opencode/pull/32370), [#75019](https://github.com/anomalyco/opencode/pull/75019))

#### Bug fixes

- Keep `!` shell output visible in `opencode mini` when hiding tools, and fix line wrapping, missing newlines, and duplicate streamed lines. ([#74381](https://github.com/anomalyco/opencode/pull/74381))
- Preserve live session updates across replays and concurrent refreshes in the TUI and `@opencode/client/solid`. ([#74465](https://github.com/anomalyco/opencode/pull/74465))

### Desktop

#### Improvements

- Export sessions via `Export → JSON`, `Export → Markdown`, or `Export session as Markdown` on Desktop and OpenCode Web (`/export` stays JSON). ([#74448](https://github.com/anomalyco/opencode/pull/74448))
- Preview local `.html` and `.htm` files inline in `Files`—live CSS, JS, assets, and links on Desktop, static preview on OpenCode Web—keeping `Open in browser`. ([#72714](https://github.com/anomalyco/opencode/pull/72714))
- Add `Settings → Appearance → Screen reader` (`Auto` default, `On`, `Off`), thinking and stopping cues, and native browse mode. ([#74793](https://github.com/anomalyco/opencode/pull/74793), [#74804](https://github.com/anomalyco/opencode/pull/74804))
- Show clearer permission prompts: MCP argument summaries, artifact title, destination, and visibility, and automation scopes above an expandable `Script` section. ([#73635](https://github.com/anomalyco/opencode/pull/73635), [#74251](https://github.com/anomalyco/opencode/pull/74251))
- Show a model details card (`Provider`, `Context`, capabilities) on hover or arrow-key highlight, display serving providers in the composer, `Favorites`, and `Recent`, widen the preset menu, and search name and version in any order (removing the `Fast and Flex` notice). ([#73848](https://github.com/anomalyco/opencode/pull/73848), [#73888](https://github.com/anomalyco/opencode/pull/73888), [#73900](https://github.com/anomalyco/opencode/pull/73900))
- Add opt-in `Settings → Experimental → Unified search` (`All`, `Sessions`, `Commands`, `All projects`, `Archived`), and rank title matches first in session search by default. ([#73672](https://github.com/anomalyco/opencode/pull/73672), [#74357](https://github.com/anomalyco/opencode/pull/74357))
- Translate sidebar labels and menus across all 63 locales, and animate inline file diff expand and collapse smoothly. ([#73750](https://github.com/anomalyco/opencode/pull/73750), [#74069](https://github.com/anomalyco/opencode/pull/74069))
- Play audio and video inline in the experimental `Media` tab (Linux audio is play/stop only), expand GUI plugin SDK media controls, show text before thumbnails load in `Media in the timeline` on Desktop, and remove the composer media pill (keeping `Media` and `/media`). ([#74449](https://github.com/anomalyco/opencode/pull/74449), [#74524](https://github.com/anomalyco/opencode/pull/74524), [#74928](https://github.com/anomalyco/opencode/pull/74928))
- Add `⋯ → Sign out` with confirmation for signed-in MCP servers in `MCPs` and `Settings → Extensions → MCPs`. ([#74812](https://github.com/anomalyco/opencode/pull/74812))
- Faster startup, saves, and update restarts via prewarmed themes, fonts, and macOS GPU caches, deferred and precompiled built-in plugins, and streamed storage reads. ([#73758](https://github.com/anomalyco/opencode/pull/73758), [#73767](https://github.com/anomalyco/opencode/pull/73767), [#73803](https://github.com/anomalyco/opencode/pull/73803), [#73838](https://github.com/anomalyco/opencode/pull/73838), [#73857](https://github.com/anomalyco/opencode/pull/73857), [#73869](https://github.com/anomalyco/opencode/pull/73869), [#73997](https://github.com/anomalyco/opencode/pull/73997), [#74269](https://github.com/anomalyco/opencode/pull/74269), [#74451](https://github.com/anomalyco/opencode/pull/74451), [#74648](https://github.com/anomalyco/opencode/pull/74648), [#74667](https://github.com/anomalyco/opencode/pull/74667), [#74669](https://github.com/anomalyco/opencode/pull/74669), [#74670](https://github.com/anomalyco/opencode/pull/74670), [#74671](https://github.com/anomalyco/opencode/pull/74671), [#74672](https://github.com/anomalyco/opencode/pull/74672), [#74674](https://github.com/anomalyco/opencode/pull/74674), [#74675](https://github.com/anomalyco/opencode/pull/74675), [#74721](https://github.com/anomalyco/opencode/pull/74721), [#74778](https://github.com/anomalyco/opencode/pull/74778), [#74921](https://github.com/anomalyco/opencode/pull/74921), [#74924](https://github.com/anomalyco/opencode/pull/74924), [#74937](https://github.com/anomalyco/opencode/pull/74937), [#75014](https://github.com/anomalyco/opencode/pull/75014), [#75025](https://github.com/anomalyco/opencode/pull/75025), [#75041](https://github.com/anomalyco/opencode/pull/75041))
- Faster rendering and fewer idle wakeups across Markdown, code, diffs, charts, and media, pausing hidden clocks, spinners, and streams. ([#73754](https://github.com/anomalyco/opencode/pull/73754), [#73757](https://github.com/anomalyco/opencode/pull/73757), [#73760](https://github.com/anomalyco/opencode/pull/73760), [#73766](https://github.com/anomalyco/opencode/pull/73766), [#73768](https://github.com/anomalyco/opencode/pull/73768), [#73771](https://github.com/anomalyco/opencode/pull/73771), [#73777](https://github.com/anomalyco/opencode/pull/73777), [#73789](https://github.com/anomalyco/opencode/pull/73789), [#73812](https://github.com/anomalyco/opencode/pull/73812), [#73832](https://github.com/anomalyco/opencode/pull/73832), [#73852](https://github.com/anomalyco/opencode/pull/73852), [#73853](https://github.com/anomalyco/opencode/pull/73853), [#73862](https://github.com/anomalyco/opencode/pull/73862), [#73866](https://github.com/anomalyco/opencode/pull/73866), [#73871](https://github.com/anomalyco/opencode/pull/73871), [#73872](https://github.com/anomalyco/opencode/pull/73872), [#73928](https://github.com/anomalyco/opencode/pull/73928), [#73937](https://github.com/anomalyco/opencode/pull/73937), [#73983](https://github.com/anomalyco/opencode/pull/73983), [#73996](https://github.com/anomalyco/opencode/pull/73996), [#74003](https://github.com/anomalyco/opencode/pull/74003), [#74012](https://github.com/anomalyco/opencode/pull/74012), [#74054](https://github.com/anomalyco/opencode/pull/74054), [#74057](https://github.com/anomalyco/opencode/pull/74057), [#74086](https://github.com/anomalyco/opencode/pull/74086), [#74123](https://github.com/anomalyco/opencode/pull/74123), [#74137](https://github.com/anomalyco/opencode/pull/74137), [#74163](https://github.com/anomalyco/opencode/pull/74163), [#74209](https://github.com/anomalyco/opencode/pull/74209), [#74233](https://github.com/anomalyco/opencode/pull/74233), [#74234](https://github.com/anomalyco/opencode/pull/74234), [#74236](https://github.com/anomalyco/opencode/pull/74236), [#74277](https://github.com/anomalyco/opencode/pull/74277), [#74280](https://github.com/anomalyco/opencode/pull/74280), [#74281](https://github.com/anomalyco/opencode/pull/74281), [#74283](https://github.com/anomalyco/opencode/pull/74283), [#74443](https://github.com/anomalyco/opencode/pull/74443), [#74455](https://github.com/anomalyco/opencode/pull/74455), [#74503](https://github.com/anomalyco/opencode/pull/74503), [#74506](https://github.com/anomalyco/opencode/pull/74506), [#74542](https://github.com/anomalyco/opencode/pull/74542), [#74555](https://github.com/anomalyco/opencode/pull/74555), [#74649](https://github.com/anomalyco/opencode/pull/74649), [#74705](https://github.com/anomalyco/opencode/pull/74705), [#74740](https://github.com/anomalyco/opencode/pull/74740), [#74754](https://github.com/anomalyco/opencode/pull/74754), [#74796](https://github.com/anomalyco/opencode/pull/74796), [#74850](https://github.com/anomalyco/opencode/pull/74850), [#74854](https://github.com/anomalyco/opencode/pull/74854), [#74879](https://github.com/anomalyco/opencode/pull/74879), [#74912](https://github.com/anomalyco/opencode/pull/74912), [#74963](https://github.com/anomalyco/opencode/pull/74963), [#74984](https://github.com/anomalyco/opencode/pull/74984), [#74985](https://github.com/anomalyco/opencode/pull/74985), [#74987](https://github.com/anomalyco/opencode/pull/74987), [#74995](https://github.com/anomalyco/opencode/pull/74995), [#75050](https://github.com/anomalyco/opencode/pull/75050))
- Lighter sidebars, timelines, panels, terminals, browsers, and pickers, plus capped previews for huge pasted messages and idle cache eviction for Office previews. ([#73764](https://github.com/anomalyco/opencode/pull/73764), [#73774](https://github.com/anomalyco/opencode/pull/73774), [#73843](https://github.com/anomalyco/opencode/pull/73843), [#73870](https://github.com/anomalyco/opencode/pull/73870), [#73924](https://github.com/anomalyco/opencode/pull/73924), [#73925](https://github.com/anomalyco/opencode/pull/73925), [#73938](https://github.com/anomalyco/opencode/pull/73938), [#74001](https://github.com/anomalyco/opencode/pull/74001), [#74005](https://github.com/anomalyco/opencode/pull/74005), [#74008](https://github.com/anomalyco/opencode/pull/74008), [#74097](https://github.com/anomalyco/opencode/pull/74097), [#74100](https://github.com/anomalyco/opencode/pull/74100), [#74132](https://github.com/anomalyco/opencode/pull/74132), [#74138](https://github.com/anomalyco/opencode/pull/74138), [#74175](https://github.com/anomalyco/opencode/pull/74175), [#74176](https://github.com/anomalyco/opencode/pull/74176), [#74185](https://github.com/anomalyco/opencode/pull/74185), [#74242](https://github.com/anomalyco/opencode/pull/74242), [#74289](https://github.com/anomalyco/opencode/pull/74289), [#74370](https://github.com/anomalyco/opencode/pull/74370), [#74371](https://github.com/anomalyco/opencode/pull/74371), [#74373](https://github.com/anomalyco/opencode/pull/74373), [#74396](https://github.com/anomalyco/opencode/pull/74396), [#74398](https://github.com/anomalyco/opencode/pull/74398), [#74401](https://github.com/anomalyco/opencode/pull/74401), [#74402](https://github.com/anomalyco/opencode/pull/74402), [#74412](https://github.com/anomalyco/opencode/pull/74412), [#74414](https://github.com/anomalyco/opencode/pull/74414), [#74416](https://github.com/anomalyco/opencode/pull/74416), [#74423](https://github.com/anomalyco/opencode/pull/74423), [#74444](https://github.com/anomalyco/opencode/pull/74444), [#74467](https://github.com/anomalyco/opencode/pull/74467), [#74470](https://github.com/anomalyco/opencode/pull/74470), [#74488](https://github.com/anomalyco/opencode/pull/74488), [#74495](https://github.com/anomalyco/opencode/pull/74495), [#74522](https://github.com/anomalyco/opencode/pull/74522), [#74523](https://github.com/anomalyco/opencode/pull/74523), [#74539](https://github.com/anomalyco/opencode/pull/74539), [#74550](https://github.com/anomalyco/opencode/pull/74550), [#74560](https://github.com/anomalyco/opencode/pull/74560), [#74562](https://github.com/anomalyco/opencode/pull/74562), [#74565](https://github.com/anomalyco/opencode/pull/74565), [#74568](https://github.com/anomalyco/opencode/pull/74568), [#74569](https://github.com/anomalyco/opencode/pull/74569), [#74579](https://github.com/anomalyco/opencode/pull/74579), [#74581](https://github.com/anomalyco/opencode/pull/74581), [#74597](https://github.com/anomalyco/opencode/pull/74597), [#74603](https://github.com/anomalyco/opencode/pull/74603), [#74622](https://github.com/anomalyco/opencode/pull/74622), [#74627](https://github.com/anomalyco/opencode/pull/74627), [#74636](https://github.com/anomalyco/opencode/pull/74636), [#74639](https://github.com/anomalyco/opencode/pull/74639), [#74643](https://github.com/anomalyco/opencode/pull/74643), [#74655](https://github.com/anomalyco/opencode/pull/74655), [#74690](https://github.com/anomalyco/opencode/pull/74690), [#74730](https://github.com/anomalyco/opencode/pull/74730), [#74741](https://github.com/anomalyco/opencode/pull/74741), [#74897](https://github.com/anomalyco/opencode/pull/74897), [#74898](https://github.com/anomalyco/opencode/pull/74898), [#74903](https://github.com/anomalyco/opencode/pull/74903), [#74908](https://github.com/anomalyco/opencode/pull/74908), [#74917](https://github.com/anomalyco/opencode/pull/74917), [#74919](https://github.com/anomalyco/opencode/pull/74919), [#74925](https://github.com/anomalyco/opencode/pull/74925), [#74935](https://github.com/anomalyco/opencode/pull/74935), [#74962](https://github.com/anomalyco/opencode/pull/74962), [#74989](https://github.com/anomalyco/opencode/pull/74989), [#75006](https://github.com/anomalyco/opencode/pull/75006), [#75010](https://github.com/anomalyco/opencode/pull/75010), [#75034](https://github.com/anomalyco/opencode/pull/75034))
- Faster search, mentions, large workspaces, plugins, MCP Apps, shortcuts, and log export redaction. ([#73797](https://github.com/anomalyco/opencode/pull/73797), [#73798](https://github.com/anomalyco/opencode/pull/73798), [#73800](https://github.com/anomalyco/opencode/pull/73800), [#73802](https://github.com/anomalyco/opencode/pull/73802), [#73830](https://github.com/anomalyco/opencode/pull/73830), [#73831](https://github.com/anomalyco/opencode/pull/73831), [#73833](https://github.com/anomalyco/opencode/pull/73833), [#73834](https://github.com/anomalyco/opencode/pull/73834), [#73837](https://github.com/anomalyco/opencode/pull/73837), [#73851](https://github.com/anomalyco/opencode/pull/73851), [#73863](https://github.com/anomalyco/opencode/pull/73863), [#73877](https://github.com/anomalyco/opencode/pull/73877), [#73879](https://github.com/anomalyco/opencode/pull/73879), [#73994](https://github.com/anomalyco/opencode/pull/73994), [#74004](https://github.com/anomalyco/opencode/pull/74004), [#74019](https://github.com/anomalyco/opencode/pull/74019), [#74020](https://github.com/anomalyco/opencode/pull/74020), [#74021](https://github.com/anomalyco/opencode/pull/74021), [#74023](https://github.com/anomalyco/opencode/pull/74023), [#74045](https://github.com/anomalyco/opencode/pull/74045), [#74053](https://github.com/anomalyco/opencode/pull/74053), [#74061](https://github.com/anomalyco/opencode/pull/74061), [#74062](https://github.com/anomalyco/opencode/pull/74062), [#74078](https://github.com/anomalyco/opencode/pull/74078), [#74085](https://github.com/anomalyco/opencode/pull/74085), [#74101](https://github.com/anomalyco/opencode/pull/74101), [#74116](https://github.com/anomalyco/opencode/pull/74116), [#74134](https://github.com/anomalyco/opencode/pull/74134), [#74142](https://github.com/anomalyco/opencode/pull/74142), [#74171](https://github.com/anomalyco/opencode/pull/74171), [#74179](https://github.com/anomalyco/opencode/pull/74179), [#74208](https://github.com/anomalyco/opencode/pull/74208), [#74211](https://github.com/anomalyco/opencode/pull/74211), [#74213](https://github.com/anomalyco/opencode/pull/74213), [#74239](https://github.com/anomalyco/opencode/pull/74239), [#74409](https://github.com/anomalyco/opencode/pull/74409), [#74431](https://github.com/anomalyco/opencode/pull/74431), [#74464](https://github.com/anomalyco/opencode/pull/74464), [#74466](https://github.com/anomalyco/opencode/pull/74466), [#74483](https://github.com/anomalyco/opencode/pull/74483), [#74487](https://github.com/anomalyco/opencode/pull/74487), [#74505](https://github.com/anomalyco/opencode/pull/74505), [#74527](https://github.com/anomalyco/opencode/pull/74527), [#74530](https://github.com/anomalyco/opencode/pull/74530), [#74533](https://github.com/anomalyco/opencode/pull/74533), [#74534](https://github.com/anomalyco/opencode/pull/74534), [#74547](https://github.com/anomalyco/opencode/pull/74547), [#74552](https://github.com/anomalyco/opencode/pull/74552), [#74598](https://github.com/anomalyco/opencode/pull/74598), [#74600](https://github.com/anomalyco/opencode/pull/74600), [#74605](https://github.com/anomalyco/opencode/pull/74605), [#74623](https://github.com/anomalyco/opencode/pull/74623), [#74628](https://github.com/anomalyco/opencode/pull/74628), [#74642](https://github.com/anomalyco/opencode/pull/74642), [#74645](https://github.com/anomalyco/opencode/pull/74645), [#74646](https://github.com/anomalyco/opencode/pull/74646), [#74653](https://github.com/anomalyco/opencode/pull/74653), [#74662](https://github.com/anomalyco/opencode/pull/74662), [#74734](https://github.com/anomalyco/opencode/pull/74734), [#74749](https://github.com/anomalyco/opencode/pull/74749), [#74775](https://github.com/anomalyco/opencode/pull/74775), [#74873](https://github.com/anomalyco/opencode/pull/74873), [#74894](https://github.com/anomalyco/opencode/pull/74894), [#74906](https://github.com/anomalyco/opencode/pull/74906), [#74913](https://github.com/anomalyco/opencode/pull/74913), [#74944](https://github.com/anomalyco/opencode/pull/74944), [#74983](https://github.com/anomalyco/opencode/pull/74983), [#75003](https://github.com/anomalyco/opencode/pull/75003), [#75008](https://github.com/anomalyco/opencode/pull/75008), [#75011](https://github.com/anomalyco/opencode/pull/75011), [#75013](https://github.com/anomalyco/opencode/pull/75013), [#75026](https://github.com/anomalyco/opencode/pull/75026), [#75057](https://github.com/anomalyco/opencode/pull/75057))
- Faster OpenCode Web startup by preloading core scripts and lazy-loading menus, panels, dialogs, previews, plugins, themes, icons, and `Settings`. ([#73864](https://github.com/anomalyco/opencode/pull/73864), [#73880](https://github.com/anomalyco/opencode/pull/73880), [#73882](https://github.com/anomalyco/opencode/pull/73882), [#73883](https://github.com/anomalyco/opencode/pull/73883), [#73885](https://github.com/anomalyco/opencode/pull/73885), [#73939](https://github.com/anomalyco/opencode/pull/73939), [#73948](https://github.com/anomalyco/opencode/pull/73948), [#73967](https://github.com/anomalyco/opencode/pull/73967), [#73969](https://github.com/anomalyco/opencode/pull/73969), [#74014](https://github.com/anomalyco/opencode/pull/74014), [#74015](https://github.com/anomalyco/opencode/pull/74015), [#74018](https://github.com/anomalyco/opencode/pull/74018), [#74027](https://github.com/anomalyco/opencode/pull/74027), [#74028](https://github.com/anomalyco/opencode/pull/74028), [#74033](https://github.com/anomalyco/opencode/pull/74033), [#74034](https://github.com/anomalyco/opencode/pull/74034), [#74035](https://github.com/anomalyco/opencode/pull/74035), [#74043](https://github.com/anomalyco/opencode/pull/74043), [#74044](https://github.com/anomalyco/opencode/pull/74044), [#74056](https://github.com/anomalyco/opencode/pull/74056), [#74058](https://github.com/anomalyco/opencode/pull/74058), [#74063](https://github.com/anomalyco/opencode/pull/74063), [#74071](https://github.com/anomalyco/opencode/pull/74071), [#74072](https://github.com/anomalyco/opencode/pull/74072), [#74079](https://github.com/anomalyco/opencode/pull/74079), [#74080](https://github.com/anomalyco/opencode/pull/74080), [#74083](https://github.com/anomalyco/opencode/pull/74083), [#74084](https://github.com/anomalyco/opencode/pull/74084), [#74087](https://github.com/anomalyco/opencode/pull/74087), [#74098](https://github.com/anomalyco/opencode/pull/74098), [#74110](https://github.com/anomalyco/opencode/pull/74110), [#74112](https://github.com/anomalyco/opencode/pull/74112), [#74114](https://github.com/anomalyco/opencode/pull/74114), [#74115](https://github.com/anomalyco/opencode/pull/74115), [#74117](https://github.com/anomalyco/opencode/pull/74117), [#74118](https://github.com/anomalyco/opencode/pull/74118), [#74133](https://github.com/anomalyco/opencode/pull/74133), [#74139](https://github.com/anomalyco/opencode/pull/74139), [#74140](https://github.com/anomalyco/opencode/pull/74140), [#74144](https://github.com/anomalyco/opencode/pull/74144), [#74145](https://github.com/anomalyco/opencode/pull/74145), [#74146](https://github.com/anomalyco/opencode/pull/74146), [#74165](https://github.com/anomalyco/opencode/pull/74165), [#74170](https://github.com/anomalyco/opencode/pull/74170), [#74173](https://github.com/anomalyco/opencode/pull/74173), [#74177](https://github.com/anomalyco/opencode/pull/74177), [#74178](https://github.com/anomalyco/opencode/pull/74178), [#74218](https://github.com/anomalyco/opencode/pull/74218), [#74220](https://github.com/anomalyco/opencode/pull/74220), [#74221](https://github.com/anomalyco/opencode/pull/74221), [#74223](https://github.com/anomalyco/opencode/pull/74223), [#74249](https://github.com/anomalyco/opencode/pull/74249), [#74250](https://github.com/anomalyco/opencode/pull/74250), [#74267](https://github.com/anomalyco/opencode/pull/74267), [#74282](https://github.com/anomalyco/opencode/pull/74282), [#74485](https://github.com/anomalyco/opencode/pull/74485), [#74525](https://github.com/anomalyco/opencode/pull/74525), [#74553](https://github.com/anomalyco/opencode/pull/74553), [#74561](https://github.com/anomalyco/opencode/pull/74561), [#74585](https://github.com/anomalyco/opencode/pull/74585), [#74604](https://github.com/anomalyco/opencode/pull/74604), [#74609](https://github.com/anomalyco/opencode/pull/74609), [#74614](https://github.com/anomalyco/opencode/pull/74614), [#74615](https://github.com/anomalyco/opencode/pull/74615), [#74660](https://github.com/anomalyco/opencode/pull/74660), [#74661](https://github.com/anomalyco/opencode/pull/74661), [#74692](https://github.com/anomalyco/opencode/pull/74692), [#74701](https://github.com/anomalyco/opencode/pull/74701), [#74702](https://github.com/anomalyco/opencode/pull/74702), [#74709](https://github.com/anomalyco/opencode/pull/74709), [#74712](https://github.com/anomalyco/opencode/pull/74712), [#74713](https://github.com/anomalyco/opencode/pull/74713), [#74714](https://github.com/anomalyco/opencode/pull/74714), [#74717](https://github.com/anomalyco/opencode/pull/74717), [#74728](https://github.com/anomalyco/opencode/pull/74728), [#74729](https://github.com/anomalyco/opencode/pull/74729), [#74731](https://github.com/anomalyco/opencode/pull/74731), [#74732](https://github.com/anomalyco/opencode/pull/74732), [#74735](https://github.com/anomalyco/opencode/pull/74735), [#74755](https://github.com/anomalyco/opencode/pull/74755), [#74756](https://github.com/anomalyco/opencode/pull/74756), [#74763](https://github.com/anomalyco/opencode/pull/74763), [#74772](https://github.com/anomalyco/opencode/pull/74772), [#74773](https://github.com/anomalyco/opencode/pull/74773), [#74779](https://github.com/anomalyco/opencode/pull/74779), [#74798](https://github.com/anomalyco/opencode/pull/74798), [#74801](https://github.com/anomalyco/opencode/pull/74801), [#74814](https://github.com/anomalyco/opencode/pull/74814), [#74816](https://github.com/anomalyco/opencode/pull/74816), [#74830](https://github.com/anomalyco/opencode/pull/74830), [#74843](https://github.com/anomalyco/opencode/pull/74843), [#74844](https://github.com/anomalyco/opencode/pull/74844), [#74857](https://github.com/anomalyco/opencode/pull/74857), [#74887](https://github.com/anomalyco/opencode/pull/74887), [#74888](https://github.com/anomalyco/opencode/pull/74888), [#74889](https://github.com/anomalyco/opencode/pull/74889), [#74890](https://github.com/anomalyco/opencode/pull/74890), [#74891](https://github.com/anomalyco/opencode/pull/74891), [#74892](https://github.com/anomalyco/opencode/pull/74892), [#74893](https://github.com/anomalyco/opencode/pull/74893), [#74900](https://github.com/anomalyco/opencode/pull/74900), [#74945](https://github.com/anomalyco/opencode/pull/74945), [#74952](https://github.com/anomalyco/opencode/pull/74952), [#74956](https://github.com/anomalyco/opencode/pull/74956), [#74959](https://github.com/anomalyco/opencode/pull/74959), [#74960](https://github.com/anomalyco/opencode/pull/74960), [#74961](https://github.com/anomalyco/opencode/pull/74961), [#75030](https://github.com/anomalyco/opencode/pull/75030), [#75037](https://github.com/anomalyco/opencode/pull/75037), [#75049](https://github.com/anomalyco/opencode/pull/75049), [#75054](https://github.com/anomalyco/opencode/pull/75054))
- Smaller Desktop and OpenCode Web bundles via minified scripts, WOFF2 `CommitMono` fonts, and compacted locales, themes, icons, sounds, and plugins. ([#73756](https://github.com/anomalyco/opencode/pull/73756), [#73762](https://github.com/anomalyco/opencode/pull/73762), [#73779](https://github.com/anomalyco/opencode/pull/73779), [#73788](https://github.com/anomalyco/opencode/pull/73788), [#73801](https://github.com/anomalyco/opencode/pull/73801), [#73835](https://github.com/anomalyco/opencode/pull/73835), [#73842](https://github.com/anomalyco/opencode/pull/73842), [#73850](https://github.com/anomalyco/opencode/pull/73850), [#73860](https://github.com/anomalyco/opencode/pull/73860), [#73878](https://github.com/anomalyco/opencode/pull/73878), [#73926](https://github.com/anomalyco/opencode/pull/73926), [#73932](https://github.com/anomalyco/opencode/pull/73932), [#73995](https://github.com/anomalyco/opencode/pull/73995), [#74022](https://github.com/anomalyco/opencode/pull/74022), [#74047](https://github.com/anomalyco/opencode/pull/74047), [#74074](https://github.com/anomalyco/opencode/pull/74074), [#74105](https://github.com/anomalyco/opencode/pull/74105), [#74106](https://github.com/anomalyco/opencode/pull/74106), [#74136](https://github.com/anomalyco/opencode/pull/74136), [#74164](https://github.com/anomalyco/opencode/pull/74164), [#74166](https://github.com/anomalyco/opencode/pull/74166), [#74190](https://github.com/anomalyco/opencode/pull/74190), [#74202](https://github.com/anomalyco/opencode/pull/74202), [#74405](https://github.com/anomalyco/opencode/pull/74405), [#74408](https://github.com/anomalyco/opencode/pull/74408), [#74476](https://github.com/anomalyco/opencode/pull/74476), [#74520](https://github.com/anomalyco/opencode/pull/74520), [#74546](https://github.com/anomalyco/opencode/pull/74546), [#74558](https://github.com/anomalyco/opencode/pull/74558), [#74571](https://github.com/anomalyco/opencode/pull/74571), [#74586](https://github.com/anomalyco/opencode/pull/74586), [#74591](https://github.com/anomalyco/opencode/pull/74591), [#74612](https://github.com/anomalyco/opencode/pull/74612), [#74620](https://github.com/anomalyco/opencode/pull/74620), [#74665](https://github.com/anomalyco/opencode/pull/74665), [#74691](https://github.com/anomalyco/opencode/pull/74691), [#74694](https://github.com/anomalyco/opencode/pull/74694), [#74697](https://github.com/anomalyco/opencode/pull/74697), [#74725](https://github.com/anomalyco/opencode/pull/74725), [#74759](https://github.com/anomalyco/opencode/pull/74759), [#74766](https://github.com/anomalyco/opencode/pull/74766), [#74771](https://github.com/anomalyco/opencode/pull/74771), [#74794](https://github.com/anomalyco/opencode/pull/74794), [#74875](https://github.com/anomalyco/opencode/pull/74875), [#74909](https://github.com/anomalyco/opencode/pull/74909), [#74932](https://github.com/anomalyco/opencode/pull/74932), [#74934](https://github.com/anomalyco/opencode/pull/74934), [#74997](https://github.com/anomalyco/opencode/pull/74997))

#### Bug fixes

- Scope remote GUI plugins to their origin server, and restrict privileged commands and `Console` inspection, `eval`, and `clear` to privileged plugins. ([#73809](https://github.com/anomalyco/opencode/pull/73809), [#73856](https://github.com/anomalyco/opencode/pull/73856), [#73886](https://github.com/anomalyco/opencode/pull/73886), [#73901](https://github.com/anomalyco/opencode/pull/73901))
- Fix remote and OpenCode Web plugin `Store` persistence, raise the fetch timeout to 180 s with files, isolate fetch errors, polish trust prompts, and stop duplicate bundle downloads. ([#73904](https://github.com/anomalyco/opencode/pull/73904), [#73971](https://github.com/anomalyco/opencode/pull/73971))
- Fix plugin footer items in message menus, `session.row` menu entries, `ui.fileTree`, `AddCodeBlock` for custom fenced languages (including `diff`/`patch`), `composer.before` redraws, `Store.Value`/`SessionValue`, mention selection after close, and safe folder creation in `App.WriteDataFileAsync`. ([#73952](https://github.com/anomalyco/opencode/pull/73952), [#74000](https://github.com/anomalyco/opencode/pull/74000), [#74152](https://github.com/anomalyco/opencode/pull/74152), [#74193](https://github.com/anomalyco/opencode/pull/74193), [#74385](https://github.com/anomalyco/opencode/pull/74385), [#74817](https://github.com/anomalyco/opencode/pull/74817), [#74967](https://github.com/anomalyco/opencode/pull/74967), [#74969](https://github.com/anomalyco/opencode/pull/74969))
- Fix sidebar toggle transitions, hover-peek context menus, flicker-free tab dragging (including macOS full-screen Space switches), large-sidebar section jumps (plus Mermaid self-loops), and keeping dragged sessions inside their project group under `Manual` + `Group by → Project`. ([#73806](https://github.com/anomalyco/opencode/pull/73806), [#73991](https://github.com/anomalyco/opencode/pull/73991), [#74386](https://github.com/anomalyco/opencode/pull/74386), [#74421](https://github.com/anomalyco/opencode/pull/74421), [#74544](https://github.com/anomalyco/opencode/pull/74544), [#74860](https://github.com/anomalyco/opencode/pull/74860))
- Keep saved per-server sidebar projects on cold load, preserve draft project selections on inactive servers, clear lists on server removal, show forked/adopted sessions in `Recent`, and open Home's `Edit project` on the row's server. ([#74253](https://github.com/anomalyco/opencode/pull/74253), [#74859](https://github.com/anomalyco/opencode/pull/74859), [#74869](https://github.com/anomalyco/opencode/pull/74869))
- Apply `Settings → Preferences → General → Worktree` consistently across new tabs, added projects, the open new-session tab, and remotes, remembering the last-used worktree path. ([#72381](https://github.com/anomalyco/opencode/pull/72381), [#74314](https://github.com/anomalyco/opencode/pull/74314), [#74619](https://github.com/anomalyco/opencode/pull/74619), [#74768](https://github.com/anomalyco/opencode/pull/74768), [#74822](https://github.com/anomalyco/opencode/pull/74822))
- Keep terminal prompt, cursor, and IME text visible in narrow or short panes, support Kitty keyboard protocol repeats/releases, clear held keys on focus loss, set terminal IME purpose, and retain finished background shell output across eviction or restart. ([#73811](https://github.com/anomalyco/opencode/pull/73811), [#73956](https://github.com/anomalyco/opencode/pull/73956), [#74521](https://github.com/anomalyco/opencode/pull/74521), [#74573](https://github.com/anomalyco/opencode/pull/74573))
- Stop retrying MCP connections for missing locations, auto-refresh MCP lists on status changes, show configured server names in the session location menu (redacting credentials), and keep the main window open instead of switching to the connect screen when the local server is disabled. ([#73899](https://github.com/anomalyco/opencode/pull/73899), [#74041](https://github.com/anomalyco/opencode/pull/74041), [#74229](https://github.com/anomalyco/opencode/pull/74229), [#74513](https://github.com/anomalyco/opencode/pull/74513))
- Scope pending-prompt outbox storage per connection, preserve the saved server on reload, and stop `Waiting to send…` stalls, duplicate toasts, and stale connection state. ([#74161](https://github.com/anomalyco/opencode/pull/74161), [#74540](https://github.com/anomalyco/opencode/pull/74540))
- Show the `GO` badge in the wide composer model button, stop `Backspace` from unfavoriting on empty search, keep the session's current model and effort when sending unchanged, and scroll agent, effort, and speed pickers on narrow screens. ([#73858](https://github.com/anomalyco/opencode/pull/73858), [#74094](https://github.com/anomalyco/opencode/pull/74094), [#74160](https://github.com/anomalyco/opencode/pull/74160), [#74198](https://github.com/anomalyco/opencode/pull/74198))
- Remove linked mentions with attachments (restore on undo), preserve composer scroll across switches, hold stop requests until an idle prompt delivers, and keep `/btw` side tabs anchored and closable across subagents. ([#74181](https://github.com/anomalyco/opencode/pull/74181), [#74194](https://github.com/anomalyco/opencode/pull/74194), [#74635](https://github.com/anomalyco/opencode/pull/74635), [#74824](https://github.com/anomalyco/opencode/pull/74824), [#74958](https://github.com/anomalyco/opencode/pull/74958))
- Keep the prompt footer visible while expanding folded messages, allow selecting multiline pending question text, replace single-select question radios with a brief advance pause, and honor `Wrap code blocks` in the question dock. ([#73208](https://github.com/anomalyco/opencode/pull/73208), [#73979](https://github.com/anomalyco/opencode/pull/73979), [#74315](https://github.com/anomalyco/opencode/pull/74315), [#74819](https://github.com/anomalyco/opencode/pull/74819))
- Fix code-block overflow detection across scales (with an overlay scrollbar and fade), RTL Markdown/table direction, flickering image thumbnails, expired local PDF reload URLs, and `Files`/`Review` filter focus. ([#73894](https://github.com/anomalyco/opencode/pull/73894), [#73907](https://github.com/anomalyco/opencode/pull/73907), [#74224](https://github.com/anomalyco/opencode/pull/74224), [#74676](https://github.com/anomalyco/opencode/pull/74676), [#74818](https://github.com/anomalyco/opencode/pull/74818), [#74820](https://github.com/anomalyco/opencode/pull/74820))
- Wrap disabled-link hints in the browser's `More tools` menu, keep plugin editors mounted during text context menus, add `Copy link` on the address bar, detect XDG/Flatpak Firefox profiles on Linux, exempt `awaitPromise` browser calls from the 5 s watchdog, and defer GPU browser surfaces while rendering Office previews on CPU. ([#74168](https://github.com/anomalyco/opencode/pull/74168), [#74291](https://github.com/anomalyco/opencode/pull/74291), [#74334](https://github.com/anomalyco/opencode/pull/74334), [#74723](https://github.com/anomalyco/opencode/pull/74723), [#74737](https://github.com/anomalyco/opencode/pull/74737), [#74739](https://github.com/anomalyco/opencode/pull/74739))
- Add `Ctrl+N`/`Ctrl+P` across remaining macOS lists, hide statically hidden slash commands without a default shortcut in `Settings → Shortcuts`, restore composer typing when non-screen-reader accessibility tools run, and keep native text field font sizes normal on touchscreens. ([#73881](https://github.com/anomalyco/opencode/pull/73881), [#74490](https://github.com/anomalyco/opencode/pull/74490), [#74602](https://github.com/anomalyco/opencode/pull/74602), [#74950](https://github.com/anomalyco/opencode/pull/74950))
- Resolve custom `UI Font`/`Code Font` on OpenCode Web before fallback, and stop CJK/fullwidth text from looking overly bold on OpenCode Web. ([#74352](https://github.com/anomalyco/opencode/pull/74352), [#74641](https://github.com/anomalyco/opencode/pull/74641))
- Fix Windows file-manager errors on `Reveal in File Explorer`, side-by-side install paths, native Win32-OpenSSH lookup on `PATH`, and hard-linked browser engine permission errors. ([#74192](https://github.com/anomalyco/opencode/pull/74192), [#74446](https://github.com/anomalyco/opencode/pull/74446), [#74528](https://github.com/anomalyco/opencode/pull/74528), [#74536](https://github.com/anomalyco/opencode/pull/74536))
- Allow sleep while waiting on prompts or unavailable servers (staying awake for background subagents), scrub all JSON object keys in exported logs, and harden untrusted caches against hash collisions. ([#74774](https://github.com/anomalyco/opencode/pull/74774), [#74790](https://github.com/anomalyco/opencode/pull/74790), [#74791](https://github.com/anomalyco/opencode/pull/74791), [#74802](https://github.com/anomalyco/opencode/pull/74802), [#74846](https://github.com/anomalyco/opencode/pull/74846), [#74851](https://github.com/anomalyco/opencode/pull/74851), [#74874](https://github.com/anomalyco/opencode/pull/74874), [#74907](https://github.com/anomalyco/opencode/pull/74907), [#74911](https://github.com/anomalyco/opencode/pull/74911), [#74930](https://github.com/anomalyco/opencode/pull/74930), [#74933](https://github.com/anomalyco/opencode/pull/74933), [#74991](https://github.com/anomalyco/opencode/pull/74991))
- Polish screen-reader browse mode, focus traps, landmarks, labels, picker/find/delete announcements, sibling tab close buttons, visually hidden `Response` headings, and question/permission dock focus handoff. ([#74531](https://github.com/anomalyco/opencode/pull/74531), [#74559](https://github.com/anomalyco/opencode/pull/74559), [#74570](https://github.com/anomalyco/opencode/pull/74570), [#74575](https://github.com/anomalyco/opencode/pull/74575), [#74608](https://github.com/anomalyco/opencode/pull/74608), [#74681](https://github.com/anomalyco/opencode/pull/74681), [#74718](https://github.com/anomalyco/opencode/pull/74718), [#74799](https://github.com/anomalyco/opencode/pull/74799), [#74904](https://github.com/anomalyco/opencode/pull/74904), [#74940](https://github.com/anomalyco/opencode/pull/74940), [#74953](https://github.com/anomalyco/opencode/pull/74953), [#74965](https://github.com/anomalyco/opencode/pull/74965), [#75009](https://github.com/anomalyco/opencode/pull/75009))
- Upstream UI engine fixes across text measurement, virtual-list scrolling, truncated-line breaks, accessibility shortcuts, Windows startup fonts, tooltips, frame restore, update restarts, GPU/WARP fallback, video playback, Windows/Android IME, macOS cursor and unminimize flushes, Wayland clipboard/shortcuts/`$APPIMAGE` relaunch, and OpenCode Web clipping, touch drags, and resume. ([#73815](https://github.com/anomalyco/opencode/pull/73815), [#73821](https://github.com/anomalyco/opencode/pull/73821), [#73855](https://github.com/anomalyco/opencode/pull/73855), [#73919](https://github.com/anomalyco/opencode/pull/73919), [#73960](https://github.com/anomalyco/opencode/pull/73960), [#73975](https://github.com/anomalyco/opencode/pull/73975), [#74026](https://github.com/anomalyco/opencode/pull/74026), [#74039](https://github.com/anomalyco/opencode/pull/74039), [#74088](https://github.com/anomalyco/opencode/pull/74088), [#74102](https://github.com/anomalyco/opencode/pull/74102), [#74158](https://github.com/anomalyco/opencode/pull/74158), [#74186](https://github.com/anomalyco/opencode/pull/74186), [#74216](https://github.com/anomalyco/opencode/pull/74216), [#74298](https://github.com/anomalyco/opencode/pull/74298), [#74342](https://github.com/anomalyco/opencode/pull/74342), [#74383](https://github.com/anomalyco/opencode/pull/74383), [#74459](https://github.com/anomalyco/opencode/pull/74459), [#74493](https://github.com/anomalyco/opencode/pull/74493), [#74593](https://github.com/anomalyco/opencode/pull/74593), [#74695](https://github.com/anomalyco/opencode/pull/74695), [#74748](https://github.com/anomalyco/opencode/pull/74748))

## v2.6.6 — 2026-12-20

### Highlights

- **GUI plugins on Web and remote servers**: Experimental GUI plugins now work in OpenCode Web and with remote servers in Desktop, isolated per server while your host server's plugins stay loaded. ([#73679](https://github.com/anomalyco/opencode/pull/73679), [#73713](https://github.com/anomalyco/opencode/pull/73713))
- **Refined sidebar headers and grouping**: Collapsible **Pinned** and **Projects** headers, indented rows with a subtle guide rail, cleaner headers without inline chevrons, and **Show on row** shortened to **Show**. ([#73717](https://github.com/anomalyco/opencode/pull/73717))
- **Infinite scroll in the Media panel**: Browse large sessions in one continuous list instead of clicking Newer and Older. Pages load as you scroll and stay cached when you scroll back up. ([#73639](https://github.com/anomalyco/opencode/pull/73639))

### Core

#### Improvements

- Add optional `include=files` and conditional `revision` query parameters to `GET /api/plugin/gui` (plus `files` and `filesError` fields and updated `@opencode/client` bindings) so remote and Web clients fetch GUI plugin bundles once with extension, symlink, and size checks (512 files / 2 MiB per file / 16 MiB total) and skip re-downloading unchanged bundles. ([#73679](https://github.com/anomalyco/opencode/pull/73679))

### Desktop

#### Improvements

- Run third-party experimental GUI plugins in OpenCode Web and against remote `opencode serve` instances in Desktop, scoping discovery, secrets, live refreshes, and reconnect resyncs to each server while keeping your host server's plugins loaded across server switches, preserving `local` access for host-server plugins, and filtering **Settings → Extensions → Plugins** to the selected server. ([#73679](https://github.com/anomalyco/opencode/pull/73679), [#73713](https://github.com/anomalyco/opencode/pull/73713))
- Replace the **Media** panel's 24-item **Newer** / **Older** pagination with infinite scroll and windowed thumbnails, loading 48 files at a time and keeping loaded pages cached as you scroll back up. ([#73639](https://github.com/anomalyco/opencode/pull/73639))
- Refine sidebar section headers and project grouping: add collapsible **Pinned** and **Projects** headers, indent rows with a subtle vertical guide rail under grouped headers, remove inline chevrons and project-badge dimming, match header height and spacing to session rows so toggling grouping does not jump, restore hover highlights, move **List options** onto the first automatic section header in **Recent** sort instead of a permanent **Sessions** header, and rename **Show on row** to **Show**. ([#73717](https://github.com/anomalyco/opencode/pull/73717))
- Enable SVG `<text>` rendering inside the desktop image cache with pre-validated default fonts. ([#73632](https://github.com/anomalyco/opencode/pull/73632))
- Speed up Desktop startup by streaming initial project and active-session lists off the UI thread, seeding pre-baked metadata for built-in plugins instead of booting them on launch, settling updater release-notes checks natively when nothing needs to be shown, reading a pre-merged default theme payload without scanning the full bundled catalog, and compiling secondary disk-plugin modules on demand with fewer filesystem scans. ([#73704](https://github.com/anomalyco/opencode/pull/73704), [#73705](https://github.com/anomalyco/opencode/pull/73705), [#73714](https://github.com/anomalyco/opencode/pull/73714), [#73746](https://github.com/anomalyco/opencode/pull/73746))
- Speed up scrolling, side-pane resizing, and rendering across the timeline, viewers, sidebar, and panel menus—including at fractional display scaling—with GPU-accelerated scroll updates that stay active while a sticky timeline header is pinned, offscreen paint culling, lighter side-pane motion, partial redraws for looping animations, precompiled Metal pipelines on macOS, cached text and code-block rendering, compact glyph runs, leaner text and plugin-boot allocations, and a fluid **Context** panel layout. ([#73658](https://github.com/anomalyco/opencode/pull/73658), [#73668](https://github.com/anomalyco/opencode/pull/73668), [#73671](https://github.com/anomalyco/opencode/pull/73671), [#73680](https://github.com/anomalyco/opencode/pull/73680), [#73718](https://github.com/anomalyco/opencode/pull/73718), [#73726](https://github.com/anomalyco/opencode/pull/73726), [#73727](https://github.com/anomalyco/opencode/pull/73727), [#73737](https://github.com/anomalyco/opencode/pull/73737))
- Lower idle and background CPU and GPU usage by releasing GPU resources when minimized or closed, pausing hidden server-health and automations polling, skipping streaming wakes for hidden, covered, minimized, or sleeping sibling windows, lowering idle polling for settled browser tabs, and sharing a single event-driven poller across remote-browser tunnels removing idle keepalive pings on loopback MCP App streams and 4 Hz polling on paused file previews, skipping unchanged remote cookie-mirror diffs, replacing 10 Hz polling on plugin-embedded web views with event-driven waits, retiring the idle storage JSON writer thread (skipping temporary DOM builds for smaller storage writes), and sharing cached/revalidated HTTP response bodies instead of cloning them. ([#73688](https://github.com/anomalyco/opencode/pull/73688), [#73690](https://github.com/anomalyco/opencode/pull/73690), [#73696](https://github.com/anomalyco/opencode/pull/73696), [#73709](https://github.com/anomalyco/opencode/pull/73709), [#73721](https://github.com/anomalyco/opencode/pull/73721), [#73724](https://github.com/anomalyco/opencode/pull/73724), [#73732](https://github.com/anomalyco/opencode/pull/73732), [#73740](https://github.com/anomalyco/opencode/pull/73740), [#73741](https://github.com/anomalyco/opencode/pull/73741), [#73748](https://github.com/anomalyco/opencode/pull/73748), [#73749](https://github.com/anomalyco/opencode/pull/73749), [#73744](https://github.com/anomalyco/opencode/pull/73744), [#73752](https://github.com/anomalyco/opencode/pull/73752))
- Speed up sidebar navigation and tab switching by skipping offscreen sidebar sections, redundant closed-project and theme scans, and unnecessary tab-order copies, caching tab-strip session state and per-tab metadata across switches, deduplicating project worktrees faster, rendering only the newest screenful first when opening an unvisited session tab while older messages load in the background, and reducing row-height cache churn so switching between long sessions or viewing timelines in split panes and alternate reading widths avoids repeatedly decompressing full messages. ([#73683](https://github.com/anomalyco/opencode/pull/73683), [#73686](https://github.com/anomalyco/opencode/pull/73686), [#73687](https://github.com/anomalyco/opencode/pull/73687), [#73710](https://github.com/anomalyco/opencode/pull/73710), [#73715](https://github.com/anomalyco/opencode/pull/73715), [#73723](https://github.com/anomalyco/opencode/pull/73723), [#73733](https://github.com/anomalyco/opencode/pull/73733))
- Keep the composer and interactive views responsive by preserving the composer across empty draft switches, revealing the **Default** effort button on hover without rebuilding it, caching unchanged plain-text prompts, skipping work for closed overlays, dropping redundant hover-transition allocations, and avoiding duplicate renders when plugin panels and views first mount or change dependencies. ([#73689](https://github.com/anomalyco/opencode/pull/73689), [#73707](https://github.com/anomalyco/opencode/pull/73707), [#73728](https://github.com/anomalyco/opencode/pull/73728), [#73729](https://github.com/anomalyco/opencode/pull/73729))
- Reduce live session and streaming overhead by coalescing interleaved tool-progress updates across sessions and skipping parent-session redraws for child tool progress, formatting streaming Markdown tables incrementally by reusing settled rows and verified prefixes, tracking media flags, table widths, and reasoning headings without full rescans, detecting reply heading levels without reparsing full Markdown, keeping prefix caching active when math syntax appears only inside code blocks, skipping ANSI stripping on collapsed execute calls, and accelerating JSON string decoding on ARM64. ([#73660](https://github.com/anomalyco/opencode/pull/73660), [#73681](https://github.com/anomalyco/opencode/pull/73681), [#73697](https://github.com/anomalyco/opencode/pull/73697), [#73698](https://github.com/anomalyco/opencode/pull/73698), [#73700](https://github.com/anomalyco/opencode/pull/73700), [#73701](https://github.com/anomalyco/opencode/pull/73701), [#73720](https://github.com/anomalyco/opencode/pull/73720), [#73731](https://github.com/anomalyco/opencode/pull/73731))

#### Bug fixes

- Fix a crash when rendering compact glyphs after idle shadow-buffer trimming. ([#73682](https://github.com/anomalyco/opencode/pull/73682))
- Sharpen text and fix smeared bold text in OpenCode Web by removing double-gamma correction on browser-rendered glyphs on Windows and Linux, re-enabling TrueType font hinting, and enabling WebGPU dual-source blending when supported. ([#73727](https://github.com/anomalyco/opencode/pull/73727))
- Expose bold **PingFang** weights on macOS (supporting PingFang variation tables) so bold Chinese text renders with the right weight. ([#73737](https://github.com/anomalyco/opencode/pull/73737))
- Render stock inverted (XOR) cursors on Windows with a contrasting halo so they stay visible against dark and light backgrounds. ([#73737](https://github.com/anomalyco/opencode/pull/73737))
- Add native KDE Wallet support for importing Chromium and Electron browser cookies on Linux, reporting missing or invalid encryption keys instead of failing silently. ([#73670](https://github.com/anomalyco/opencode/pull/73670))
- Clear the saved reading position when returning to the bottom of a timeline or replacing evicted history, so switching back to a session no longer jumps up to an old spot. ([#73638](https://github.com/anomalyco/opencode/pull/73638))
- Fix uploading a project icon by clicking or dropping an image in **Project Settings** on OpenCode Web. ([#73630](https://github.com/anomalyco/opencode/pull/73630))
- Stop truncating the active sidebar session title early at rest in **Manual** sort when the close button is hidden. ([#73627](https://github.com/anomalyco/opencode/pull/73627))
- Keep sidebar session title weight steady on selection so selecting a row no longer shifts its text horizontally. ([#73717](https://github.com/anomalyco/opencode/pull/73717))
- Smooth high-resolution mouse-wheel scrolling on Linux X11 and Wayland. ([#73680](https://github.com/anomalyco/opencode/pull/73680))
- Keep macOS Core Animation caret offload disabled by default and out of fullscreen, and keep lost focus on the modal container in OpenCode Web. ([#73680](https://github.com/anomalyco/opencode/pull/73680))
- Defer within-app promised-file drag writes on Linux until a drop is accepted. ([#73632](https://github.com/anomalyco/opencode/pull/73632))
- Scope the OpenCode Web split-loader state to the active hook to avoid stale-loader conflicts, and preserve in-flight enter animations when a hold is extended. ([#73668](https://github.com/anomalyco/opencode/pull/73668))


## v2.6.5 — 2026-12-19

### Highlights

- **Configurable Prompt Shortcuts**: In **Settings › Shortcuts › Prompt**, you can rebind all five send and newline actions, including using `Mod+Enter` to send and `Enter` for a newline. ([#73023](https://github.com/anomalyco/opencode/pull/73023))
- **Project Sidebar Actions**: Hover a project group’s header to start a session in that project, or right-click it for bulk actions such as marking sessions read, hiding them, or closing tabs. ([#72958](https://github.com/anomalyco/opencode/pull/72958))
- **Full-Width File Previews**: Use the new **Full width** toolbar button in rendered Markdown and HTML previews to fill the file panel; your choice persists across restarts. ([#72826](https://github.com/anomalyco/opencode/pull/72826))
- **Gemini Helium by Default**: New Google AI plan sessions and native TUI sign-ins now select Gemini Helium at `high` effort by default, while preserving your configured default. ([#73058](https://github.com/anomalyco/opencode/pull/73058))

### Core

#### Improvements

- Made Gemini Helium the default Google AI plan model while retaining Hydrogen and the other supported models. ([#73058](https://github.com/anomalyco/opencode/pull/73058))
- Continue model execution after an empty stop response instead of prematurely ending the session. ([#73539](https://github.com/anomalyco/opencode/pull/73539))
- Made Code Mode `llm()` calls stateless so they no longer create temporary session history, while still recording usage against the parent session. ([#73209](https://github.com/anomalyco/opencode/pull/73209))

#### Bug fixes

- Publish the first streamed model delta immediately instead of waiting for another event. ([#72486](https://github.com/anomalyco/opencode/pull/72486))
- Accept bare tool names from Claude Agent integrations. ([#73106](https://github.com/anomalyco/opencode/pull/73106))
- Send configured MCP headers during same-origin OAuth requests. ([#72662](https://github.com/anomalyco/opencode/pull/72662))
- Avoid activating idle locations merely to list pending permissions. ([#72908](https://github.com/anomalyco/opencode/pull/72908))

### TUI

#### Improvements

- Select Gemini Helium at `high` effort after signing into a Google AI plan. ([#73079](https://github.com/anomalyco/opencode/pull/73079))
- Added cache telemetry to the native TUI and Mini views. ([#71897](https://github.com/anomalyco/opencode/pull/71897))

#### Bug fixes

- Open the current session timeline immediately while older prompts load, and show a delayed loading overlay while `--continue` resolves. ([#71471](https://github.com/anomalyco/opencode/pull/71471), [#71459](https://github.com/anomalyco/opencode/pull/71459))
- Complete nested files correctly in configured prompt references. ([#71427](https://github.com/anomalyco/opencode/pull/71427))
- Skip empty permission and form writes while synchronizing a session family. ([#72910](https://github.com/anomalyco/opencode/pull/72910))

### Desktop

#### Improvements

- Added configurable send, alternate-send, queue-first, send-in-place, and newline shortcuts under **Settings › Shortcuts › Prompt**. ([#73023](https://github.com/anomalyco/opencode/pull/73023))
- Added new-session and bulk-action menus to project group headers. ([#72958](https://github.com/anomalyco/opencode/pull/72958))
- Added a persistent **Full width** toggle to rendered Markdown and HTML file previews. ([#72826](https://github.com/anomalyco/opencode/pull/72826))
- Reworked the sidebar around a permanent **Sessions** header, optional session counts, project grouping for Recent sessions, and a bottom **Hidden** section. ([#72954](https://github.com/anomalyco/opencode/pull/72954), [#72957](https://github.com/anomalyco/opencode/pull/72957), [#73373](https://github.com/anomalyco/opencode/pull/73373), [#73477](https://github.com/anomalyco/opencode/pull/73477))
- Added **Pin** to the session header menu, session renaming and pinned sessions in narrow layouts, and drag reordering for pinned chats. ([#72819](https://github.com/anomalyco/opencode/pull/72819), [#72851](https://github.com/anomalyco/opencode/pull/72851), [#72854](https://github.com/anomalyco/opencode/pull/72854), [#73334](https://github.com/anomalyco/opencode/pull/73334))
- Added Kabyle (Taqbaylit) to the language picker. ([#72821](https://github.com/anomalyco/opencode/pull/72821))
- Added **File › Quit** and `Ctrl+Q` on Linux. ([#73501](https://github.com/anomalyco/opencode/pull/73501))
- Added native MP4 recording support to `rune-drive`. ([#73078](https://github.com/anomalyco/opencode/pull/73078))
- Improved responsiveness across large timelines, file search, browser history, model pickers, sidebar navigation, tab switching, plugin startup, and browser rendering.

#### Bug fixes

- Fixed shortcut overrides across the composer, terminal, menus, browser pane, and settings search; also preserved Return and IME behavior and prevented printable shortcuts from firing while typing. Thanks [@CasualDeveloper](https://github.com/CasualDeveloper) for the Return/IME fix. ([#73015](https://github.com/anomalyco/opencode/pull/73015), [#55313](https://github.com/anomalyco/opencode/pull/55313), [#72830](https://github.com/anomalyco/opencode/pull/72830))
- Fixed pasted images for non-vision models, failed slash-command draft preservation, queued question handlers, timeline pinning during composer edits, and macOS text replacements. ([#72907](https://github.com/anomalyco/opencode/pull/72907), [#73257](https://github.com/anomalyco/opencode/pull/73257), [#72865](https://github.com/anomalyco/opencode/pull/72865), [#72967](https://github.com/anomalyco/opencode/pull/72967), [#73085](https://github.com/anomalyco/opencode/pull/73085))
- Fixed WSL launching a second sidecar, sidecar plugin discovery outside active locations, and cold-start GUI plugin synchronization races. ([#73537](https://github.com/anomalyco/opencode/pull/73537), [#73328](https://github.com/anomalyco/opencode/pull/73328), [#73592](https://github.com/anomalyco/opencode/pull/73592))
- Fixed file trees disappearing after many handle allocations or location shutdowns, binary preview downloads, preview reload position, and scroll position after closing search. ([#73371](https://github.com/anomalyco/opencode/pull/73371), [#73394](https://github.com/anomalyco/opencode/pull/73394), [#73133](https://github.com/anomalyco/opencode/pull/73133), [#73441](https://github.com/anomalyco/opencode/pull/73441), [#73491](https://github.com/anomalyco/opencode/pull/73491))
- Fixed browser file URLs containing percent-encoded UTF-8, browser reloads, resumed RPC attachment, pinch zoom, right-click dragging, Linux browser pumping, and macOS select popups. ([#73582](https://github.com/anomalyco/opencode/pull/73582), [#73437](https://github.com/anomalyco/opencode/pull/73437), [#73316](https://github.com/anomalyco/opencode/pull/73316), [#72861](https://github.com/anomalyco/opencode/pull/72861), [#73234](https://github.com/anomalyco/opencode/pull/73234), [#73065](https://github.com/anomalyco/opencode/pull/73065), [#72911](https://github.com/anomalyco/opencode/pull/72911))
- Fixed hidden-session search and resurfacing, project ordering and matching, draft grouping, new-session running status, and Home behavior after closing all tabs. ([#73528](https://github.com/anomalyco/opencode/pull/73528), [#72906](https://github.com/anomalyco/opencode/pull/72906), [#72964](https://github.com/anomalyco/opencode/pull/72964), [#73497](https://github.com/anomalyco/opencode/pull/73497), [#73001](https://github.com/anomalyco/opencode/pull/73001), [#73352](https://github.com/anomalyco/opencode/pull/73352), [#73393](https://github.com/anomalyco/opencode/pull/73393))
- Fixed model picker scrolling on mobile, free-model search, effort ordering, and keyboard navigation. ([#72989](https://github.com/anomalyco/opencode/pull/72989), [#73218](https://github.com/anomalyco/opencode/pull/73218), [#73468](https://github.com/anomalyco/opencode/pull/73468), [#72985](https://github.com/anomalyco/opencode/pull/72985), [#73323](https://github.com/anomalyco/opencode/pull/73323))
- Fixed Chinese regional font shaping, custom and plugin theme token resolution, Windows touch-keyboard layout, and narrow drawers on short viewports. ([#73476](https://github.com/anomalyco/opencode/pull/73476), [#73479](https://github.com/anomalyco/opencode/pull/73479), [#73037](https://github.com/anomalyco/opencode/pull/73037), [#72997](https://github.com/anomalyco/opencode/pull/72997), [#73590](https://github.com/anomalyco/opencode/pull/73590))
- Improved accessibility for timeline headings and diffs, message navigation, permissions, browser dialogs, docks, code and diff viewers, tabs, notices, shortcuts, and terminal search. ([#72806](https://github.com/anomalyco/opencode/pull/72806), [#72832](https://github.com/anomalyco/opencode/pull/72832), [#73285](https://github.com/anomalyco/opencode/pull/73285), [#73289](https://github.com/anomalyco/opencode/pull/73289), [#73311](https://github.com/anomalyco/opencode/pull/73311), [#73320](https://github.com/anomalyco/opencode/pull/73320), [#73322](https://github.com/anomalyco/opencode/pull/73322))

### Extensions

#### Bug fixes

- `Composer.IsEmpty()` now treats files that are still loading or uploading as attachments. ([#72827](https://github.com/anomalyco/opencode/pull/72827))

## v2.6.4 — 2026-12-18

### Highlights

- **Sessions sidebar is back and consolidated**: Set it up your way: stick with top Tabs, or flip to the sidebar for a clean, ungrouped list of open tabs in your own order (or all recent sessions). Want more structure? Group open tabs by project, add shared sections, or group Recent by status (Unread, Running, Recent) with Hide — all optional. ([#72596](https://github.com/anomalyco/opencode/pull/72596))
- **Broader browser support on Web**: OpenCode Web now works on Safari and iOS 17.4+, Firefox 112+, and Chrome/Edge 114+, bringing the web app to more desktop and mobile browsers. The unsupported-browser notice is also localized across all 62 locales. ([#72249](https://github.com/anomalyco/opencode/pull/72249), [#72396](https://github.com/anomalyco/opencode/pull/72396))
- **Unified model picker by default**: Desktop now opens Favorites, Recent, and the model catalog together by default, retiring the experimental Model favorites toggle while preserving your saved favorites and order. Rows show effort beside the model, hover reveals clipped labels and offer expiry dates, and Free appears once. ([#72366](https://github.com/anomalyco/opencode/pull/72366), [#72372](https://github.com/anomalyco/opencode/pull/72372))
- **Expanded GUI plugin SDK**: Desktop expands its experimental GUI plugin SDK with zero-build TypeScript and JSX, new slots and menus, `ui.canvas`, `ui.chart`, six new widgets, and WGSL shaders and color filters. Also adds cross-plugin registries, confined 64 MiB storage, and scoped command permissions. ([#72499](https://github.com/anomalyco/opencode/pull/72499))
- **Performance and reliability fixes**: Faster rendering and networking, plus fixes for web drafts, terminals, WSL paths, lexer hangs, and accessibility. ([#72509](https://github.com/anomalyco/opencode/pull/72509), [#72717](https://github.com/anomalyco/opencode/pull/72717), [#72420](https://github.com/anomalyco/opencode/pull/72420), [#72359](https://github.com/anomalyco/opencode/pull/72359), [#72624](https://github.com/anomalyco/opencode/pull/72624), [#72350](https://github.com/anomalyco/opencode/pull/72350), [#72429](https://github.com/anomalyco/opencode/pull/72429))

### Core

#### Improvements

- Truncate long tool outputs from the middle (keeping both head and tail) by default across tools, shell output, and Code Mode `execute`, sharing one consistent marker format that shows the omitted range and where the full output was saved. ([#65524](https://github.com/anomalyco/opencode/pull/65524), [#72657](https://github.com/anomalyco/opencode/pull/72657))
- Guide experimental persistent Code Mode REPL sessions to keep intermediate results in variables instead of returning large values and logs into conversation context. ([#71719](https://github.com/anomalyco/opencode/pull/71719))
- Set non-interactive environment defaults (`TERM=dumb`, `NO_COLOR=1`, `COLORTERM=""`, `cat` pagers, `GIT_TERMINAL_PROMPT=0`, `GIT_EDITOR=false`, `GIT_SEQUENCE_EDITOR=false`, `DEBIAN_FRONTEND=noninteractive`, and quiet Cargo/pip flags) for pipe-backed shell commands; interactive PTYs remain unchanged and hooks or inline variables still override them. ([#72433](https://github.com/anomalyco/opencode/pull/72433))
- Extend the experimental transcription endpoint (`POST /api/experimental/generate/transcription`) to support audio-capable chat models (including `model.variant`), `chat-completions`-backed transcription models, and optional `images` for visual context on chat models with image input; validate audio and image inputs upfront, reject unsupported `timestamps` or `images` requests, and report content-filtered responses as errors without retrying. ([#72688](https://github.com/anomalyco/opencode/pull/72688))
- Raise the HTTP server keep-alive timeout from 5s to 60s (with a 65s header timeout) to reduce TCP/TLS reconnects on idle connections. ([#72716](https://github.com/anomalyco/opencode/pull/72716))
- Compress `/api/event` event streams with per-frame flushed `gzip` when clients explicitly request it, cutting live event bandwidth without buffering updates. ([#72717](https://github.com/anomalyco/opencode/pull/72717))
- Add weak `ETag` headers and conditional `304 Not Modified` revalidation for JSON catalog `GET`/`HEAD` responses (`/api/config`, `/api/config/shell`, `/api/model`, `/api/provider`, `/api/agent`, `/api/skill`, `/api/project`, and `/api/location`, up to 2 MiB), exposing `ETag` and `Vary` over CORS so unchanged refreshes skip resending bodies. ([#72725](https://github.com/anomalyco/opencode/pull/72725))
- Preserve Claude Code's structured usage-window rate-limit details on `provider.quota` errors instead of dropping them into plain message text. ([#72241](https://github.com/anomalyco/opencode/pull/72241))
- Include `path` and MIME type on `read` media tool results so parallel media reads stay distinguishable. ([#72418](https://github.com/anomalyco/opencode/pull/72418))
- Refresh the bundled `models.dev` provider catalogs for Anthropic, OpenAI, and OpenCode with updated model entries, reasoning defaults, and async-tool capabilities. ([#70566](https://github.com/anomalyco/opencode/pull/70566))
- Support GitHub Copilot image models for image generation (and image editing when advertised by the model), exposing them under image models and `generate_image` while excluding them from the chat picker, Auto routing, and title generation. ([#72762](https://github.com/anomalyco/opencode/pull/72762))

#### Bug fixes

- Prevent Claude and OpenAI context-cap transforms and Azure `baseURL` expansion from recreating removed models (such as those filtered by OpenRouter allowlists) as empty stubs. ([#72432](https://github.com/anomalyco/opencode/pull/72432)) Thanks [@gongfpp](https://github.com/gongfpp).
- Recheck held child subagents when blocking pending inbox rows are cancelled. ([#71864](https://github.com/anomalyco/opencode/pull/71864))
- Quiet-cancel persistent shells when `opencode run` exits. ([#71528](https://github.com/anomalyco/opencode/pull/71528))
- Stop setting up config watches or repeatedly booting locations for missing local directories (including during automation checks), keep unchanged skill-directory watches active across refreshes while cleanly re-watching replaced directories (awaiting the prior unsubscribe first so Windows and Linux watches keep firing), and move `watcher subscribe` logs to debug. ([#72721](https://github.com/anomalyco/opencode/pull/72721), [#72755](https://github.com/anomalyco/opencode/pull/72755))
- Report which process holds the service port when the managed service cannot bind on Windows. ([#72318](https://github.com/anomalyco/opencode/pull/72318))
- Accept Microsoft Entra multi-tenant `{tenantid}` issuer templates during MCP OAuth discovery and token refresh when the origin and remaining path match, allowing sign-in for Entra-backed MCP servers while still rejecting other issuer mismatches. ([#64886](https://github.com/anomalyco/opencode/pull/64886))

### Desktop

#### Improvements

- Bring back the sessions sidebar, consolidating earlier navigation experiments into one setup with a new **List options** menu. Under **Settings → Preferences → Navigation**, pick **Tabs** (always across the top) or **Sidebar**. Grouping, row details, and hover actions are all off by default, so you can keep a plain flat list — or customize it from **List options** without closing the menu: switch **Sort** between **Manual** (your open tabs in your own order, optionally grouped by **Project** with draggable headers saved per window) and **Recent** (every session newest first, optionally grouped by **Status**: **Unread** — ordered by questions, approvals, then failed and unread, newest first — **Running**, and **Recent**, with collapsed count badges), and toggle **Time** (compact labels such as `now`, `2h`, `3d`), **Project**, **Server** (when multiple servers are connected), and hover **Actions** in either sort. ([#72596](https://github.com/anomalyco/opencode/pull/72596), [#72607](https://github.com/anomalyco/opencode/pull/72607))
- Bring back sidebar **sections** shared across every window for both **Manual** and **Recent** sorting (right-click a session to add it to a section), sharing one list layout across both sorts with unified section blocks, headers, folding, pinned area, fade-out title truncation, and hover **List options** on a folded first header. **Recent** renders only rows near the viewport, and the draft indicator sits in the empty status column when no status icon is shown. Existing sidebar manual groups convert automatically into sections while preserving the original data for earlier versions.
- Replace **Archive** with **Hide** (1 hour, 4 hours, 1 day, 1 week, until reply, or forever) across tab and sidebar menus, multi-select actions, and row hover actions (configure the **Hide** quick action to stay off, run a fixed choice, or ask each time), plus **Hide all** on the **Recent** section; saved **Archive** row actions migrate to **Hide**. Replace **Regenerate title** with **Auto** in the rename dialog, and remove auto-archive and the Settings row-actions picker (including its Settings search entry). ([#72669](https://github.com/anomalyco/opencode/pull/72669))
- Support Safari and iOS 17.4+, Firefox 112+, and Chrome/Edge 114+ in OpenCode Web using standard async WebAssembly, and localize the unsupported-browser notice across all 62 locales. ([#72249](https://github.com/anomalyco/opencode/pull/72249), [#72396](https://github.com/anomalyco/opencode/pull/72396))
- Make the unified model picker (Favorites, Recent, and catalog) the default, removing the experimental **Model favorites** switch while preserving saved favorites and order. ([#72366](https://github.com/anomalyco/opencode/pull/72366), [#72372](https://github.com/anomalyco/opencode/pull/72372))
- Expand the experimental Desktop GUI plugin SDK, adding zero-build `.js`/`.jsx`/`.ts`/`.tsx` entrypoints, nested SVG/HTML/CSS/WGSL assets, `window.top`, `composer.before`, `composer.toolbar`, and `titlebar.end` slots (plus `alwaysInTitlebar`), `session.row` and `composer.add` menus, `ctx.AddMentionProvider`, and broadened local plugin discovery behind SHA-256 trust prompts. ([#72499](https://github.com/anomalyco/opencode/pull/72499))
- Add nine GUI plugin UI nodes (`ui.canvas`, `ui.chart`, `ui.shader` for desktop WGSL fragment shaders and cross-target `ColorMatrix` filters, `ui.progressBar`, `ui.tabs`, `ui.collapsible`, `ui.slider`, `ui.table`, and `ui.tree`), the `Shaders` service, and coordinate-based `Popover.Open` positioning. ([#72499](https://github.com/anomalyco/opencode/pull/72499))
- Add GUI plugin services for cross-plugin registries (`Contracts.Register`/`List`/`RegistryChanged`), typed `Contracts.Use("browser")`, confined 64 MiB `App.*Data*Async` storage, remote and Web `/api/fs/*` reads, binary process streams, encoded and sub-rect image updates, `Audio.SetVolume`, `System.ClipboardTextAsync`, `Windows.Displays`/`ParentBounds`, `Theme.Scheme`/`SetScheme`, `App.Route`/`RouteChanged`, `Sessions.SetOwner`, `Composer.*` helpers, and `Server.OnEvent` `allServers`, plus `server-rpc` and `shaders` capabilities and allowlisted `Commands.Run` calls. ([#72499](https://github.com/anomalyco/opencode/pull/72499))
- Enable `gzip` compression for native Desktop HTTP requests (with post-decompression size limits, keeping `Range` requests uncompressed by default) and incrementally decompress `gzip`-encoded `/api/event` streams, share pooled HTTP clients across native requests and matching listed servers with a larger per-server idle pool and a 30s reuse window (capping non-idempotent `POST`/`PUT`/`PATCH`/`DELETE` sockets at 4s), retry `GET` and `HEAD` requests once on a fresh socket when a reused connection closes early, and stop retrying feature-flag requests for missing workspace directories. ([#72579](https://github.com/anomalyco/opencode/pull/72579), [#72605](https://github.com/anomalyco/opencode/pull/72605), [#72716](https://github.com/anomalyco/opencode/pull/72716), [#72717](https://github.com/anomalyco/opencode/pull/72717), [#72719](https://github.com/anomalyco/opencode/pull/72719), [#72732](https://github.com/anomalyco/opencode/pull/72732))
- Coalesce duplicate concurrent native Desktop `GET` requests (starting fresh after writes, invalidations, reconnects, or location recovery), add a bounded 64-entry / 4 MiB native conditional-`GET` (`ETag`/`304`) cache that shares revalidated responses across coalesced callers while skipping sensitive and file routes (OpenCode Web relies on the browser HTTP cache), and skip duplicate default-directory config fetches when loading **Settings** extensions. ([#72719](https://github.com/anomalyco/opencode/pull/72719), [#72725](https://github.com/anomalyco/opencode/pull/72725), [#72732](https://github.com/anomalyco/opencode/pull/72732))
- Keep up to two recently left workspace MCP connections alive for a 10s grace window so quick folder and tab switches reuse existing sockets, preserving active windows' connections when another window closes and closing them immediately when all windows are closed or resting, or when a server disconnects or changes credentials. ([#72720](https://github.com/anomalyco/opencode/pull/72720), [#72732](https://github.com/anomalyco/opencode/pull/72732))
- Improve OpenCode Web and software-rendered Desktop performance without changing hardware GPU or WebGPU rendering: optimize the CPU renderer in OpenCode Web, replace blurred elevation shadows with crisp border rings, show busy tab indicators statically and throttle active spinners to 8 Hz, snap sidebar, header, dock, side-pane, dialog, popover, and toast transitions, and align timeline smooth scrolling with the software-renderer timeline setting. ([#72595](https://github.com/anomalyco/opencode/pull/72595), [#72598](https://github.com/anomalyco/opencode/pull/72598), [#72736](https://github.com/anomalyco/opencode/pull/72736))
- Speed up startup, warm tab switching, Home, and sidebar updates by replacing quadratic tab and navigation scans with indexed lookups, isolating warm tab-switch UI regions, raising the native offscreen virtual-row cache budget to 4 MiB / 2,048 entries, caching switcher hits, and cutting redundant per-poll allocations. ([#72509](https://github.com/anomalyco/opencode/pull/72509), [#72528](https://github.com/anomalyco/opencode/pull/72528), [#72533](https://github.com/anomalyco/opencode/pull/72533), [#72536](https://github.com/anomalyco/opencode/pull/72536), [#72538](https://github.com/anomalyco/opencode/pull/72538), [#72540](https://github.com/anomalyco/opencode/pull/72540), [#72541](https://github.com/anomalyco/opencode/pull/72541), [#72542](https://github.com/anomalyco/opencode/pull/72542), [#72544](https://github.com/anomalyco/opencode/pull/72544), [#72555](https://github.com/anomalyco/opencode/pull/72555), [#72558](https://github.com/anomalyco/opencode/pull/72558), [#72599](https://github.com/anomalyco/opencode/pull/72599), [#72606](https://github.com/anomalyco/opencode/pull/72606), [#72611](https://github.com/anomalyco/opencode/pull/72611), [#72612](https://github.com/anomalyco/opencode/pull/72612), [#72655](https://github.com/anomalyco/opencode/pull/72655))
- Reduce streaming, markdown, and composer overhead by skipping locks on non-empty deltas and idle markdown image lookups, batching non-tail transcript merges, keeping sibling sessions' caches warm when truncating a reverted transcript, eliminating O(N) streaming scans, caching latest message IDs and media-tool prompt previews and durations, and cutting per-frame markdown, inline image lookup, mention, slash-suggestion, and permission/question-dock allocations. ([#72534](https://github.com/anomalyco/opencode/pull/72534), [#72554](https://github.com/anomalyco/opencode/pull/72554), [#72562](https://github.com/anomalyco/opencode/pull/72562), [#72563](https://github.com/anomalyco/opencode/pull/72563), [#72571](https://github.com/anomalyco/opencode/pull/72571), [#72575](https://github.com/anomalyco/opencode/pull/72575), [#72584](https://github.com/anomalyco/opencode/pull/72584), [#72589](https://github.com/anomalyco/opencode/pull/72589), [#72613](https://github.com/anomalyco/opencode/pull/72613), [#72627](https://github.com/anomalyco/opencode/pull/72627), [#72631](https://github.com/anomalyco/opencode/pull/72631), [#72646](https://github.com/anomalyco/opencode/pull/72646), [#72666](https://github.com/anomalyco/opencode/pull/72666), [#72667](https://github.com/anomalyco/opencode/pull/72667), [#72668](https://github.com/anomalyco/opencode/pull/72668))
- Speed up local storage, cold-tab loading, and offline copies by reusing zstd decompressors and stream decoders, indexing outbox and blob lookups, streaming offline-copy preview encoding and deflate unpacks, offloading restore-copy signing to a worker, and precomputing prose media flags to avoid unnecessary decompression. ([#72490](https://github.com/anomalyco/opencode/pull/72490), [#72507](https://github.com/anomalyco/opencode/pull/72507), [#72526](https://github.com/anomalyco/opencode/pull/72526), [#72529](https://github.com/anomalyco/opencode/pull/72529), [#72531](https://github.com/anomalyco/opencode/pull/72531), [#72537](https://github.com/anomalyco/opencode/pull/72537), [#72539](https://github.com/anomalyco/opencode/pull/72539), [#72560](https://github.com/anomalyco/opencode/pull/72560), [#72565](https://github.com/anomalyco/opencode/pull/72565), [#72567](https://github.com/anomalyco/opencode/pull/72567), [#72574](https://github.com/anomalyco/opencode/pull/72574), [#72608](https://github.com/anomalyco/opencode/pull/72608), [#72628](https://github.com/anomalyco/opencode/pull/72628), [#72634](https://github.com/anomalyco/opencode/pull/72634), [#72651](https://github.com/anomalyco/opencode/pull/72651))
- Speed up search, file filtering, and auxiliary views by reducing query-folding and snippet allocations, keying the file-filter cache by revision, lazily indexing session line comments by file path, caching automations, search text, code views, and theme/palette lookups, skipping work when the **Execute** details sheet is closed while reusing its prepared lines when open, and trimming date-formatting and icon allocations. ([#72557](https://github.com/anomalyco/opencode/pull/72557), [#72559](https://github.com/anomalyco/opencode/pull/72559), [#72561](https://github.com/anomalyco/opencode/pull/72561), [#72568](https://github.com/anomalyco/opencode/pull/72568), [#72573](https://github.com/anomalyco/opencode/pull/72573), [#72590](https://github.com/anomalyco/opencode/pull/72590), [#72592](https://github.com/anomalyco/opencode/pull/72592), [#72594](https://github.com/anomalyco/opencode/pull/72594), [#72601](https://github.com/anomalyco/opencode/pull/72601), [#72603](https://github.com/anomalyco/opencode/pull/72603), [#72658](https://github.com/anomalyco/opencode/pull/72658), [#72670](https://github.com/anomalyco/opencode/pull/72670))
- Cut browser-pane, MCP Apps, plugin, and idle background overhead by caching MCP Apps context and extracted views, caching session ID lookups during incremental plugin watch sweeps, trimming plugin event-wake and server-ID allocations, accelerating browser-pane pixel blending, skipping telemetry conversion when off, indexing launch sandbox lookups, tightening inline-code path invalidation, and skipping idle browser stamps and sweep threads when no tabs are open. ([#72532](https://github.com/anomalyco/opencode/pull/72532), [#72545](https://github.com/anomalyco/opencode/pull/72545), [#72546](https://github.com/anomalyco/opencode/pull/72546), [#72547](https://github.com/anomalyco/opencode/pull/72547), [#72548](https://github.com/anomalyco/opencode/pull/72548), [#72553](https://github.com/anomalyco/opencode/pull/72553), [#72569](https://github.com/anomalyco/opencode/pull/72569), [#72577](https://github.com/anomalyco/opencode/pull/72577), [#72587](https://github.com/anomalyco/opencode/pull/72587), [#72638](https://github.com/anomalyco/opencode/pull/72638), [#72640](https://github.com/anomalyco/opencode/pull/72640), [#72656](https://github.com/anomalyco/opencode/pull/72656), [#72664](https://github.com/anomalyco/opencode/pull/72664))
- Add an **Edit** button on the **Automations** screen to update an automation's name, schedule, prompt (or script/command), and end date. ([#72767](https://github.com/anomalyco/opencode/pull/72767))
- Restore **Settings → Browser → Open links in** to choose where clicked links open (defaulting to your default browser). ([#72055](https://github.com/anomalyco/opencode/pull/72055))
- Anchor dictation preparation and failure notices in an overlay above the mic button (or question answer field) so the composer never changes height. ([#72014](https://github.com/anomalyco/opencode/pull/72014))
- Remember the last completed manual chat split width as the window default for unsized sessions while preserving saved per-session widths. ([#72246](https://github.com/anomalyco/opencode/pull/72246))
- Add assistive arrow navigation, Home list roving focus, and timeline focus polish for screen-reader users. ([#72369](https://github.com/anomalyco/opencode/pull/72369))
- Export session JSON from the **Context** pane using the native `session.export` command. ([#72400](https://github.com/anomalyco/opencode/pull/72400))

#### Bug fixes

- Prevent reloading OpenCode Web from dropping or overwriting the active session's unsent draft. ([#72420](https://github.com/anomalyco/opencode/pull/72420))
- Fix OpenCode Web getting stuck on **Connect to a server** after a same-origin reverse-proxy or SSO session expires: fetch top-level page navigations network-first (with a 3s timeout and cached fallback, passing auth redirects and login pages through uncached), trigger a loop-guarded reload when a proxy intercepts startup requests, and show **Sign in / Reload** (flushing terminal and storage state first) without discarding saved OpenCode credentials when a session expires mid-use. ([#72737](https://github.com/anomalyco/opencode/pull/72737))
- Allow dropping files anywhere on the OpenCode Web conversation dropzone without focusing the prompt first. ([#72407](https://github.com/anomalyco/opencode/pull/72407))
- Skip cross-origin favicon fetches in OpenCode Web so source icons show letter tiles immediately instead of triggering CORS errors. ([#72595](https://github.com/anomalyco/opencode/pull/72595))
- Restore browser Web Notifications in OpenCode Web when permitted in a secure context, focusing the window and routing notification clicks. ([#72750](https://github.com/anomalyco/opencode/pull/72750))
- Poll notifications immediately on deep-link clicks and parse cold-launch toast URLs for Windows toast notifications. ([#72799](https://github.com/anomalyco/opencode/pull/72799))
- Automatically reattach visible web terminals after a dropped WebSocket, and leave the `Retrying` state when reattach exits. ([#72359](https://github.com/anomalyco/opencode/pull/72359), [#72392](https://github.com/anomalyco/opencode/pull/72392))
- Fix a Web crash when copying terminal text or clicking OSC 8 hyperlinks, include viewport OSC 8 link spans in web terminal snapshots, and reuse unchanged hyperlink views. ([#72390](https://github.com/anomalyco/opencode/pull/72390), [#72414](https://github.com/anomalyco/opencode/pull/72414), [#72426](https://github.com/anomalyco/opencode/pull/72426))
- Use macOS `Cmd` shortcuts in OpenCode Web for clicking terminal links, terminal find (`Cmd+F`, letting `Ctrl+F` reach the shell), opening Home rows in background tabs, and type-to-compose paste (`Cmd+V`). ([#72389](https://github.com/anomalyco/opencode/pull/72389), [#72410](https://github.com/anomalyco/opencode/pull/72410), [#72444](https://github.com/anomalyco/opencode/pull/72444), [#72450](https://github.com/anomalyco/opencode/pull/72450))
- Deduplicate concurrent and redundant model, provider, config, agent, and integration catalog refreshes on startup and during updates. ([#72588](https://github.com/anomalyco/opencode/pull/72588))
- Share a bounded negative-404 cache (120s for missing paths with ancestor-prefix matching, 300s for missing locations) and native concurrent-request deduplication for missing directories, files, and deleted workspace locations across folder browsing, remote plugin filesystem reads, inline-code path resolution, and directory-grouped `@`-mention checks to prevent repeated `404` bursts; explicit navigation, forced file-tree refreshes, and retrying failed folders still fetch fresh (while routine background refreshes keep using the cache), and cached misses clear on reconnect, file writes, file changes (ignoring `.git` churn), file-mutating tool completions (instead of read-only runs), reverts, and branch switches. ([#72572](https://github.com/anomalyco/opencode/pull/72572), [#72722](https://github.com/anomalyco/opencode/pull/72722), [#72752](https://github.com/anomalyco/opencode/pull/72752), [#72758](https://github.com/anomalyco/opencode/pull/72758))
- Fetch missing metadata when opening an unloaded nested session and open it inside its root tab with its parent breadcrumb instead of leaving a separate `Session` tab. ([#72468](https://github.com/anomalyco/opencode/pull/72468))
- Allow **Next unread session** and **Previous unread session** to jump to unread sessions from Home or a hidden tab, while disabling them in Settings and on the connection screen. ([#72496](https://github.com/anomalyco/opencode/pull/72496))
- Animate every sidebar row move (between sections, to or from pins, or reordering within a section) by fading in place while slots fold instead of flying over neighbors, letting page switches land immediately, keeping pinned sessions scrolling smoothly with the sidebar list without jumps, fading long titles before hover actions, and stopping **Recent** from holding its scroll position. Wait for an opened session's initial loads to settle before animating it out of **Unread**, while still clearing failed opens and scoping pending read tracking per window and server. ([#72739](https://github.com/anomalyco/opencode/pull/72739))
- Close the side panel automatically when its last terminal exits (including via the tab menu's **Close**, or when the last transient tab closes on its own), matching the tab close button instead of leaving an empty New tab open. ([#72681](https://github.com/anomalyco/opencode/pull/72681))
- Render the session-tab hover preview card with the standard floating popover border and shadow on macOS, Windows, and Wayland instead of a native OS popup shadow or clipped outline. ([#72530](https://github.com/anomalyco/opencode/pull/72530))
- Preserve selected text in the composer when pasting a screenshot or image file instead of replacing the selection with the image mention. ([#72643](https://github.com/anomalyco/opencode/pull/72643))
- Keep queued messages intact when pressing `Escape` (or the Stop shortcut) to interrupt an active run instead of reverting the unanswered prompt back into the composer. ([#72512](https://github.com/anomalyco/opencode/pull/72512))
- Include attached quoted assistant passages when sending `/btw` messages instead of dropping the quote. ([#72623](https://github.com/anomalyco/opencode/pull/72623))
- Preserve and refresh user image attachments larger than 4 KiB across reloads. ([#72424](https://github.com/anomalyco/opencode/pull/72424))
- Render turn errors on idle messages when no assistant reply was produced. ([#72394](https://github.com/anomalyco/opencode/pull/72394))
- Prevent long Markdown user bubbles from overflowing into the following row in narrow session panes. ([#72614](https://github.com/anomalyco/opencode/pull/72614))
- Render Markdown pipe tables that immediately follow a paragraph line without a blank line across chat messages, streaming replies, and Markdown file previews instead of keeping them attached to the preceding paragraph. ([#72741](https://github.com/anomalyco/opencode/pull/72741), [#72746](https://github.com/anomalyco/opencode/pull/72746))
- Stream expanded live **Thinking** blocks smoothly with adaptive pacing and consistent markdown spacing. ([#72386](https://github.com/anomalyco/opencode/pull/72386), [#72404](https://github.com/anomalyco/opencode/pull/72404))
- Keep the timeline top fade visible below the session header when a disclosure is expanded, without dimming pinned disclosure headers. ([#72476](https://github.com/anomalyco/opencode/pull/72476))
- Open and close sections and call rows in the execute dialog instantly instead of fading and animating. ([#72321](https://github.com/anomalyco/opencode/pull/72321))
- Parse classic CR-only line endings and single-column quoted empty rows in the CSV/TSV delimited viewer instead of merging or dropping them. ([#72622](https://github.com/anomalyco/opencode/pull/72622))
- Keep **Execute** sheet tree-view rows aligned when Windows output contains `CRLF` line endings. ([#72788](https://github.com/anomalyco/opencode/pull/72788))
- Resolve the new-worktree draft composer's base branch from the project checkout instead of showing `from No branch`. ([#72774](https://github.com/anomalyco/opencode/pull/72774))
- Wrap long unbroken words (such as URLs and tokens) and inline pills (including long file paths and the trailing caret) inside the composer instead of overflowing the right edge. ([#72431](https://github.com/anomalyco/opencode/pull/72431), [#72765](https://github.com/anomalyco/opencode/pull/72765))
- Open the popover menu when clicking a plugin composer pill whose `show()` returns `rows` without `renderMenu`. ([#72425](https://github.com/anomalyco/opencode/pull/72425))
- Wire previously unrendered GUI plugin slots (`session.location.menu`, `session.panel.end`, `session.panel.new`, `session.panel.new.list`) and the `server.row` menu, and fix plugin host issues including `window.overlay` z-order, `Layout.OpenSettings`, `Links.Exists`, `ui.markdown`, multiline and auxiliary-window `ui.field` editing, `Editor.*Utf16`, draft composer pill menus, and Web QR rendering and notification click handlers. ([#72499](https://github.com/anomalyco/opencode/pull/72499))
- Prevent errors when opening the **Files** panel while the **Review** plugin is dormant or stopped by verifying plugin contract providers are still running before returning them (instead of reusing a stale handle after a restart), scoping window contracts and wake-keeping checks to active consumers in the same window, and cleaning up contracts when plugins fail to start, reload, or close. ([#72763](https://github.com/anomalyco/opencode/pull/72763))
- Keep the model preset picker menu attached to its button. ([#72351](https://github.com/anomalyco/opencode/pull/72351))
- Use tabular numerals for the **Settings → Check for updates** progress counter so numbers stay aligned while downloading and applying updates. ([#72502](https://github.com/anomalyco/opencode/pull/72502))
- Improve Desktop accessibility and focus handling: add headings, visible labels, and slider value text on **Settings**, **Automations**, and server-connect screens; restore prior focus when closing **Settings** or the unpaid model-selection dialog, place the review-panel toggle after main content in Tab order, and focus **Settings** and the composer add menu on open; remove the duplicate **Settings** landmark, hide collapsed sidebar and side-region landmarks along with popover and popup dismiss scrims from the accessibility tree, and stop exposing the window body as an unnamed clickable control for mouse Back/Forward buttons; expose popup, expanded, selected, or pressed states on menu and picker triggers, the theme picker, **Session details**, panel tab strips and add menus, the compact context button, and plugin buttons; and fix active-item tracking, multi-select state, and option descriptions in the question dock and switcher. ([#72578](https://github.com/anomalyco/opencode/pull/72578), [#72581](https://github.com/anomalyco/opencode/pull/72581), [#72586](https://github.com/anomalyco/opencode/pull/72586), [#72591](https://github.com/anomalyco/opencode/pull/72591), [#72593](https://github.com/anomalyco/opencode/pull/72593), [#72630](https://github.com/anomalyco/opencode/pull/72630), [#72633](https://github.com/anomalyco/opencode/pull/72633), [#72636](https://github.com/anomalyco/opencode/pull/72636), [#72637](https://github.com/anomalyco/opencode/pull/72637), [#72642](https://github.com/anomalyco/opencode/pull/72642), [#72644](https://github.com/anomalyco/opencode/pull/72644), [#72645](https://github.com/anomalyco/opencode/pull/72645), [#72653](https://github.com/anomalyco/opencode/pull/72653), [#72654](https://github.com/anomalyco/opencode/pull/72654))
- Expand screen-reader browsing, landmarks, and form semantics across Desktop and OpenCode Web: enable document and caret browsing in the OpenCode Web timeline and in tool details, code views, and Markdown/HTML file previews when assistive technology is active; expose older timeline history to native screen readers (up to 200 rows eagerly, with wider overscan above that) and announce completion when assistive speech starts listening mid-run; label the **Sessions**, **Side panel**, **Home**, popup-search, composer form, and diff-overview landmarks (grouping console output instead of repeating scroll-region landmarks), strip zero-width spaces from spoken paths, announce connection status in the status bar, add headings for **Home**, new drafts, and paused **Automations** with **Home** list semantics, and add scroll margin on **Home**, **Settings**, and **About** notices so focused items stay clear of edge fades; and add combobox semantics and option positions to the composer and switcher, link invalid inputs to their error messages across sign-in, connect, server, project settings, secret, and plugin fields, report per-folder sibling positions in the **Files** tree, hide wrapped or annotated line-number gutters, add file and line context to narrow diff-comment and **Open file** buttons, and expose disabled states and localized status labels on plugin icon buttons and server indicators. ([#72768](https://github.com/anomalyco/opencode/pull/72768), [#72771](https://github.com/anomalyco/opencode/pull/72771), [#72776](https://github.com/anomalyco/opencode/pull/72776))
- Add `F6`/`Shift+F6` landmark navigation across primary panes and out of embedded browser panes, wire `tabpanel`/`aria-controls`/`aria-labelledby` across tab strips, add toggle `aria-checked`, status descriptions, and modal focus traps, name the timeline document with the live session title (with turn-heading text and disambiguated action labels), and prevent type-anywhere shortcuts from stealing native timeline focus. ([#72777](https://github.com/anomalyco/opencode/pull/72777), [#72781](https://github.com/anomalyco/opencode/pull/72781), [#72782](https://github.com/anomalyco/opencode/pull/72782), [#72787](https://github.com/anomalyco/opencode/pull/72787), [#72790](https://github.com/anomalyco/opencode/pull/72790), [#72792](https://github.com/anomalyco/opencode/pull/72792), [#72796](https://github.com/anomalyco/opencode/pull/72796), [#72804](https://github.com/anomalyco/opencode/pull/72804))
- Keep the system awake only while sessions are running on a local server (the built-in server, local loopback HTTP servers, or WSL on Windows) or local browser automation is active, so running sessions on remote or managed SSH servers no longer prevents sleep. ([#72687](https://github.com/anomalyco/opencode/pull/72687))
- Improve WSL server discovery by falling back to `PATH` for package-managed CLI installs and clearing cached distro and CLI probe results when clicking **Check again**. ([#72615](https://github.com/anomalyco/opencode/pull/72615), [#72635](https://github.com/anomalyco/opencode/pull/72635))
- Encode Windows UNC paths (such as `\\wsl.localhost\...` and SMB shares) as `file://host/share` URLs so `@`-mentions, folder references, and Review line-range attachments work in UNC workspaces. ([#72624](https://github.com/anomalyco/opencode/pull/72624))
- Populate `KeyboardEvent.code` (`KeyA`, `Space`, `ArrowUp`, and similar) in Windows embedded browser tabs instead of returning `""`. ([#72445](https://github.com/anomalyco/opencode/pull/72445))
- Prefer IPv4 on loopback DNS, interleave dual-stack connection attempts, and reuse tunnel RPC sockets to avoid multi-second latency in the Windows in-app browser. ([#72648](https://github.com/anomalyco/opencode/pull/72648))
- Fall back to a validated private directory under `XDG_RUNTIME_DIR` for the Linux in-app browser socket when the default path fails ownership, symlink, or permission checks (such as home directories under a group-writable parent), and log guidance when both fail. ([#72650](https://github.com/anomalyco/opencode/pull/72650))
- Fix subagent access to built-in `browser_*` MCP fallback tools and preserve the `null` return value for third-party `Browser.OpenAsync` callers. ([#72383](https://github.com/anomalyco/opencode/pull/72383), [#72397](https://github.com/anomalyco/opencode/pull/72397))
- Show an MCP App failure's reason on its own full-width line below the title and **Retry** button instead of squeezing it beside or under **Retry** in narrow panes. ([#72707](https://github.com/anomalyco/opencode/pull/72707))
- Disable stalling `imba` and `marko` syntax lexers and bound every lexer call with a fuel budget to prevent hangs. ([#72338](https://github.com/anomalyco/opencode/pull/72338), [#72350](https://github.com/anomalyco/opencode/pull/72350))
- Update the embedded Rune runtime for native web paste without `clipboard-read`, better web IME sync (including preserving mid-field caret offset), bounded web text-input mirroring around the caret for large selections, and focus recovery, web modal/focus accessibility attributes with lighter modal background masking, faster Web CPU-canvas uploads (WebGL2 dirty-rect updates with 2D fallback and SIMD blending, keeping Firefox on the SIMD 2D path to avoid upload slowdowns and extra memory), releasing idle retained-damage textures in OpenCode Web while keeping retained damage warm during continuous unfocused animations, reusing cached offscreen layers when translated, no infinite idle repaint loops, and faster text editing (including accented and multi-edit frames, width-only min-content measurement per keystroke instead of full line-breaking, deferred shaping for pasted wrapping code lines, deferred first-frame shaping of offscreen accented rows, narrower wrap-cache updates with prefix preflight and partial compaction on large documents, and deferred paragraph re-breaking on width changes (including uniquely owned layouts) without eagerly shaping extra unshaped rows or remeasuring deferred offscreen rows across word-break resizes), streaming Markdown table accessibility updates, richer Markdown HTML copy (blockquotes, horizontal rules, table header/body sections, and task-list checkboxes), macOS Metal rendering with isolated input latency and releasing drawables when windows or overlays are hidden or minimized, Windows DX12 command allocator and list reuse per frame, clipped blur-effect compositing that skips transparent pixels, preserving GPU pose-only scrolling when backdrop-blur or system-material chrome does not overlap the scrolled region, shared per-poll callback work budgets and hoisted static JSX props for plugin scripts, in-place direct fill color updates, and transient Vulkan MSAA attachments where supported. Also fix Tamil/Indic shaping, CJK punctuation Markdown emphasis closing, Windows ASCII key mapping, titlebar drag thresholds, borderless fullscreen taskbar coverage and maximized-state restoration, Windows installer receipt app-ID and install-directory overlap checks, DX12 presentation (including whole-frame rendering on Windows 10 versions before 2004) and queue submission error and device-loss reporting, and 1-based UIA accessibility levels, offscreen layer and blur-atlas fallback sampling so unbound images render transparent instead of sampling the glyph atlas, outline-glyph vertical bars, deferred ligature hit-testing, scroll-container sizing, sticky-offset window layout reads, only selecting misspelled words when right-clicking directly on text, `href`-less web link roles, stale ARIA attributes, content, listeners, `tabindex`, mismatched tags (replaced in place while preserving focus), focused-textbox popup/relation/busy attributes, and non-button `aria-selected`/`aria-checked`/`aria-pressed` states on web accessibility nodes, browser popover and plugin menu trigger popup states, web audio playback state and CORS handling, macOS initial window sizing, frame-wake hangs, and repeated 120 Hz animation hitching during frame-pacing recovery, and Linux X11/Wayland focus, stable display identity across monitor mode changes, live X11 keymap reloads, shared Wayland overlay clipboards, cursor themes, video playback, speech cleanup, and Linux AT-SPI Table support; stop clearing `CAMetalLayer` contents when hiding macOS windows (preventing blank frames on restore); add `Escape` dismiss for tooltips and hover cards, accordion heading/arrow navigation, popover/combobox/menu ARIA semantics, task-list checkbox nesting, UIA block newlines and Markdown table/grid patterns, web accessibility mirror wrappers (code, blockquote, separator, note, document, and sidebar list), and bounded IME newline searches. ([#72357](https://github.com/anomalyco/opencode/pull/72357), [#72387](https://github.com/anomalyco/opencode/pull/72387), [#72399](https://github.com/anomalyco/opencode/pull/72399), [#72422](https://github.com/anomalyco/opencode/pull/72422), [#72429](https://github.com/anomalyco/opencode/pull/72429), [#72436](https://github.com/anomalyco/opencode/pull/72436), [#72458](https://github.com/anomalyco/opencode/pull/72458), [#72472](https://github.com/anomalyco/opencode/pull/72472), [#72480](https://github.com/anomalyco/opencode/pull/72480), [#72508](https://github.com/anomalyco/opencode/pull/72508), [#72510](https://github.com/anomalyco/opencode/pull/72510), [#72580](https://github.com/anomalyco/opencode/pull/72580), [#72618](https://github.com/anomalyco/opencode/pull/72618), [#72626](https://github.com/anomalyco/opencode/pull/72626), [#72652](https://github.com/anomalyco/opencode/pull/72652), [#72660](https://github.com/anomalyco/opencode/pull/72660), [#72682](https://github.com/anomalyco/opencode/pull/72682), [#72690](https://github.com/anomalyco/opencode/pull/72690), [#72694](https://github.com/anomalyco/opencode/pull/72694), [#72701](https://github.com/anomalyco/opencode/pull/72701), [#72718](https://github.com/anomalyco/opencode/pull/72718), [#72728](https://github.com/anomalyco/opencode/pull/72728), [#72741](https://github.com/anomalyco/opencode/pull/72741), [#72765](https://github.com/anomalyco/opencode/pull/72765), [#72805](https://github.com/anomalyco/opencode/pull/72805))


## v2.6.3 — 2026-12-17

### Highlights

- **Home is back**: Home returns to the Desktop sidebar and titlebar, listing every project's sessions by day, grouped by server, with `Alt+Home` / `Cmd+B` to open it. Settings now lives on Home instead of the sidebar and titlebar. ([#72242](https://github.com/anomalyco/opencode/pull/72242))
- **Web UI auth and crash fixes**: Send same-origin credentials for reverse-proxy auth, guard startup Wasm warm-up, and fix a Firefox subagent crash. ([#72181](https://github.com/anomalyco/opencode/pull/72181), [#72165](https://github.com/anomalyco/opencode/pull/72165), [#72160](https://github.com/anomalyco/opencode/pull/72160))
- **Wayland and Linux browser fixes**: Remember Wayland window size, maximized, and fullscreen state, and start the browser engine under `umask 0002`. ([#72136](https://github.com/anomalyco/opencode/pull/72136), [#72201](https://github.com/anomalyco/opencode/pull/72201))
- **macOS accents and custom themes**: Restore the macOS press-and-hold accent picker and load custom desktop theme JSON files from config folders. ([#72227](https://github.com/anomalyco/opencode/pull/72227), [#72167](https://github.com/anomalyco/opencode/pull/72167))
- **Taskbar badge and browser dialogs**: Exclude archived sessions from unread badges and fix delayed typing in browser Basic Auth and JS prompts. ([#72139](https://github.com/anomalyco/opencode/pull/72139), [#72200](https://github.com/anomalyco/opencode/pull/72200), [#72212](https://github.com/anomalyco/opencode/pull/72212), [#72186](https://github.com/anomalyco/opencode/pull/72186))
- **MCP Apps restored**: Re-enable experimental **MCP Apps** support in Desktop. ([#72076](https://github.com/anomalyco/opencode/pull/72076))

### Core

#### Bug fixes

- Stop `claude-agent` sessions from writing to Claude Code's scratchpad under `/var/tmp`, and give them OpenCode's temp directory guidance. ([#72317](https://github.com/anomalyco/opencode/pull/72317))
- Keep late MCP responses from surfacing as disconnect errors. ([#72293](https://github.com/anomalyco/opencode/pull/72293))
- Use the configured `shell` for persistent terminals opened from Desktop instead of always falling back to `$SHELL`. ([#72231](https://github.com/anomalyco/opencode/pull/72231))
- Clarify the `watch` tool description: re-watching the same target updates the existing watch, and `unattended` applies to it immediately. ([#72000](https://github.com/anomalyco/opencode/pull/72000))
- Keep the `/goal` reminder prompt prefix stable after compaction to preserve prompt caching. ([#72057](https://github.com/anomalyco/opencode/pull/72057))
- Skip unnecessary git snapshots on metadata-only revert stages, removing a 1–1.4 s delay when stopping an unanswered prompt. ([#72170](https://github.com/anomalyco/opencode/pull/72170))

### TUI

#### Improvements

- Add `Ctrl+Shift+P` and `Super+K` as secondary shortcuts for the command palette. ([#72194](https://github.com/anomalyco/opencode/pull/72194))
- Bind `Super+Alt+[` and `Super+Alt+]` to step between user messages. ([#72197](https://github.com/anomalyco/opencode/pull/72197))

### Desktop

#### Improvements

- Show up to six images or videos per turn in the timeline; `+N` opens the rest in the **Media** panel (experimental **Media in the timeline**). ([#72312](https://github.com/anomalyco/opencode/pull/72312))
- Add a **None** option to **Row actions** and match its dropdown to the other Settings menus. ([#72269](https://github.com/anomalyco/opencode/pull/72269))
- Bring back **Home** in the sidebar (side tabs and sessions layouts) and the titlebar (top tabs): every server's projects with all their sessions by day, grouped by server when more than one is connected, and click a server to focus it. `Alt+Home` and `Cmd+B` open Home again instead of the search dialog. Settings moves from the sidebar and titlebar to Home (`Cmd+,` still opens it). ([#72242](https://github.com/anomalyco/opencode/pull/72242))
- Restore experimental **MCP Apps** (`io.modelcontextprotocol/ui`) frontend support in Desktop behind the existing `mcp_apps` flag. ([#72076](https://github.com/anomalyco/opencode/pull/72076))
- Simplify the experimental **Model favorites** picker: effort shows next to the model name, the star and drag handle appear on hover, and holding `Cmd`/`Ctrl` reveals shortcuts. ([#72263](https://github.com/anomalyco/opencode/pull/72263))
- Add a **Record keys** toggle in **Settings → Shortcuts** to search keybindings by pressing a key combination. ([#72185](https://github.com/anomalyco/opencode/pull/72185))
- Add `Cmd+Shift+[` and `Cmd+Shift+]` as default macOS shortcuts for cycling between tabs. ([#72183](https://github.com/anomalyco/opencode/pull/72183))
- Add a **Search recently closed** shortcut (`Ctrl+H` on Windows and Linux; unbound by default on macOS). ([#72184](https://github.com/anomalyco/opencode/pull/72184))

#### Bug fixes

- Match the sidebar's session title and section heading weight to 2.5.1. ([#72273](https://github.com/anomalyco/opencode/pull/72273))
- Keep Review toolbar controls from overlapping on narrow panels. ([#72332](https://github.com/anomalyco/opencode/pull/72332))
- Leave `Option+Left` for word navigation in question answers on macOS web. ([#72329](https://github.com/anomalyco/opencode/pull/72329))
- Accessibility: composer pickers announce their current selection, attachment remove buttons name the attachment, and the timeline is reachable as a document with caret browsing for NVDA, JAWS and Narrator. ([#72334](https://github.com/anomalyco/opencode/pull/72334), [#72315](https://github.com/anomalyco/opencode/pull/72315), [#72307](https://github.com/anomalyco/opencode/pull/72307))
- Send same-origin credentials on Web UI fetches so session-cookie forward-auth and HTTP Basic reverse proxies keep working. ([#72181](https://github.com/anomalyco/opencode/pull/72181))
- Guard WebAssembly startup warm-up workers against headless Chromium and crash loops. ([#72165](https://github.com/anomalyco/opencode/pull/72165))
- Fix a Web UI crash in Firefox when creating a subagent by isolating paint-keep state across paint walks. ([#72160](https://github.com/anomalyco/opencode/pull/72160))
- Persist window size, maximized, and fullscreen state across restarts on Linux Wayland, including the pop-out Settings window and reopened windows. ([#72136](https://github.com/anomalyco/opencode/pull/72136))
- Allow Linux built-in browser engine startup when an IPC socket ancestor directory is group-writable (`0775`) and owned by the user's primary group (default `umask 0002`). ([#72201](https://github.com/anomalyco/opencode/pull/72201))
- Restore the macOS press-and-hold accent picker, parse single-line `\[...\]` display math, keep inline math opaque to emphasis/strikethrough, and omit absent trailing Markdown table cells. ([#72227](https://github.com/anomalyco/opencode/pull/72227))
- Render keystrokes immediately in the built-in browser's HTTP Basic Auth dialog, JS `prompt()` input, and "stop dialogs" checkbox. ([#72186](https://github.com/anomalyco/opencode/pull/72186))
- Display the full command, script or prompt text, input arguments, and resources when approving an automation in the permission prompt. ([#72214](https://github.com/anomalyco/opencode/pull/72214))
- Exclude archived sessions from taskbar and dock unread badges, resolve unread state on the root session, require loaded session info for manual unread, and share `session_unread` with the badge summary. ([#72139](https://github.com/anomalyco/opencode/pull/72139), [#72200](https://github.com/anomalyco/opencode/pull/72200), [#72212](https://github.com/anomalyco/opencode/pull/72212))
- Re-render the Files Markdown preview once off-thread math rendering finishes instead of leaving raw LaTeX visible. ([#72209](https://github.com/anomalyco/opencode/pull/72209))
- Eliminate the ~28 px upward transcript bounce when a turn hands off from **Working** to **Thinking** while pinned to the bottom. ([#72156](https://github.com/anomalyco/opencode/pull/72156))
- Fix **… → Copy path** in the built-in file preview toolbar when connected to a remote server. ([#72173](https://github.com/anomalyco/opencode/pull/72173))
- Discover and load custom desktop theme JSON files from `$OPENCODE_CONFIG_DIR/themes` (or XDG/`~/.config/opencode/themes`) and the active project's `.opencode/themes`. ([#72167](https://github.com/anomalyco/opencode/pull/72167))
- Preserve migrated V1 projects on boot. ([#72171](https://github.com/anomalyco/opencode/pull/72171))
- Avoid quadratic string truncation on browser MCP results such as `browser_evaluate`. ([#71979](https://github.com/anomalyco/opencode/pull/71979))
- Localize **Context** panel labels, tooltips, and charts across all 62 locales. ([#72235](https://github.com/anomalyco/opencode/pull/72235))
- Update the embedded Rune runtime with Wayland `BTN_SIDE`/`BTN_EXTRA` Back and Forward navigation, fast-fail on Linux portal crash, macOS open-panel checkbox disclosure, Windows file-dialog `SetFolder` fallback, AVIF header validation, and fractional-scale text fill drift fixes. ([#72210](https://github.com/anomalyco/opencode/pull/72210))
- Fix a macOS launch crash on GPUs whose Metal driver lacks `MTLSharedEvent`. ([#72254](https://github.com/anomalyco/opencode/pull/72254))
- Update the embedded Rune runtime: CJK punctuation no longer falls back to symbol fonts on macOS, multiline display math right after prose renders, and stalls in the `rst` and `asciidoc` highlighters are fixed. ([#72261](https://github.com/anomalyco/opencode/pull/72261), [#72280](https://github.com/anomalyco/opencode/pull/72280), [#72319](https://github.com/anomalyco/opencode/pull/72319))

## v2.6.1 — 2026-12-17

### Highlights

- **Web UI upgrade fixes**: Restore `v2.5.1` web tabs and settings, show the real version and channel, and lazy-load secondary Wasm chunks. ([#72087](https://github.com/anomalyco/opencode/pull/72087), [#72078](https://github.com/anomalyco/opencode/pull/72078), [#72045](https://github.com/anomalyco/opencode/pull/72045), [#72081](https://github.com/anomalyco/opencode/pull/72081), [#72085](https://github.com/anomalyco/opencode/pull/72085), [#72092](https://github.com/anomalyco/opencode/pull/72092))
- **WSL and Linux startup**: Fix WSL sidecar hangs on Windows and fall back to the bundled Linux CLI when staging fails. ([#72058](https://github.com/anomalyco/opencode/pull/72058), [#72096](https://github.com/anomalyco/opencode/pull/72096), [#72071](https://github.com/anomalyco/opencode/pull/72071))
- **Browser cookies and crash fix**: Fix macOS `v2.5.1` cookie import retries and a crash typing non-ASCII text in the address bar. ([#72111](https://github.com/anomalyco/opencode/pull/72111), [#72064](https://github.com/anomalyco/opencode/pull/72064))
- **Hex dictation and sounds**: Fix dropped Hex transcripts on Windows and restore 44.1 kHz notification sounds. ([#72112](https://github.com/anomalyco/opencode/pull/72112), [#72126](https://github.com/anomalyco/opencode/pull/72126), [#72103](https://github.com/anomalyco/opencode/pull/72103))
- **Input and Firefox sharpness**: Fix Linux `fcitx5` IME, macOS double-space period and Russian `Ctrl+,/.`, `Ctrl+Insert` copy, and blurry 4K Firefox rendering. ([#72095](https://github.com/anomalyco/opencode/pull/72095), [#72119](https://github.com/anomalyco/opencode/pull/72119), [#72125](https://github.com/anomalyco/opencode/pull/72125))

### Desktop

#### Improvements

- Split Settings, Connect/MCP/diagnostic overlays, the Psychoscript plugin runtime, and workspace Files/Review/Terminal panes into on-demand Wasm chunks (using shared linear memory, no extra headers required) so the Web UI downloads and compiles less at startup. ([#72045](https://github.com/anomalyco/opencode/pull/72045), [#72081](https://github.com/anomalyco/opencode/pull/72081), [#72085](https://github.com/anomalyco/opencode/pull/72085), [#72092](https://github.com/anomalyco/opencode/pull/72092))
- Graduate **New question UI** out of **Settings → Experimental** and remove the classic question dock fallback. ([#72065](https://github.com/anomalyco/opencode/pull/72065))
- Keep the Review side panel retained across toggles (with a 30-second rest cooldown) to eliminate open/close frame spikes. ([#72027](https://github.com/anomalyco/opencode/pull/72027))
- Reduce CPU work when opening long prompts and keep a stable scroll anchor when collapsing them. ([#72101](https://github.com/anomalyco/opencode/pull/72101))

#### Bug fixes

- Migrate `v2.5.1` web `localStorage` tabs, closed tabs, side-panel state, active route, and settings on upgrade (including users who already landed on an empty `v2.6.0` tab). ([#72087](https://github.com/anomalyco/opencode/pull/72087))
- Forward `OPENCODE_VERSION` and `OPENCODE_CHANNEL` into Rune Web release builds so `opencode serve` web clients display the real version and channel instead of `0.0.1` / `dev`. ([#72078](https://github.com/anomalyco/opencode/pull/72078))
- Use the server directory picker in the Web UI for loopback servers (`127.0.0.1` and `localhost`), fixing **Add project** and **Open project** over `opencode serve` and `opencode pair`. ([#72138](https://github.com/anomalyco/opencode/pull/72138))
- Fix Windows WSL managed sidecar startup deadlocks on `> 4 KiB` stdin payloads, pass `--foreground` to the login-shell `PATH` probe timeout so WSL sessions do not stall for 6 seconds or drop `PATH` entries, and surface spawn errors. ([#72058](https://github.com/anomalyco/opencode/pull/72058), [#72096](https://github.com/anomalyco/opencode/pull/72096))
- Fall back to the bundled Linux CLI when staging into `~/.local/share` fails (for example on read-only, full, or lockless filesystems) and align sidecar discovery with the active `XDG_STATE_HOME`. ([#72071](https://github.com/anomalyco/opencode/pull/72071))
- Fix a panic in the built-in browser address bar when typing multi-byte UTF-8 characters (such as Cyrillic, CJK, accented Latin, or emoji) during history search. ([#72064](https://github.com/anomalyco/opencode/pull/72064))
- Fix macOS `v2.5.1` Electron browser cookie migration and manual **Import** retries so saved logins load instead of settling silently on `key_unavailable` without a Keychain prompt. ([#72111](https://github.com/anomalyco/opencode/pull/72111))
- Send an empty body on bodyless Hex `POST` requests so Windows Hex dictation no longer drops finished transcripts or fails with `"Lost Hex while listening"`. ([#72112](https://github.com/anomalyco/opencode/pull/72112), [#72126](https://github.com/anomalyco/opencode/pull/72126))
- Fix dragging session tabs to reorder in the vertical **Tabs** sidebar when manual tab groups are expanded. ([#72093](https://github.com/anomalyco/opencode/pull/72093), [#72108](https://github.com/anomalyco/opencode/pull/72108))
- Restore the 44.1 kHz sample rate for bundled notification sounds so clips no longer sound muffled compared to `v2.5.1`. ([#72103](https://github.com/anomalyco/opencode/pull/72103))
- Fix X11 XIM event filtering, flushing, and fallback IM recovery (restoring `fcitx5` input on Linux) and raise the Web UI CPU canvas soft pixel cap so 4K Firefox displays with fractional scaling stay sharp. ([#72095](https://github.com/anomalyco/opencode/pull/72095))
- Support `Ctrl+Insert` to copy selected text on Windows and Linux and opt-in macOS "Add period with double-space" text substitution in the composer. ([#72119](https://github.com/anomalyco/opencode/pull/72119))
- Commit non-alphabetic macOS `insertText` input under `Ctrl` so `Ctrl+,` and `Ctrl+.` insert punctuation on the Russian keyboard layout. ([#72125](https://github.com/anomalyco/opencode/pull/72125))
- Support `Ctrl+N` and `Ctrl+P` selection navigation on macOS in Command palette, Settings search, and Jump to message. ([#72090](https://github.com/anomalyco/opencode/pull/72090))
- Pass physical-pixel mouse coordinates to the built-in terminal emulator so hover, clicks, drags, and scroll events align under the pointer when display scaling or zoom is active. ([#72116](https://github.com/anomalyco/opencode/pull/72116))
- Keep visible Browser tabs sized properly when toggling the left sidebar. ([#72026](https://github.com/anomalyco/opencode/pull/72026))
- Open files with **Open in** (Zed, VS Code, Cursor) alongside their session's project folder instead of as a lone buffer. ([#72008](https://github.com/anomalyco/opencode/pull/72008))
- Restore click-to-load inline local media controls in home and broad local sessions. ([#72023](https://github.com/anomalyco/opencode/pull/72023))
- Update the embedded Rune runtime with additional Metal/Vulkan rendering, Wayland text-input leave/commit, Windows startup pacing, and virtual-list scrolling fixes. ([#72030](https://github.com/anomalyco/opencode/pull/72030), [#72039](https://github.com/anomalyco/opencode/pull/72039), [#72073](https://github.com/anomalyco/opencode/pull/72073))


## v2.6.0 — 2026-12-17

### Highlights

- **Goodbye Electron: Native Desktop and Web on Rune**: Up to 100× faster, as low as 40 MB CPU / 90 MB GPU in Windows Task Manager, and up to 40% smaller installers. We ditched Electron for Rust on Rune with fluid motion, zero Chromium at launch, automatic v2.5.1 migration, and the same app in your browser. ([#70567](https://github.com/anomalyco/opencode/pull/70567), [#70593](https://github.com/anomalyco/opencode/pull/70593))
- **Experimental Psychoscript GUI Plugins**: Extend OpenCode Desktop with zero-build plain JavaScript (`.js`) plugins and a `plugin.toml` manifest, using the same contract our built-in browser, terminal, and review plugins run on. Install with `opencode plugin add`, approve permissions, and live-reload with `--plugin-hot`. ([#70596](https://github.com/anomalyco/opencode/pull/70596), [#70624](https://github.com/anomalyco/opencode/pull/70624))
- **Automations Workbench and Live Edits**: Manage automations in a full-width workbench showing full scripts and arguments inline, and inspect a session's automations inside the **Details** side panel. Edit automations in place without losing history or state, and set an optional `timeout` now that the 30-second code cap is gone. ([#70829](https://github.com/anomalyco/opencode/pull/70829), [#69833](https://github.com/anomalyco/opencode/pull/69833), [#69595](https://github.com/anomalyco/opencode/pull/69595))
- **Auto-Compaction Matches Official Providers**: Long sessions now compact before they grow slow and expensive. 1M-context Claude models auto-compact near 367k tokens (matching Anthropic's default instead of 850k), and direct OpenAI API keys cap GPT-6.1+ Sol and Terra at Codex's 500k window. Opt out anytime in config. ([#69198](https://github.com/anomalyco/opencode/pull/69198), [#70839](https://github.com/anomalyco/opencode/pull/70839))
- **Two Levels of Subagents by Default**: Subagents can now delegate to their own subagents out of the box, with default nesting raised from 1 to 2 and `general` allowed to spawn child subagents. Local sessions can also create and message other sessions directly without enabling a flag. ([#70264](https://github.com/anomalyco/opencode/pull/70264), [#71503](https://github.com/anomalyco/opencode/pull/71503))
- **Reworked Sidebar and Navigation**: Top tabs remain the default, and a streamlined **Navigation** layout now replaces the legacy sidebar and Inbox view. Switch between **Tabs** (Top or Side) and the new **Sidebar** list (**Pinned** and **Recent**) under **Settings → Preferences** (**Layout** and **Tab position**). ([#71934](https://github.com/anomalyco/opencode/pull/71934), [#71992](https://github.com/anomalyco/opencode/pull/71992))
- **Tab Tear-Out and Reopen Closed Windows**: In **Tabs** mode, pull any tab off the strip into its own window or drop it into another window. Restore closed windows from the Undo toast, and reopen closed draft tabs (with attachments) for up to 7 days with `Cmd/Ctrl+Shift+T`. ([#70567](https://github.com/anomalyco/opencode/pull/70567))
- **Richer Image Generation and Live Video Progress**: Pass up to 16 reference images (up from 8) plus `aspect` and `resolution` (`1K`, `2K`, `4K`) to `generate_image`, and keep every returned image instead of only the first. Active renders stream live progress in the TUI composer (`ctrl+d` to cancel) and Desktop's activity capsule. ([#71061](https://github.com/anomalyco/opencode/pull/71061), [#69772](https://github.com/anomalyco/opencode/pull/69772), [#71648](https://github.com/anomalyco/opencode/pull/71648), [#71654](https://github.com/anomalyco/opencode/pull/71654))
- **GPT-6.3 Astra Prompt, Persistent Mode, and Cache Stats**: Use a dedicated system prompt for GPT-6.3 Astra everywhere, plus a `persistent` variant with deadline reminders on OpenAI API keys and ChatGPT or Codex sign-ins. Supported Chat Completions models keep prompt caches intact on updates, and the TUI shows live cache-hit rates and subagent spend. ([#70836](https://github.com/anomalyco/opencode/pull/70836), [#70824](https://github.com/anomalyco/opencode/pull/70824), [#71264](https://github.com/anomalyco/opencode/pull/71264))
- **Browser Tab Mute Controls and Video Playback**: The built-in browser now runs in an isolated sandbox with H.264, AAC, and HEVC playback on macOS, Windows, and Linux, importing your Electron cookies on first start. Audible tabs show a speaker badge with one-click mute, and agent-opened pages start muted by default. ([#70734](https://github.com/anomalyco/opencode/pull/70734), [#71091](https://github.com/anomalyco/opencode/pull/71091))
- **Smaller Delta Updates and AppImage Auto-Updates**: Desktop updates now apply verified binary deltas instead of re-downloading the full app each release. Writable Linux AppImages and unpacked `.tar.zst` installs update in place, Linux builds target `glibc 2.31`, and Nix gains a native desktop package. ([#70702](https://github.com/anomalyco/opencode/pull/70702), [#70588](https://github.com/anomalyco/opencode/pull/70588))
- **MCP Server Skills, Gateways, and Company Sign-In**: Connected MCP servers now expose their own skills (`<server>:<skill>`) without a flag. LiteLLM, Kong AI Gateway, and company sign-in (`identities`) also ship on by default, alongside automatic model discovery for custom providers via `providers.<id>.discovery`. ([#69563](https://github.com/anomalyco/opencode/pull/69563), [#70003](https://github.com/anomalyco/opencode/pull/70003), [#70099](https://github.com/anomalyco/opencode/pull/70099), [#71655](https://github.com/anomalyco/opencode/pull/71655))

### Breaking changes

#### Desktop: GUI plugins move to Psychoscript ahead of stable

OpenCode Desktop and the embedded Web UI now run on Rune instead of Electron and SolidJS. The `beta` desktop channel is retired; only **OpenCode** (`latest`) and **OpenCode Dev** (`dev`) publish. ([#70567](https://github.com/anomalyco/opencode/pull/70567), [#71136](https://github.com/anomalyco/opencode/pull/71136))

- **GUI plugins moving to Psychoscript.** As GUI plugins approach their stable release, old Electron and legacy GUI plugins now run on Psychoscript instead of the Electron/SolidJS runtime, so existing GUI plugins will need an update (`server` and `tui` entrypoints keep working). We have no further plans to change the plugin runtime and plan to move GUI plugins to stable soon. Update imports from `@opencode/plugin/gui*` to `@opencode/plugin/gui-experimental/*` (note: `GET /api/plugin/gui` now returns local paths instead of `code`, so GUI plugins load from your local sidecar only). ([#70590](https://github.com/anomalyco/opencode/pull/70590), [#70591](https://github.com/anomalyco/opencode/pull/70591))
- **Navigation layout and legacy views.** Top tabs remain the default, while the legacy sidebar, Inbox layout, old tab groups, and old organize/tab-grouping settings are removed. Switch between **Tabs** (Top or Side) and the new **Sidebar** list in **Settings → Preferences** (**Layout** and **Tab position**). ([#71934](https://github.com/anomalyco/opencode/pull/71934), [#71992](https://github.com/anomalyco/opencode/pull/71992))
- **Web links open in your default browser.** Clicking a web link now opens your OS default browser instead of OpenCode's built-in browser, and **Settings → Browser → Open links in** is removed. Hold `Shift` while clicking—or right-click and choose **Open in OpenCode's browser**—to open a link inside OpenCode (plugin and agent opens still use the built-in browser). ([#71939](https://github.com/anomalyco/opencode/pull/71939))
- **Platforms and browser download.** Desktop requires macOS 13.0+, Windows 10 1803+, or Linux `glibc 2.31+`. When `browser` is enabled, Desktop downloads a ~134–186 MB browser engine in the background shortly after launch (paused on metered or Low Power connections on Windows and macOS, not Linux); disable `browser` to skip it.
- **Desktop environment variables.** `OPENCODE_DESKTOP_DISABLE_PROTOCOL_REGISTRATION`, `OPENCODE_DESKTOP_REMOTE_DEBUGGING_PORT`, `OPENCODE_DESKTOP_TEST_ROOT`, `OPENCODE_DESKTOP_USER_DATA`, `OPENCODE_DISABLE_EMBEDDED_WEB_UI`, and `OPENCODE_TEST_ONBOARDING` are removed. Use `OPENCODE_DISABLE_AUTOUPDATE` to opt out of updates and `OPENCODE_NO_LOCAL_SERVER` for remote-only mode. ([#71700](https://github.com/anomalyco/opencode/pull/71700))

#### Web UI: newer browsers and cookie-free pairing are required

- **Newer browsers required.** The embedded `opencode serve` Web UI requires WebAssembly JSPI: Chrome or Edge 137+, Firefox 153+, Safari 27+, or iOS/iPadOS 27+ (all iPhone and iPad browsers). WebGPU is optional.
- **Re-pair browser sessions.** `opencode_session` cookies are no longer issued or accepted. `GET /auth/connect/:code` redirects browsers to `/#pair=<code>` without setting a cookie; API clients redeem with `Accept: application/json` and pass the token via `Authorization: Basic` (now enforcing `config.username`).
- **Custom reverse-proxy cache rules.** Reverse proxies work out of the box. Just keep the server's `Cache-Control` (`no-cache`) and `ETag` headers intact instead of forcing `immutable` caching on `app.js` and `app_bg.wasm`.
- **Desktop-only file previews.** In the embedded Web UI, Office and inline PDF previews are desktop-only for now (Desktop retains full support).

#### Nix: CLI flake package temporarily omits the embedded Web UI

Standard CLI builds (npm, Homebrew, AUR, the install script, and Desktop) still embed the Web UI. Only the Nix flake `opencode` package temporarily builds with `--skip-web-ui` until a dedicated Nix derivation compiles the Rust WebAssembly bundle (`packages/desktop/apps/web`). A native `packages.<system>.desktop` package (auto-updates disabled) replaces `nix/electron.nix`. ([#70588](https://github.com/anomalyco/opencode/pull/70588))

#### Core: default behavior and config changes

- **Claude and GPT context limits.** Claude models above 432k now cap at `432,000` tokens across all providers, including Claude Agent subscriptions, auto-compacting near `367,200` to match Anthropic's default for 1M models. On direct OpenAI API keys, GPT-6.1+ Sol and Terra cap at `500,000` input tokens (matching Codex's default; long-context API rates still apply above 272k), older Sol and Terra cap at `272,000`, and other metered GPT models cap at their first catalog price-tier increase. Opt out with `"-opencode.provider.claude-context-caps"` or `"-opencode.provider.openai-context-caps"` in `plugins`, or set `limit.context`. ([#69198](https://github.com/anomalyco/opencode/pull/69198), [#70839](https://github.com/anomalyco/opencode/pull/70839))
- **Console workspace config.** `model`, `default_agent`, `compaction`, `tool_output`, `media`, `warming`, and `agents` sent by OpenCode Console now apply automatically (user and project config still override them). ([#71019](https://github.com/anomalyco/opencode/pull/71019))
- **Timeouts.** Code automations no longer stop at 30 seconds by default; set an explicit `timeout` (for example `"30 seconds"`) where needed. Foreground `shell` tool calls cap their wait at 10 minutes before moving to the background. ([#69595](https://github.com/anomalyco/opencode/pull/69595), [#70287](https://github.com/anomalyco/opencode/pull/70287))
- **Desktop settings, shortcuts, and TUI tabs.** **Default worktree destination** splits into **New sessions start in** and **Worktree**. On Windows and Linux, `Ctrl+G` is Find next (`Esc` stops a session) and `Alt+Home` opens Search sessions. TUI stores tabs and terminal selections per remote `--server` URL, so existing remote sessions start with fresh tabs. ([#70779](https://github.com/anomalyco/opencode/pull/70779), [#70890](https://github.com/anomalyco/opencode/pull/70890))
- **Upgrades and CPU floor.** The updated Code Mode catalog causes a one-time prompt-cache miss on active sessions, and `tools.shell()` omits `shellID` and `pid`. SQLite migrations are forward-only, and the installer rejects Linux x64 CPUs missing `SSE4.2`+`POPCNT` and Intel Macs missing `AVX`. ([#70027](https://github.com/anomalyco/opencode/pull/70027))

#### SDK: `@opencode/ai`, plugin host, and OpenTUI changes

- **`@opencode/ai` (library consumers only).** Consolidated errors under `AIError.*`, removed `ai.object` structured output, renamed Effect layers, removed `@opencode/ai/internal` and `@opencode/ai/providers/openai-compatible-responses`, made `LanguageModel` type-only (moving `Provider` to `@opencode/ai`), restricted `ai.text` to plain input, defaulted string tool results to text, and changed `TextPart.make` to take an object. See `packages/ai/CHANGELOG.md`. ([#69774](https://github.com/anomalyco/opencode/pull/69774))
- **Plugin host and OpenTUI.** `Host.Entrypoints.gui` is now `{ format: "psychoscript", manifest } | { format: "legacy-cjs", file }`. `@opentui/solid` removes unused `TextareaProps.onKeyPress` (use `onKeyDown`). ([#71349](https://github.com/anomalyco/opencode/pull/71349))

### Core

#### Improvements

- Enable LiteLLM, Kong AI Gateway, and company sign-in (`identities`) by default, removing their experimental flags. ([#70003](https://github.com/anomalyco/opencode/pull/70003), [#70099](https://github.com/anomalyco/opencode/pull/70099))
- Enable automatic model discovery for custom providers via `providers.<id>.discovery` (`openai`, `openrouter`, or `litellm`), with client certificate support and incremental updates. ([#71655](https://github.com/anomalyco/opencode/pull/71655))
- Add experimental Portkey (`experimental.portkey`) and Bifrost (`experimental.bifrost`) gateway providers, off by default. ([#69096](https://github.com/anomalyco/opencode/pull/69096))
- Read Windows managed config from Group Policy at `HKLM\SOFTWARE\Policies\opencode`, outranking `ProgramData` and user or project config. ([#69529](https://github.com/anomalyco/opencode/pull/69529))
- Expand OpenCode Console workspace config to set `model`, `default_agent`, `compaction`, `tool_output`, `media`, `warming`, and `agents` (stripping remote `allow` and `request` rules), and revoke the Console refresh token on logout. ([#71019](https://github.com/anomalyco/opencode/pull/71019))
- Enable MCP server skills (`<server>:<skill>`) by default and retry transient MCP resource read failures up to twice. ([#69563](https://github.com/anomalyco/opencode/pull/69563))
- Match official provider context defaults: cap Claude models above 432k at `432,000` tokens across all providers (including Claude Agent subscriptions, auto-compacting near `367,200`), and cap direct OpenAI API keys at Codex's `500,000` input tokens for GPT-6.1+ Sol and Terra, `272,000` for older Sol and Terra, and the first catalog price-tier increase for other metered GPT models. ([#69198](https://github.com/anomalyco/opencode/pull/69198), [#70839](https://github.com/anomalyco/opencode/pull/70839))
- Raise default subagent nesting depth from `1` to `2` (allowing `general` to spawn subagents), and enable `opencode.session.create` and `opencode.session.prompt` by default in local sessions. ([#70264](https://github.com/anomalyco/opencode/pull/70264), [#71503](https://github.com/anomalyco/opencode/pull/71503))
- Upgrade Code Mode: default `execute` strips erasable TypeScript annotations automatically, preserves `ArrayBuffer` values and all standard typed arrays, exposes `sessionID`, and can call offered direct tools via `tools.<name>(...)`. When `codemode_repl` or `full_codemode` is enabled (off by default in releases), add a real `globalThis` and resume suspended scripts across future updates. ([#70955](https://github.com/anomalyco/opencode/pull/70955), [#71308](https://github.com/anomalyco/opencode/pull/71308))
- Add a dedicated system prompt for GPT-6.3 Astra everywhere, plus a `persistent` variant with deadline reminders on OpenAI API keys and ChatGPT or Codex sign-ins (not OpenCode Zen or Console), and update prompts for Muse Ember and Kimi. ([#70836](https://github.com/anomalyco/opencode/pull/70836), [#70824](https://github.com/anomalyco/opencode/pull/70824))
- Preserve prompt caches on mid-session updates for supported Chat Completions models such as DeepSeek V4.1-Flash and V4-Pro. ([#71264](https://github.com/anomalyco/opencode/pull/71264))
- Expand `generate_image` to up to 16 reference images (up from 8) plus `aspect` and `resolution` (`1K`, `2K`, `4K`) while saving every returned image, and add live progress for video renders (including xAI video cancellation). ([#71061](https://github.com/anomalyco/opencode/pull/71061), [#69772](https://github.com/anomalyco/opencode/pull/69772))
- Add experimental `POST /api/experimental/generate/speech` (xAI and OpenCode speech) and `POST /api/experimental/generate/transcription` (optional word or segment timestamps), plus custom and Console realtime voice providers. ([#70112](https://github.com/anomalyco/opencode/pull/70112), [#68726](https://github.com/anomalyco/opencode/pull/68726))
- Add Meta Muse Video 2 (`muse-video-2.0`) video generation, Google Interactions and DeepInfra image generation, and inline audio and video input across OpenAI, Chat Completions, Mistral, Meta, Amazon Bedrock, and Cohere. ([#71956](https://github.com/anomalyco/opencode/pull/71956), [#69944](https://github.com/anomalyco/opencode/pull/69944), [#70188](https://github.com/anomalyco/opencode/pull/70188))
- Add Perplexity (`perplexity`) as a web search provider when a Perplexity API key is connected via `/connect` or `PERPLEXITY_API_KEY` (not Perplexity Agent keys; searches bill to your connected key). Thanks [@andrewmadson-pplx](https://github.com/andrewmadson-pplx). ([#71435](https://github.com/anomalyco/opencode/pull/71435))
- Add `automation.update` to edit automations in place without losing IDs or state, and replace the fixed 30-second code automation cap with an optional `timeout`. ([#69833](https://github.com/anomalyco/opencode/pull/69833), [#69595](https://github.com/anomalyco/opencode/pull/69595))
- Improve project icon discovery (including `.icns` and Icon Composer SVGs) and show Google's Unpaid Services Terms during Google AI Ultra sign-in. ([#69569](https://github.com/anomalyco/opencode/pull/69569), [#69536](https://github.com/anomalyco/opencode/pull/69536))
- Add opt-in experimental flags (off by default in releases): `idle_compaction`, `subagent_join`, `codemode_wait`, `codemode_shell_timeout`, `session_asset`, `media_blob`, and `identity_status`. ([#71266](https://github.com/anomalyco/opencode/pull/71266))
- Update bundled `@opencode/pty` to `0.6.1`, freeing pipes and threads from exited commands. ([#70256](https://github.com/anomalyco/opencode/pull/70256))

#### Bug fixes

- **Security:** Strip custom headers when credentialed media downloads redirect to a different origin. ([#70088](https://github.com/anomalyco/opencode/pull/70088))
- Drop provider-specific state (item IDs, encrypted reasoning, signatures) when continuing a session under a different account. ([#69851](https://github.com/anomalyco/opencode/pull/69851))
- Skip automatic Git snapshotting when the workspace is `$HOME`, the filesystem root, or contains OpenCode's data directory, preventing hangs on dotfiles repos. ([#69455](https://github.com/anomalyco/opencode/pull/69455))
- Pass company identity tokens to Azure and Vertex, keep Azure listed after sign-in, drop LiteLLM models on sign-out, update MCP sign-in on identity changes, and wait for plugins before CLI logout so revoke hooks run. ([#70208](https://github.com/anomalyco/opencode/pull/70208), [#70935](https://github.com/anomalyco/opencode/pull/70935))
- Enable prompt caching for Claude on Microsoft Foundry (Azure), preserve caches on the final max-steps call, and fix cache pricing, markers on tool-call and media parts, and MCP schema ordering. ([#70548](https://github.com/anomalyco/opencode/pull/70548), [#70023](https://github.com/anomalyco/opencode/pull/70023))
- Stream raw Open Responses reasoning deltas live, fixing delayed reasoning on vLLM, Alibaba, MiniMax, and Bedrock Mantle. Thanks [@xpc123](https://github.com/xpc123). ([#70344](https://github.com/anomalyco/opencode/pull/70344))
- Keep Git diff context below Windows' 32-bit overflow so nearby hunk merges stop printing the entire file. Thanks [@Dexaroz](https://github.com/Dexaroz). ([#70516](https://github.com/anomalyco/opencode/pull/70516))
- Stop claiming the automation leader lease when `automations: false` so disabled processes do not block due runs. Thanks [@S1lence13](https://github.com/S1lence13). ([#68839](https://github.com/anomalyco/opencode/pull/68839))
- Send OpenCode's `User-Agent` header on all AI HTTP requests. Thanks [@markmcd](https://github.com/markmcd). ([#69058](https://github.com/anomalyco/opencode/pull/69058), [#69584](https://github.com/anomalyco/opencode/pull/69584))
- Stop cancelling one `agent()` call in Code Mode from cancelling its siblings, list completed tool calls on script failure, and prefer structured MCP errors. ([#71173](https://github.com/anomalyco/opencode/pull/71173))
- Stop retrying queued image and transcription jobs once polling starts (preventing double-billing), cancel queued jobs on abort, resume video jobs after restarts, match saved image extensions to MIME types, and improve Gemini, xAI, and MiniMax failure reporting. ([#70299](https://github.com/anomalyco/opencode/pull/70299), [#71647](https://github.com/anomalyco/opencode/pull/71647))
- Stop truncating MCP tool descriptions at 2,048 characters, reconnect remote MCP servers returning `404` during restarts, keep text parts alongside media in `read_mcp_resource`, and prefix Claude Agent model labels with `Claude `. ([#71009](https://github.com/anomalyco/opencode/pull/71009), [#70207](https://github.com/anomalyco/opencode/pull/70207))
- Fix provider edge cases: OpenRouter reasoning replay across tool calls, corrupt cached model catalog recovery, OpenAI subscription modalities, Google and Vertex error arrays, Cohere error and timeout streams, empty `tool_choice` on Responses routes, blank Bedrock text blocks, and speech `language` forwarding. ([#71261](https://github.com/anomalyco/opencode/pull/71261), [#70271](https://github.com/anomalyco/opencode/pull/70271))
- Improve automation reliability: isolate stuck runs, notify owning sessions on auto-pause, move automations with their directory across projects, and skip reauthorization when trigger and action are unchanged. ([#68471](https://github.com/anomalyco/opencode/pull/68471))
- Stop retrying permanent TLS certificate errors (hinting at `NODE_EXTRA_CA_CERTS`), fix `opencode run --session` waiting on unrelated child sessions, preserve V1 session history on upgrade, match equivalent Unicode in patch context, replace existing plugin versions on `plugin add`, and prefer local plugins in nested Git worktrees. ([#70010](https://github.com/anomalyco/opencode/pull/70010), [#70892](https://github.com/anomalyco/opencode/pull/70892))

### TUI

#### Improvements

- Count and list running image and video jobs in the footer and composer (renaming **Scripts** to **Jobs**) with live progress and `ctrl+d` to cancel. ([#71648](https://github.com/anomalyco/opencode/pull/71648))
- Show live prompt-cache hit rates and direct-child subagent spend across the sidebar, footers, **Subagents** tab, and tool rows. ([#71264](https://github.com/anomalyco/opencode/pull/71264))
- Enable OpenCode Go limit, access-refusal, and balance notices by default, showing reset times, plan names, and next-step actions. ([#69619](https://github.com/anomalyco/opencode/pull/69619))
- List Claude Agent ahead of API key under Anthropic in `/connect`, show full wrapped plan notices during OAuth sign-in, and wrap clipped skill descriptions below the Skills list. ([#70136](https://github.com/anomalyco/opencode/pull/70136), [#71404](https://github.com/anomalyco/opencode/pull/71404))
- Upgrade OpenTUI to `0.9.18`, preventing WSLg clipboard crashes, improving focus reporting in Konsole, Zellij, and mosh, fixing Sixel images, reading terminal size when stdout is piped, and supporting `#` in project paths. ([#71349](https://github.com/anomalyco/opencode/pull/71349))
- Add opt-in **Fold compactions** and **Terminal result badges** toggles under **Experiments**. ([#70462](https://github.com/anomalyco/opencode/pull/70462))

#### Bug fixes

- Keep pinned sessions and `<leader>1–9` slots beyond the first 50 sessions visible after restart. Thanks [@OpeOginni](https://github.com/OpeOginni). ([#71012](https://github.com/anomalyco/opencode/pull/71012))
- Preserve stashed prompts across concurrent terminals and isolate tabs and terminal selections per remote `--server` URL. ([#70886](https://github.com/anomalyco/opencode/pull/70886))
- Wait for the target session before mounting with `--continue`, page older prompts in the timeline dialog, and fall back to raw source instead of closing when Mermaid layout fails. ([#71300](https://github.com/anomalyco/opencode/pull/71300), [#71250](https://github.com/anomalyco/opencode/pull/71250))
- Enter shell mode only when `!` is typed into an empty prompt, complete nested files in `@alias/` references, and preserve URL hostnames in collapsed `execute` calls. ([#71150](https://github.com/anomalyco/opencode/pull/71150))
- Keep the `system` theme paste chip readable, keep the last valid `cli.json` on reload errors, show a loading state during gateway discovery, cancel OAuth when status polling fails, make the `ctrl+b` background hint appear and respond to clicks on running scripts, stop showing reset times on free-tier limits, auto-select region-allowed Go models after subscribing, and republish the theme JSON schemas on `opencode.ai`. ([#70223](https://github.com/anomalyco/opencode/pull/70223), [#69714](https://github.com/anomalyco/opencode/pull/69714), [#70967](https://github.com/anomalyco/opencode/pull/70967), [#70524](https://github.com/anomalyco/opencode/pull/70524))

### Desktop

#### Improvements

- Rewrite OpenCode Desktop from scratch in Rust on Rune with native GPU (Metal, DX12, Vulkan) and CPU rendering, fluid motion and animations, as low as 40 MB of UI RAM on CPU rendering and 90 MB on GPU rendering as reported by Windows Task Manager (macOS Activity Monitor counts memory differently; excludes the separate `opencode` server process), up to 40% smaller installers, and no Chromium spawned at startup. Settings, tabs, drafts, panels, plugins, and servers migrate automatically from v2.5.1. ([#70567](https://github.com/anomalyco/opencode/pull/70567))
- Embed the WebAssembly Rune Web app in `opencode serve` with cookie-free pairing, an in-app server connect screen, update toasts, offline recovery, video previews, and a mobile touch bar for the terminal. ([#70593](https://github.com/anomalyco/opencode/pull/70593))
- Add experimental Psychoscript GUI plugins (`./gui-experimental` and `plugin.toml`, zero-build plain `.js`) from local sidecars with capability trust prompts, live hot reload (`--plugin-hot`), 19 contribution points, and 15 named slots (including `sidebar.footer`), using the same contract as built-in plugins. Open **View → Toggle Developer Tools** to access the **Plugin Inspector** and inline JS REPL. ([#70596](https://github.com/anomalyco/opencode/pull/70596), [#70624](https://github.com/anomalyco/opencode/pull/70624))
- Upgrade Automations with a full-width workbench, full inline scripts and arguments, a session automations list in the **Details** side panel, and cleaner wake notices. ([#70829](https://github.com/anomalyco/opencode/pull/70829), [#71941](https://github.com/anomalyco/opencode/pull/71941))
- Rework Desktop navigation around **Tabs** (Top default, or Side) and a streamlined **Sidebar** list (**Pinned** and **Recent** newest first) under **Settings → Preferences** (**Layout** and **Tab position**), with status dots on icons and animated rows. ([#71934](https://github.com/anomalyco/opencode/pull/71934), [#71992](https://github.com/anomalyco/opencode/pull/71992))
- Move the built-in browser to an isolated, OS-sandboxed engine with H.264, AAC, and HEVC playback across macOS, Windows, and Linux, importing existing Electron cookies on first start. ([#70734](https://github.com/anomalyco/opencode/pull/70734))
- Open clicked web links in your OS default browser by default, with `Shift`+click or a right-click menu (**Open link**, **Open in OpenCode's browser**, **Copy link**) to use the built-in browser. ([#71939](https://github.com/anomalyco/opencode/pull/71939))
- Add speaker badges and one-click mute on browser tabs and sessions, plus **Settings → Browser → Sound** (agent-opened pages start muted by default). ([#71091](https://github.com/anomalyco/opencode/pull/71091))
- Make permission prompts more compact with action buttons below scrollable commands and scripts, **Allow always** as primary when a saved rule applies (with **Allow once** in the menu), and name, schedule, and script rows for automations. ([#71526](https://github.com/anomalyco/opencode/pull/71526))
- In **Tabs** mode, drag any tab off the strip into a new window or into another window. Restore closed windows (up to the last 10, including tabs, panes, and unsent drafts) from the 8-second Undo toast or **Reopen closed window**, and reopen closed draft tabs (with attachments) for up to 7 days with `Cmd/Ctrl+Shift+T`.
- Open Desktop and Web straight into a restored tab or new draft, and open a new draft when closing the last tab (`Cmd+B` or `Alt+Home` opens Search sessions). Cache the last 30 viewed sessions for instant offline reading, including after a restart. ([#71475](https://github.com/anomalyco/opencode/pull/71475))
- Add integrated local Hex voice dictation (`⇧⌘M` / `Ctrl+Shift+M`, toggle or hold-to-talk) with live text streaming above the composer and timeout recovery. The mic button stays hidden and the shortcut does nothing when Hex is missing; on Windows, an installed Hex auto-launches when clicked. ([#71204](https://github.com/anomalyco/opencode/pull/71204), [#71994](https://github.com/anomalyco/opencode/pull/71994))
- Move Word, Excel, and PowerPoint previews to a lazy-downloaded native GPU renderer, add safe zero-script HTML previews, and replace the terminal emulator with native Ghostty-VT (configurable leader key, Side or Bottom placement, Option-as-Meta, and opt-in Windows shell command marks).
- Add smaller binary delta updates, in-app updates for writable Linux AppImages and unpacked `.tar.zst` installs, Linux `glibc 2.31` compatibility, and a native Windows installer that swaps Electron in place. ([#70702](https://github.com/anomalyco/opencode/pull/70702))
- Add the `packages.<system>.desktop` Nix flake package and fix Nix build and runtime packaging. Thanks [@jerome-benoit](https://github.com/jerome-benoit). ([#70588](https://github.com/anomalyco/opencode/pull/70588), [#70251](https://github.com/anomalyco/opencode/pull/70251))
- Add **Settings → Notifications → Message previews** (on by default) to show single-line reply and error previews; turn it off to hide details and quick-allow buttons while screen-sharing. ([#70818](https://github.com/anomalyco/opencode/pull/70818))
- Add **Settings → General → Close to system tray** on Windows (off by default). ([#71692](https://github.com/anomalyco/opencode/pull/71692))
- Overhaul the **Context** panel with a proportional usage map, growth strip, source breakdown, raw-context viewer, and JSON export.
- Render fenced `ui` code blocks in replies as themed, read-only layout mockups; disable the `rune-ui` plugin for raw code blocks.
- Add **Settings → Appearance → Renderer** (`Automatic`, `GPU`, `CPU`), **Text rendering** modes (Windfoil default on Windows and Linux; CoreText antialiased default on macOS), and a **Cycle text rendering** command.
- Open or reveal files from inline diffs, quote selected text from Markdown previews, click anywhere on images or Mermaid diagrams to open the lightbox, and adjust Files-panel video playback speed (`0.25×–2×`). ([#71845](https://github.com/anomalyco/opencode/pull/71845), [#71808](https://github.com/anomalyco/opencode/pull/71808))
- Hover prompts for send time and **Copy** / **Fork** / **Undo**, follow "Forked from" links, spot unsent drafts in the sidebar, see what a session is waiting for, track running image and video jobs in the activity capsule, see results and errors first in Execute cards, and start Find at the first visible match (`⌘G` / `⌘⇧G`). ([#71514](https://github.com/anomalyco/opencode/pull/71514), [#71654](https://github.com/anomalyco/opencode/pull/71654))
- Add `/cd`, `/pair`, and `/feedback` slash commands, inline audio paste, Markdown in user messages, mark as read/unread, back/forward history buttons, drag-to-reorder favorite models, send-without-scrolling (`Ctrl+Enter` on macOS, `Alt+Shift+Enter` elsewhere), `--no-local-server`, and `--read-only`. ([#71601](https://github.com/anomalyco/opencode/pull/71601))
- Add **Smooth timeline** (on by default on hardware GPUs) and opt-in toggles under **Settings → Experimental**: **Styled menus** (on by default on macOS), **Snooze tabs**, **High-readability timeline**, **Timeline icon tiles**, **Find previews**, **Sources**, **Model favorites**, **Media in the timeline** (with `/media` and inline chat-video fullscreen when `session_asset` is also enabled), and project-less sessions (`no_project`). ([#71507](https://github.com/anomalyco/opencode/pull/71507), [#71430](https://github.com/anomalyco/opencode/pull/71430))
- Note on experimental desktop items: the experimental MCP Apps plugin is not yet ported to Rune and will return soon, and **New Code Mode timeline** now defaults to on (still toggleable under **Settings → Experimental**).

#### Bug fixes

- Isolate multi-server state (tabs, drafts, terminals, MCP servers, browser tabs, review diffs, and composer secrets) per server, fix `*.localhost` and dual-stack routing, and redact credentials from server labels. ([#71910](https://github.com/anomalyco/opencode/pull/71910))
- Disable desktop auto-updates on Nix installs and when `OPENCODE_DISABLE_AUTOUPDATE` is set, and add Nushell login-shell environment probing. ([#71700](https://github.com/anomalyco/opencode/pull/71700))
- Keep sessions with running background scripts or non-persistent shells marked as active instead of idle. ([#67536](https://github.com/anomalyco/opencode/pull/67536))
- Stop showing misleading reset times on free-tier limit messages. ([#70967](https://github.com/anomalyco/opencode/pull/70967))

### SDK

#### Improvements

- Add generated client methods for `experimental.generate.speech`, `experimental.generate.transcription`, `experimental.automation.update`, `experimental.session.asset`, and `experimental.location.scratch`, plus optional `files` and `skills` on `session.generate`. ([#70112](https://github.com/anomalyco/opencode/pull/70112), [#71141](https://github.com/anomalyco/opencode/pull/71141))
- Add `Api.make`, `await using` (`Symbol.asyncDispose`) on Promise clients, Effect `Duration.Input`, opt-in `async` tool calling, OpenAI `videoRead()`, and pooled WebSockets in `@opencode/ai`. ([#69747](https://github.com/anomalyco/opencode/pull/69747), [#69239](https://github.com/anomalyco/opencode/pull/69239))

#### Bug fixes

- Wait the full 11.5-second shutdown deadline before forcing a stop in `@opencode/client`, and add a troubleshooting link on unsupported-CPU crashes. ([#69720](https://github.com/anomalyco/opencode/pull/69720))
- Send 20-second keepalive frames on idle persistent terminal WebSockets so reverse proxies do not drop quiet terminals, resolve voice discovery in the request's workspace location, and return `409 Conflict` from experimental `DELETE /api/experimental/blob/:blobID` while a blob is still referenced by a session. ([#70302](https://github.com/anomalyco/opencode/pull/70302), [#67909](https://github.com/anomalyco/opencode/pull/67909))

### Extensions

#### Improvements

- Replace `@opencode/plugin/gui*` with Psychoscript authoring types under `@opencode/plugin/gui-experimental/*` and `plugin.toml` manifest support with GUI-only reloads; legacy GUI bundles log a warning while `server` and `tui` keep loading. ([#70590](https://github.com/anomalyco/opencode/pull/70590))
- Add the `experimental.step` session hook, expose `experimental.generate.transcription` to Promise plugins, and add optional `notice` support to OAuth authorization results. ([#70824](https://github.com/anomalyco/opencode/pull/70824), [#68726](https://github.com/anomalyco/opencode/pull/68726))
- Group the VS Code extension's commands under the `OpenCode` category in the Command Palette. ([#71396](https://github.com/anomalyco/opencode/pull/71396))

#### Bug fixes

- Translate `Session.NotFoundError` to the public error matching `isSessionNotFoundError` for Promise plugins, and forward `context.signal` to Promise tools. ([#70874](https://github.com/anomalyco/opencode/pull/70874))


## v2.5.1 — 2026-12-09

### Highlights

- **Faster desktop tab strip**: The titlebar tab strip no longer does work per tab for every other tab, so windows with many open tabs stay responsive. ([#69411](https://github.com/anomalyco/opencode/pull/69411))
- **Model picker follows other clients**: The composer's model and agent pickers update when another client changes the session's model or agent. ([#69482](https://github.com/anomalyco/opencode/pull/69482))

### Core

#### Improvements

- Report Claude Agent plan limits as quota errors with their reset time instead of retrying them. ([#69369](https://github.com/anomalyco/opencode/pull/69369))
- Keep MCP Apps `ui://` resources out of the model's resource list. ([#69443](https://github.com/anomalyco/opencode/pull/69443))

#### Bug fixes

- Finish OpenAI structured refusals as a content-filter result, so a refused step shows "Provider blocked the response" instead of ending as normal text. ([#69281](https://github.com/anomalyco/opencode/pull/69281))
- Record interrupted Code Mode sub-calls separately from errors, and repair top-level calls against Code Mode's input schema. ([#68000](https://github.com/anomalyco/opencode/pull/68000), [#69414](https://github.com/anomalyco/opencode/pull/69414))
- Retry the blob hash migration on the next start after a temporary file read error instead of dropping the file. ([#69195](https://github.com/anomalyco/opencode/pull/69195))
- Only send a string `provider` setting to OpenAI-compatible hosts. ([#69248](https://github.com/anomalyco/opencode/pull/69248))
- Fail cleanly on Windows when a `.cmd` or `.bat` command gets an argument with a line break (cross-spawn 7.1.2). ([#68515](https://github.com/anomalyco/opencode/pull/68515))

### TUI

#### Bug fixes

- Cut reverts at the reverted message's place, so queued and steered prompts after it stay correct. ([#68219](https://github.com/anomalyco/opencode/pull/68219))

### Desktop

#### Bug fixes

- Cut reverts at the reverted message's place, so queued and steered prompts after it stay correct. ([#68219](https://github.com/anomalyco/opencode/pull/68219))

## v2.5.0 — 2026-12-09

### Highlights

- **One connection per remote MCP server**: Remote MCP servers now share one connection across all your open directories instead of opening one per directory, which with many directories open added up to hundreds of connections. Set `pool: false` on a server to opt out. ([#68977](https://github.com/anomalyco/opencode/pull/68977))
- **Copilot Auto tiers**: Copilot Auto adds Efficiency, Balance and Intelligence variants, and models load for `COPILOT_GITHUB_TOKEN` connections. ([#63093](https://github.com/anomalyco/opencode/pull/63093), [#69152](https://github.com/anomalyco/opencode/pull/69152))
- **Home search across the server**: Desktop Home search finds sessions by title across the whole server, not only the recent ones. ([#68892](https://github.com/anomalyco/opencode/pull/68892), [#69099](https://github.com/anomalyco/opencode/pull/69099))

### Upgrade notes

- **`plugin.use` policy is stricter.** It now checks what npm actually installs, so a Git or URL plugin needs an allow rule for its exact source (`github:acme/plugin`, `git+https://…`): wildcards such as `allow acme-*` no longer match Git or URL sources, and under `deny *` they're blocked. Aliases are checked as the real package (`x@npm:pkg` as `pkg`), and a spec npm can't parse is blocked whenever any `plugin.use` deny exists. ([#69172](https://github.com/anomalyco/opencode/pull/69172))

### Core

#### Improvements

- Add Copilot Auto tier variants and stop advertising PDF input for Gemini on Copilot chat completions. ([#63093](https://github.com/anomalyco/opencode/pull/63093), [#69148](https://github.com/anomalyco/opencode/pull/69148))
- Pool remote MCP servers that use the 2026-07-28 protocol across directories with the same config. Set `pool: false` on a server to keep one connection per directory. ([#68977](https://github.com/anomalyco/opencode/pull/68977))
- Match non-ASCII words in Code Mode tool search, honor `redirect: "manual"` and `"error"` in Code Mode `fetch`, and shorten the `execute` description to fit under 2048 characters. ([#69020](https://github.com/anomalyco/opencode/pull/69020), [#69042](https://github.com/anomalyco/opencode/pull/69042), [#69169](https://github.com/anomalyco/opencode/pull/69169))

#### Bug fixes

- Load the Copilot model list for `COPILOT_GITHUB_TOKEN` connections. ([#69152](https://github.com/anomalyco/opencode/pull/69152))
- Resolve managed config from the machine instead of the launch environment: Windows `ProgramData` on the system drive, and the macOS account name from the OS. ([#69132](https://github.com/anomalyco/opencode/pull/69132), [#69173](https://github.com/anomalyco/opencode/pull/69173))
- Check `plugin.use` policy against what npm actually installs, including aliases, `..` paths and Git sources. ([#69172](https://github.com/anomalyco/opencode/pull/69172))
- Start forks and reverts from the instruction state at their boundary, so a revert keeps its prompt cache. ([#69000](https://github.com/anomalyco/opencode/pull/69000))
- Drop `temperature`, `top_p` and `top_k` for models that reject them, sign Bedrock requests with the provider's region, and send empty assistant content on Workers AI tool calls. ([#69016](https://github.com/anomalyco/opencode/pull/69016), [#69242](https://github.com/anomalyco/opencode/pull/69242), [#69017](https://github.com/anomalyco/opencode/pull/69017))
- Treat Copilot's `user_request_timeout` as a request that is too large, so compaction shrinks it instead of retrying. ([#69149](https://github.com/anomalyco/opencode/pull/69149))
- Report failed, cancelled and expired video jobs as clear failures, and read Google's `queued`, `idle`, `requires_action` and `budget_exceeded` video statuses. ([#69276](https://github.com/anomalyco/opencode/pull/69276), [#69300](https://github.com/anomalyco/opencode/pull/69300))

### TUI

#### Improvements

- In the media viewer, `←`/`→` move between items and `⇧` plus the arrows seek 5 seconds or pan a zoomed image. Other app keys stay off while the viewer is open. ([#69107](https://github.com/anomalyco/opencode/pull/69107), [#69212](https://github.com/anomalyco/opencode/pull/69212))
- Show where `artifact_publish` publishes in its permission prompt. ([#69153](https://github.com/anomalyco/opencode/pull/69153))

#### Bug fixes

- Save pasted images in prompt history to disk instead of inline. ([#69123](https://github.com/anomalyco/opencode/pull/69123), [#69213](https://github.com/anomalyco/opencode/pull/69213))

### Desktop

#### Improvements

- Search sessions by title across the whole server from Home. ([#68892](https://github.com/anomalyco/opencode/pull/68892), [#69099](https://github.com/anomalyco/opencode/pull/69099))
- Close a project from Settings → Workspaces. Closing a project there or from Home also closes its tabs. ([#69108](https://github.com/anomalyco/opencode/pull/69108), [#69113](https://github.com/anomalyco/opencode/pull/69113))

#### Bug fixes

- Keep Home search from clearing while server results load. ([#69099](https://github.com/anomalyco/opencode/pull/69099))
- Show the touch composer's action bar only while writing, with Stop always reachable. ([#69175](https://github.com/anomalyco/opencode/pull/69175))
- Leave Settings for another open tab or Home when the tab you came from was closed. ([#69108](https://github.com/anomalyco/opencode/pull/69108))

### SDK

#### Improvements

- Paired sessions stay signed in until the server password changes. ([#69039](https://github.com/anomalyco/opencode/pull/69039))
- Add the experimental `experimental.mcp.app.resource` and `experimental.mcp.app.call` endpoints, off unless `mcp_apps` is on. ([#68890](https://github.com/anomalyco/opencode/pull/68890))

### Extensions

#### Bug fixes

- Make artifact provider retries safer: Vercel no longer decrypts env values to resume, and Cloudflare rejects bindings that map to the same resource name. ([#69154](https://github.com/anomalyco/opencode/pull/69154))

## v2.4.6 — 2026-12-08

### Highlights

- **Audio and video file reading**: Read supported audio and video files directly with the `read` tool on Gemini native APIs (`generate-content` and `interactions`), with dedicated rolling media budgets and compaction size estimates. ([#68384](https://github.com/anomalyco/opencode/pull/68384), [#68388](https://github.com/anomalyco/opencode/pull/68388))
- **Automatic media and payload recovery**: Sessions recover automatically when a provider rejects too many attachments or an oversized request body by trimming older inline media before falling back to compaction, and password-protected PDFs are caught before send. ([#68824](https://github.com/anomalyco/opencode/pull/68824), [#68911](https://github.com/anomalyco/opencode/pull/68911))
- **Inline attachment mentions in Desktop**: Pasting an image in the composer inserts an `@filename` pill at the cursor, typing `@` lists current attachments with thumbnails, and `Alt+Click` on an attachment inserts a mention. ([#68157](https://github.com/anomalyco/opencode/pull/68157))
- **Managed policy to disable remote access**: Enterprise admins can deny `experimental.server.pair` (`*`) to block pairing links, paired sessions, non-loopback requests, and remote tunnel startup while keeping local access working. ([#68919](https://github.com/anomalyco/opencode/pull/68919))

### Core

#### Improvements

- Detect and read 15 supported audio and video formats inline on Gemini native routes (`generate-content` and `interactions`), with rolling budgets (60 MiB / 4 clips down to 30 MiB / 2 clips) and size-based compaction token estimates. ([#68384](https://github.com/anomalyco/opencode/pull/68384), [#68388](https://github.com/anomalyco/opencode/pull/68388), [#68645](https://github.com/anomalyco/opencode/pull/68645))
- Add `experimental.server.pair` managed policy action to turn off server pairing, paired sessions, non-loopback HTTP requests, and remote tunnel startup. ([#68919](https://github.com/anomalyco/opencode/pull/68919))
- Add the `classify` Code Mode tool when decision models are available, add `"decision"` to `opencode.models`, and enable `opencode.session.interrupt` without `full_codemode`. ([#68644](https://github.com/anomalyco/opencode/pull/68644), [#68976](https://github.com/anomalyco/opencode/pull/68976))
- Upgrade the Code Mode JavaScript engine (`psychoscript`) from `0.11.0` to `0.15.0` and prepend a notice when `agent()` leaves a session's Code Mode guide. ([#68975](https://github.com/anomalyco/opencode/pull/68975), [#68959](https://github.com/anomalyco/opencode/pull/68959), [#68998](https://github.com/anomalyco/opencode/pull/68998))
- Allow subagent prompt automations to set a target `model` (`providerID/modelID[#variant]`) and report live `running` status for active shell and code automation runs. ([#68503](https://github.com/anomalyco/opencode/pull/68503), [#68521](https://github.com/anomalyco/opencode/pull/68521))
- Infer `http://` for loopback and `https://` for remote bare `--server` hosts, rejecting non-`http(s)` schemes at parse time. ([#68410](https://github.com/anomalyco/opencode/pull/68410))
- Forward session goal changes to ACP clients via `session_info_update` metadata (`opencode/goal`). ([#68394](https://github.com/anomalyco/opencode/pull/68394))
- Support `NPM_CONFIG_REGISTRY` and `npm_config_registry` with connect timeouts in the install script. ([#68993](https://github.com/anomalyco/opencode/pull/68993))
- Sign bundled Windows `rg.exe` and `opencode-pty.exe` helpers during release builds and bump `@opentunnel/client` to `0.6.2`. ([#68760](https://github.com/anomalyco/opencode/pull/68760), [#68853](https://github.com/anomalyco/opencode/pull/68853))
- Bundle `models.dev` catalogs (`anthropic`, `openai`, `opencode`) in `@opencode/ai`, cache version-fenced compiled gzipped snapshots in KV, and refresh the bundled catalog snapshot. ([#68242](https://github.com/anomalyco/opencode/pull/68242), [#68631](https://github.com/anomalyco/opencode/pull/68631), [#68583](https://github.com/anomalyco/opencode/pull/68583))
- Read `GEMINI_API_KEY` and `GOOGLE_API_KEY` fallbacks for the Google provider in `@opencode/ai`. ([#68544](https://github.com/anomalyco/opencode/pull/68544))
- Extend `@mention` attachment labeling and deduplication to PDF, audio, and video prompt attachments. ([#68157](https://github.com/anomalyco/opencode/pull/68157))
- Speed up startup and hot paths across session search, message projection, MCP lazy-loading, `edit`, `html-markdown`, streaming video uploads, and push notifications. ([#68629](https://github.com/anomalyco/opencode/pull/68629), [#68632](https://github.com/anomalyco/opencode/pull/68632), [#68633](https://github.com/anomalyco/opencode/pull/68633), [#68637](https://github.com/anomalyco/opencode/pull/68637), [#68810](https://github.com/anomalyco/opencode/pull/68810))
- Clarify parallel tool-call independence and multi-step Code Mode scripting in system prompts. ([#68947](https://github.com/anomalyco/opencode/pull/68947), [#68950](https://github.com/anomalyco/opencode/pull/68950))
- Remove the experimental `model_speeds` flag, `/speed` and `/fast` commands, and speed selector. ([#68766](https://github.com/anomalyco/opencode/pull/68766))

#### Bug fixes

- Recover sessions automatically from provider media-count (`media-limit`) and payload-too-large rejections by learning route or session bounds with cache-preserving headroom and falling back to compaction when no media remains. ([#68824](https://github.com/anomalyco/opencode/pull/68824))
- Replace password-protected PDFs with an error notice before sending them to providers so stored files do not fail subsequent turns, ignoring non-array `/ID` entries after the trailer. ([#68911](https://github.com/anomalyco/opencode/pull/68911), [#69022](https://github.com/anomalyco/opencode/pull/69022))
- Sniff image magic bytes and validate inline base64 on tool outputs and outbound model requests to repair mislabeled image MIME types and reject empty, malformed, or non-image payloads. ([#69008](https://github.com/anomalyco/opencode/pull/69008))
- Classify OpenCode Go 403 subscription refusals (paused, lapsed, ended) as `provider.go-access` instead of credential errors so ACP editors stop asking users to log in again and prompts are restored to the composer. ([#68522](https://github.com/anomalyco/opencode/pull/68522))
- Replay OpenAI Responses `function_call` and `custom_tool_call` items with `status: "completed"` and preserve continuation chains when `max_output_tokens` changes value. ([#68992](https://github.com/anomalyco/opencode/pull/68992), [#68610](https://github.com/anomalyco/opencode/pull/68610))
- Keep enabled `@ai-sdk/*` providers' own environment and settings instead of forcing keyless mode when no stored credential exists. ([#68585](https://github.com/anomalyco/opencode/pull/68585))
- Arm workspace `keepWarm` alarms reliably, retry failed idle-scheduling callbacks, fence `saveBinding` by generation, and send EOF on remote stdin stream errors. ([#68809](https://github.com/anomalyco/opencode/pull/68809), [#68812](https://github.com/anomalyco/opencode/pull/68812))
- Strip MIME parameters from MCP file results and classify stored media by bare MIME type. ([#68361](https://github.com/anomalyco/opencode/pull/68361), [#68390](https://github.com/anomalyco/opencode/pull/68390))
- Connect to Dropbox MCP without the `?codemode` query parameter to avoid 429 rate limits. ([#68582](https://github.com/anomalyco/opencode/pull/68582))
- Start a fresh session drain when a resume arrives while the previous execution is finishing cleanup. ([#68568](https://github.com/anomalyco/opencode/pull/68568))
- Stamp compaction-hook native windows with the session's model instead of the compaction agent's model. ([#68836](https://github.com/anomalyco/opencode/pull/68836))
- Strip `OSC7577_TOKEN` from child process environments at CLI startup. ([#68676](https://github.com/anomalyco/opencode/pull/68676))
- Re-check video generation job status inside polling ticks and record cancellation before stopping active pollers. ([#68762](https://github.com/anomalyco/opencode/pull/68762))
- Return a clear error when a code automation's return value exceeds the output byte limit. ([#68973](https://github.com/anomalyco/opencode/pull/68973))
- Emit newly shown existing tools in Code Mode catalog updates. ([#68677](https://github.com/anomalyco/opencode/pull/68677))
- Isolate `edit` return diffs from permission-hook metadata mutations and tolerate omitted metadata fields in Firecrawl and Parallel websearch responses. ([#68633](https://github.com/anomalyco/opencode/pull/68633), [#68638](https://github.com/anomalyco/opencode/pull/68638))
- Retry Windows lock directory creation on transient `EPERM` during directory deletion, and harden local staged writes and `spawnToFile` redirection. ([#68770](https://github.com/anomalyco/opencode/pull/68770), [#68363](https://github.com/anomalyco/opencode/pull/68363))
- Send an empty `description` for decision choice options that omit one, and tighten audio/video magic-byte checks to avoid UTF-16LE BOM false positives. ([#68743](https://github.com/anomalyco/opencode/pull/68743), [#68384](https://github.com/anomalyco/opencode/pull/68384))

### TUI

#### Improvements

- Show OpenCode Go 5-hour, weekly, and monthly allowance windows in `/usage`. ([#68413](https://github.com/anomalyco/opencode/pull/68413))
- List each slash command once in autocomplete while still matching and showing aliases when searched. ([#68880](https://github.com/anomalyco/opencode/pull/68880))
- Add `prompt.hints` setting (`Input -> Shortcut hints`) to hide shortcut hints below the prompt. ([#68395](https://github.com/anomalyco/opencode/pull/68395))

#### Bug fixes

- Unmount off-screen transcript rows on terminal resize when scrolled away from the bottom to keep resizing fast. ([#68416](https://github.com/anomalyco/opencode/pull/68416))
- Serialize and atomically write prompt history and stash files. ([#63056](https://github.com/anomalyco/opencode/pull/63056))

### Desktop

#### Improvements

- Support `@`-mentioning attached prompt images and files, auto-inserting mentions on image paste and on `Alt+Click` of attachment tiles. ([#68157](https://github.com/anomalyco/opencode/pull/68157))
- Replace the empty side-panel New tab view with a flat launcher stack and contextual `+` dropdown menu, moving Browser into the launcher menu (and removing the recently closed side tabs view). ([#68593](https://github.com/anomalyco/opencode/pull/68593))
- Show OpenCode Go usage on the connected provider row in Settings and add the `/usage` slash command. ([#68413](https://github.com/anomalyco/opencode/pull/68413))
- Display subagent provider logos with model and effort tooltips in the session activity pill, and prevent tooltips from flashing while scrolling under a stationary pointer. ([#68460](https://github.com/anomalyco/opencode/pull/68460))
- Step through an agent reply's images with the left and right arrow keys in image preview. ([#68452](https://github.com/anomalyco/opencode/pull/68452))
- Show live running status and poll every second after clicking "Run now" on a shell or code automation. ([#68521](https://github.com/anomalyco/opencode/pull/68521))
- Pop Settings into a separate window with `mod+shift+,` instead of the header icon button. ([#67970](https://github.com/anomalyco/opencode/pull/67970))
- Allow clicking the question dock header to fold or unfold it, with animated height transitions when switching questions. ([#68559](https://github.com/anomalyco/opencode/pull/68559))

#### Bug fixes

- Cache custom theme background colors in `localStorage` so startup avoids flashing the default background. ([#68561](https://github.com/anomalyco/opencode/pull/68561))
- Preserve `#`, `?`, `%XX`, and `\` in remote machine file paths and clean up stream ticket expiry timers on disposal. ([#68381](https://github.com/anomalyco/opencode/pull/68381))

### SDK

#### Improvements

- Add `@opencode/sdk/environment` and `@opencode/sdk/environment/effect` subpaths for custom `WorkspaceProvider`, `EnvironmentDriver`, and `WorkerTransport` integrations, and promote `Environment`, `Workspace`, and `Tool.RegistrationError` into `@opencode/schema`. ([#68443](https://github.com/anomalyco/opencode/pull/68443), [#68435](https://github.com/anomalyco/opencode/pull/68435))
- Add `reconnectDelay` option to `createClientConnection` in `@opencode/client/solid`. ([#68428](https://github.com/anomalyco/opencode/pull/68428))

#### Bug fixes

- Filter RPC event subscriptions by event type upstream inside the shared event hub so unrelated events do not fill subscriber queues. ([#68027](https://github.com/anomalyco/opencode/pull/68027))
- Cancel late-resolving response bodies when an embedded `OwnedFetch` request aborts early, and raise the minimum PTY handoff request timeout to 3 seconds. ([#68813](https://github.com/anomalyco/opencode/pull/68813), [#68168](https://github.com/anomalyco/opencode/pull/68168))

### Extensions

#### Bug fixes

- Preserve rejected Promise errors from plugin OAuth `authorize` and `refresh` handlers instead of converting them into defects. ([#68827](https://github.com/anomalyco/opencode/pull/68827))
- Keep `providerMetadata` compatibility alongside `native` on plugin session hook messages. ([#68531](https://github.com/anomalyco/opencode/pull/68531))


## v2.4.5 — 2026-12-04

### Highlights

- **MCP Servers Survive Dropped Connections**: When an MCP server drops, its tools stay available and reconnect on the next call, and new sessions start with each server's saved tool list instead of waiting for it to connect. ([#67926](https://github.com/anomalyco/opencode/pull/67926), [#67899](https://github.com/anomalyco/opencode/pull/67899))
- **New Question UI in Desktop**: Answer an agent's questions with a click, a number key or by typing your own answer, with Markdown in the question and answers checked before they're sent. Turn it off in Settings > Experimental. ([#68047](https://github.com/anomalyco/opencode/pull/68047))
- **Run an Automation Now**: Click Run now next to Pause on an active timer automation in Desktop to run it right away. It counts as a normal run, and its schedule doesn't move. ([#68034](https://github.com/anomalyco/opencode/pull/68034))

### Core

#### Improvements

- MCP servers stay usable through dropped connections: tools stay listed, the next call reconnects, failed first starts retry, and saved tool listings let new sessions start without waiting for slow servers. A server that's gone (a missing command, or a URL that answers 404 or 410) is dropped instead of retried. The `mcp_resilience` flag was removed. ([#67926](https://github.com/anomalyco/opencode/pull/67926), [#67899](https://github.com/anomalyco/opencode/pull/67899), [#67913](https://github.com/anomalyco/opencode/pull/67913), [#67896](https://github.com/anomalyco/opencode/pull/67896), [#68357](https://github.com/anomalyco/opencode/pull/68357))
- With no default model configured, `opencode run` without `-m`, ACP and API clients that don't name a model now use the model of your most recent session, and a session keeps the model it last ran on. ([#68099](https://github.com/anomalyco/opencode/pull/68099))
- Bundled ripgrep 16.0.0 with releases and put it on the shell tool's `PATH`. ([#66856](https://github.com/anomalyco/opencode/pull/66856))
- Anthropic-compatible endpoints that stream thinking without a signature (GLM, DeepSeek and others) keep their thinking across turns. If an endpoint rejects it, OpenCode retries once without it, and the new `compatibility.requireSignature` setting forces either behavior. ([#68182](https://github.com/anomalyco/opencode/pull/68182), [#68062](https://github.com/anomalyco/opencode/pull/68062))
- The Code Mode catalog now lists namespaces and pinned tools, and the model finds other tools with `search`. ([#68086](https://github.com/anomalyco/opencode/pull/68086))

#### Bug fixes

- Fixed several MCP reconnect and sign-in problems: "no valid session ID" replies, a 401 after a token refresh, a rejected early refresh signing you out, sign-ins from another process, stdio servers hanging on close, tool calls resent after a reconnect, and lost replies waiting for the deadline. ([#67897](https://github.com/anomalyco/opencode/pull/67897), [#67895](https://github.com/anomalyco/opencode/pull/67895), [#67997](https://github.com/anomalyco/opencode/pull/67997), [#67900](https://github.com/anomalyco/opencode/pull/67900), [#67902](https://github.com/anomalyco/opencode/pull/67902), [#67901](https://github.com/anomalyco/opencode/pull/67901), [#67991](https://github.com/anomalyco/opencode/pull/67991), [#68053](https://github.com/anomalyco/opencode/pull/68053), [#68068](https://github.com/anomalyco/opencode/pull/68068))
- Declining a permission ends the turn cleanly, a failed tool call stops its parallel siblings, and interrupted or broken provider streams no longer leave steps open. ([#68079](https://github.com/anomalyco/opencode/pull/68079), [#68077](https://github.com/anomalyco/opencode/pull/68077), [#68075](https://github.com/anomalyco/opencode/pull/68075), [#68113](https://github.com/anomalyco/opencode/pull/68113))
- Queued prompts stay queued when a restart resumes a turn, moving an idle session no longer wakes it, and deleting or moving a session cancels its pending forms and permission requests. ([#67880](https://github.com/anomalyco/opencode/pull/67880), [#68090](https://github.com/anomalyco/opencode/pull/68090), [#68080](https://github.com/anomalyco/opencode/pull/68080))
- A session's summary is rebuilt after a revert, a manual rename survives title regeneration, and sessions loaded mid-stream show the text streamed so far. ([#68100](https://github.com/anomalyco/opencode/pull/68100), [#68122](https://github.com/anomalyco/opencode/pull/68122), [#68097](https://github.com/anomalyco/opencode/pull/68097))
- The shell tool honors `cwd` as `workdir`, and the patch tool keeps a trailing blank line. ([#68184](https://github.com/anomalyco/opencode/pull/68184), [#68106](https://github.com/anomalyco/opencode/pull/68106))
- Worktree refresh and removal work when the project checkout is gone, and a worktree whose start command fails is rolled back. ([#67891](https://github.com/anomalyco/opencode/pull/67891), [#68108](https://github.com/anomalyco/opencode/pull/68108))
- OpenAI-compatible providers without a `baseURL` report a configuration error for image, embedding and decision models instead of sending your key to another host. ([#68174](https://github.com/anomalyco/opencode/pull/68174))
- The automation scheduler survives storage failures. ([#68145](https://github.com/anomalyco/opencode/pull/68145))
- A `.opencode` folder inside the global config directory (`~/.config/opencode/.opencode`) now loads. ([#68342](https://github.com/anomalyco/opencode/pull/68342))
- Code Mode `// @input:` blocks accept loose spacing and unquoted or double-quoted tags instead of running their text as code. ([#68369](https://github.com/anomalyco/opencode/pull/68369))
- SAP AI Core accepts both of its package names. Thanks @jerome-benoit. ([#67848](https://github.com/anomalyco/opencode/pull/67848))

### TUI

#### Improvements

- `opencode` and `opencode mini` accept `-p` as a short form of `--prompt`. ([#68021](https://github.com/anomalyco/opencode/pull/68021))
- `opencode api` streams responses as they arrive and stops cleanly when piped to `head`. ([#67856](https://github.com/anomalyco/opencode/pull/67856))
- Mermaid diagrams fit the width of the markdown they're in. ([#68268](https://github.com/anomalyco/opencode/pull/68268))
- Markdown math renders in replies: `$…$` and `\(…\)` inline, `$$…$$` and `\[…\]` as display math. Plugins can supply the inline renderer with `context.markdown.registerInlineMathRenderer`. ([#68341](https://github.com/anomalyco/opencode/pull/68341))

#### Bug fixes

- `@file#7` attaches only line 7. Use `@file#7-` for line 7 to the end of the file. ([#68332](https://github.com/anomalyco/opencode/pull/68332))
- Redo removes the prompt text undo restored, a single Esc no longer arms the next run to interrupt, and Windows paths pasted in WSL attach the file. ([#68098](https://github.com/anomalyco/opencode/pull/68098), [#68085](https://github.com/anomalyco/opencode/pull/68085), [#68005](https://github.com/anomalyco/opencode/pull/68005))
- `opencode serve --port` rejects out-of-range ports with a clear error. ([#67711](https://github.com/anomalyco/opencode/pull/67711))

### Desktop

#### Improvements

- The New question UI is now on by default: answer with a click, a number key or by typing, with Markdown questions and answers checked before sending. Thanks @Pablo-aps. ([#68047](https://github.com/anomalyco/opencode/pull/68047), [#67999](https://github.com/anomalyco/opencode/pull/67999), [#67989](https://github.com/anomalyco/opencode/pull/67989), [#68026](https://github.com/anomalyco/opencode/pull/68026))
- The model picker and provider settings show each OpenCode workspace provider under the name Console sends, in a flat list. ([#68180](https://github.com/anomalyco/opencode/pull/68180))
- Run an automation now from the automations list, edit the pairing address when pairing a device, and see when a response was sent by hovering its duration. ([#68034](https://github.com/anomalyco/opencode/pull/68034), [#67733](https://github.com/anomalyco/opencode/pull/67733), [#67995](https://github.com/anomalyco/opencode/pull/67995))
- Added a setting to turn off automatic update checks, and turned on smooth scrolling by default on Linux. ([#68277](https://github.com/anomalyco/opencode/pull/68277), [#68148](https://github.com/anomalyco/opencode/pull/68148))
- Screen readers can use composer suggestions. ([#67958](https://github.com/anomalyco/opencode/pull/67958))
- Corrected Korean translations and unified their terms. Thanks @hyungraekim-bagelcode. ([#67274](https://github.com/anomalyco/opencode/pull/67274))

#### Bug fixes

- Signing in to OpenCode no longer waits 10 seconds or says models are still loading. ([#68180](https://github.com/anomalyco/opencode/pull/68180), [#68183](https://github.com/anomalyco/opencode/pull/68183))
- On Windows, a staged update is no longer unpacked on every start, and delta updates download correctly. ([#68288](https://github.com/anomalyco/opencode/pull/68288), [#68276](https://github.com/anomalyco/opencode/pull/68276))
- Long permission lists scroll, and a new permission request no longer replaces the one on screen. ([#68043](https://github.com/anomalyco/opencode/pull/68043), [#68250](https://github.com/anomalyco/opencode/pull/68250), [#68139](https://github.com/anomalyco/opencode/pull/68139))
- Rich text copied from Office apps pastes as text, the vertical tabs sidebar remembers its width, and the Inbox no longer loads archived sessions. ([#68197](https://github.com/anomalyco/opencode/pull/68197), [#68275](https://github.com/anomalyco/opencode/pull/68275), [#68171](https://github.com/anomalyco/opencode/pull/68171))
- Catalog reads retry after a timeout, a session whose creation failed is cleaned up, and cron descriptions stay correct for partial-hour minute lists. ([#68102](https://github.com/anomalyco/opencode/pull/68102), [#68093](https://github.com/anomalyco/opencode/pull/68093), [#68052](https://github.com/anomalyco/opencode/pull/68052))

### SDK

#### Improvements

- Server plugins can list, create, read, answer and cancel session forms through `session.form`. ([#67863](https://github.com/anomalyco/opencode/pull/67863))
- Experimental: run a timer automation now with `client.experimental.automation.run`, and filter the blob list by mime type with `mime`. ([#68034](https://github.com/anomalyco/opencode/pull/68034), [#68315](https://github.com/anomalyco/opencode/pull/68315))
- Experimental push callbacks accept any https relay. The SDK's `experimental.push.relays` option and `OPENCODE_EXPERIMENTAL_PUSH_RELAYS` were removed. ([#68153](https://github.com/anomalyco/opencode/pull/68153))

#### Bug fixes

- A duplicate permission request ID returns 409 Conflict instead of 500, and importing a session with existing message IDs returns 409. ([#68073](https://github.com/anomalyco/opencode/pull/68073), [#68074](https://github.com/anomalyco/opencode/pull/68074))
- The client reports server startup failures even when a child process keeps stderr open. ([#68281](https://github.com/anomalyco/opencode/pull/68281))

## v2.4.4 — 2026-12-02

### Highlights

- **Custom Model Responses in HTTP Hooks**: Plugins using the `session.http.request` hook can now set `event.response` to answer model HTTP requests directly, making custom gateways, mocks, and request interception straightforward. ([#67635](https://github.com/anomalyco/opencode/pull/67635))
- **Pop-Out Settings and Swatch Theme Picker**: Pop Settings into its own window with live cross-window sync, and browse themes in a searchable popover with 5-color swatches and live preview. ([#67759](https://github.com/anomalyco/opencode/pull/67759), [#67752](https://github.com/anomalyco/opencode/pull/67752))
- **Jump to Sessions by ID and Deep Links**: Paste a session ID into the Command Palette in Desktop or TUI to jump straight to any session across servers, or open sessions directly via `opencode://session/<id>` deep links. ([#67779](https://github.com/anomalyco/opencode/pull/67779), [#64180](https://github.com/anomalyco/opencode/pull/64180))
### Core

#### Improvements

- Enabled each model's recommended API from `models.dev` by default and removed the `recommended_api` flag. ([#67250](https://github.com/anomalyco/opencode/pull/67250))
- Added `experimental.tool.auto` and `experimental.permission.save` managed policy actions, with required prompts for unparseable shell commands when shell deny policies are active. ([#67687](https://github.com/anomalyco/opencode/pull/67687), [#67867](https://github.com/anomalyco/opencode/pull/67867))
- Kept both the start and end of long shell output when truncating, renamed the shell result field `outputPath` to `fullOutputPath`, and stopped deleting saved shell output when old commands are evicted. ([#67159](https://github.com/anomalyco/opencode/pull/67159), [#67421](https://github.com/anomalyco/opencode/pull/67421), [#67666](https://github.com/anomalyco/opencode/pull/67666))
- Filtered OpenRouter models using account preferences and loaded Sign in with ChatGPT models and speeds from the account's model list. ([#67375](https://github.com/anomalyco/opencode/pull/67375), [#67469](https://github.com/anomalyco/opencode/pull/67469))
- Increased the default header timeout for Gemini and DeepSeek models to 10 minutes, and added OAuth token revocation when removing GitLab, xAI, and DigitalOcean sign-ins. ([#67243](https://github.com/anomalyco/opencode/pull/67243), [#67406](https://github.com/anomalyco/opencode/pull/67406))
- Allowed `session.http.request` plugin hooks to answer model HTTP requests directly by setting `event.response`. Thanks @nv-nedelman-1. ([#67635](https://github.com/anomalyco/opencode/pull/67635))
- Allowed versioned MCP skills to run without asking by default and included attached MCP clients in MCP instructions. ([#67384](https://github.com/anomalyco/opencode/pull/67384), [#67382](https://github.com/anomalyco/opencode/pull/67382))
- Added `opencode machine update` for remote worker updates and tightened workspace sandbox confinement and per-OS path case-sensitivity. ([#67315](https://github.com/anomalyco/opencode/pull/67315), [#67202](https://github.com/anomalyco/opencode/pull/67202), [#67211](https://github.com/anomalyco/opencode/pull/67211), [#67632](https://github.com/anomalyco/opencode/pull/67632))
- Updated bundled `ripgrep` to 15.2.0 and added SHA-256 content deduplication to the experimental Blob API. ([#67392](https://github.com/anomalyco/opencode/pull/67392), [#67016](https://github.com/anomalyco/opencode/pull/67016), [#67662](https://github.com/anomalyco/opencode/pull/67662))
- Added experimental `mcp_resilience` and Code Mode durability and multi-turn worker improvements behind feature flags. ([#62756](https://github.com/anomalyco/opencode/pull/62756), [#67628](https://github.com/anomalyco/opencode/pull/67628), [#67411](https://github.com/anomalyco/opencode/pull/67411))

#### Bug fixes

- Kept assistant message token counts accurate to context size across Anthropic fallback and compaction turns while preserving billed cost accuracy. ([#67833](https://github.com/anomalyco/opencode/pull/67833), [#67758](https://github.com/anomalyco/opencode/pull/67758))
- Retried in-flight MCP tool calls aborted when a concurrent request triggers a session-expiry reconnect. ([#67852](https://github.com/anomalyco/opencode/pull/67852))
- Let retry hooks handle `content-filter` finishes and classified `sensitive_words_detected` responses as content-policy errors. Thanks @gsimone. ([#67757](https://github.com/anomalyco/opencode/pull/67757), [#67585](https://github.com/anomalyco/opencode/pull/67585))
- Displayed Claude usage limit reset times in local time. ([#67876](https://github.com/anomalyco/opencode/pull/67876))
- Serialized whole-file writes with concurrent edits, preserved permission denial reasons through tool error wrappers, and normalized tool errors replaced by `execute.after` hooks. ([#67091](https://github.com/anomalyco/opencode/pull/67091), [#67098](https://github.com/anomalyco/opencode/pull/67098), [#67223](https://github.com/anomalyco/opencode/pull/67223))
- Stopped auto-unarchiving archived sessions when sending prompts, commands, skills, or shell calls, and recovered parent wakes after subagent reports. ([#67365](https://github.com/anomalyco/opencode/pull/67365), [#63416](https://github.com/anomalyco/opencode/pull/63416))
- Fixed loopback URL detection for `localhost.`, unbracketed `::1`, and non-IPv4 `127.*` hostnames, canceled piped stdin waits on abort in `opencode run`, and allowed `blob:` media in the Web UI CSP. Thanks @AdemGhalleb and @richard-fairthorne. ([#67420](https://github.com/anomalyco/opencode/pull/67420), [#65910](https://github.com/anomalyco/opencode/pull/65910), [#64303](https://github.com/anomalyco/opencode/pull/64303))

### TUI

#### Improvements

- Added session navigation by ID in the Command Palette and Session List. Thanks @gsimone. ([#67779](https://github.com/anomalyco/opencode/pull/67779))
- Respected `metadata.required` approval policies in `autoaccept` mode and `opencode run --auto`. ([#67687](https://github.com/anomalyco/opencode/pull/67687), [#67867](https://github.com/anomalyco/opencode/pull/67867))

#### Bug fixes

- Reloaded textarea keybindings live when config changes without restarting TUI. Thanks @OpeOginni. ([#66127](https://github.com/anomalyco/opencode/pull/66127))

### Desktop

#### Improvements

- Added usage badges in the composer model trigger, a dedicated Free section in the model picker, an OpenCode account switcher, a Go usage meter, and a sign-in-first OpenCode connect flow. ([#66845](https://github.com/anomalyco/opencode/pull/66845), [#66847](https://github.com/anomalyco/opencode/pull/66847), [#66848](https://github.com/anomalyco/opencode/pull/66848), [#66849](https://github.com/anomalyco/opencode/pull/66849), [#66850](https://github.com/anomalyco/opencode/pull/66850))
- Added paintable drag-to-toggle for model visibility, bulk Enable all / Disable all menus on direct providers, and configurable title generation models in Settings. Thanks @gsimone. ([#67754](https://github.com/anomalyco/opencode/pull/67754), [#67756](https://github.com/anomalyco/opencode/pull/67756), [#67747](https://github.com/anomalyco/opencode/pull/67747))
- Added pop-out Settings windows with cross-window sync, a redesigned theme picker with color swatches and live preview, and the ability to hide any server across tabs, inbox, and notifications. ([#67759](https://github.com/anomalyco/opencode/pull/67759), [#67752](https://github.com/anomalyco/opencode/pull/67752), [#67520](https://github.com/anomalyco/opencode/pull/67520))
- Added unified cross-server Command Palette search with instant session-ID lookup, `opencode://session/<id>` deep links, a Regenerate title action, a "Full session" option at the top of `/fork`, and Close on pinned tab context menus. ([#67779](https://github.com/anomalyco/opencode/pull/67779), [#64180](https://github.com/anomalyco/opencode/pull/64180), [#67608](https://github.com/anomalyco/opencode/pull/67608), [#67748](https://github.com/anomalyco/opencode/pull/67748), [#67731](https://github.com/anomalyco/opencode/pull/67731), [#67499](https://github.com/anomalyco/opencode/pull/67499))
- Redesigned the Automations tab inspector, added session links and GitHub PR status to Browser New Tab, showed relative folder paths in the file viewer toolbar, and updated OpenMono to 1.001. ([#67373](https://github.com/anomalyco/opencode/pull/67373), [#67580](https://github.com/anomalyco/opencode/pull/67580), [#67800](https://github.com/anomalyco/opencode/pull/67800), [#66907](https://github.com/anomalyco/opencode/pull/66907))

#### Bug fixes

- Disabled the touch composer on Desktop, ignored accidental Stop clicks within 400ms of Send, fell back to physical keys on non-Latin keyboard layouts, and kept floating surfaces clickable over desktop drag regions. ([#67612](https://github.com/anomalyco/opencode/pull/67612), [#67542](https://github.com/anomalyco/opencode/pull/67542), [#66179](https://github.com/anomalyco/opencode/pull/66179), [#67285](https://github.com/anomalyco/opencode/pull/67285))
- Filtered hidden models out of Recent and Favorites, synced external archive events in Inbox, tracked inbox session cutoffs per server, and removed the 5-minute client timeout on `/btw`. ([#67756](https://github.com/anomalyco/opencode/pull/67756), [#67546](https://github.com/anomalyco/opencode/pull/67546), [#67442](https://github.com/anomalyco/opencode/pull/67442), [#67674](https://github.com/anomalyco/opencode/pull/67674))
- Showed quote and note previews in the prompt queue, hid Allow always when a permission request cannot be saved, and fixed SSR rendering for selects and menus. ([#67544](https://github.com/anomalyco/opencode/pull/67544), [#67687](https://github.com/anomalyco/opencode/pull/67687), [#67330](https://github.com/anomalyco/opencode/pull/67330))

### Extensions

#### Bug fixes

- Fixed VS Code line selection ranges so selections ending at column 0 of the next line do not include that trailing line. ([#67527](https://github.com/anomalyco/opencode/pull/67527))

## v2.4.3 — 2026-11-29

### Highlights

- **Automations in Desktop**: Open **Automations** from the sidebar or Home to view scheduled and event-driven automations across your servers, see which session each one wakes, and pause, resume, or delete them. ([#66393](https://github.com/anomalyco/opencode/pull/66393), [#66899](https://github.com/anomalyco/opencode/pull/66899))
- **11 New Themes and Contrast Calibration**: Desktop adds Modus, Alabaster, VS Code, Cyberdream, Poimandres, Oxocarbon, Sakura, Espresso, Witch Hazel, E-Ink, and Dune, and calibrates all 35 existing non-default themes for WCAG 2.2 contrast. ([#66521](https://github.com/anomalyco/opencode/pull/66521), [#66528](https://github.com/anomalyco/opencode/pull/66528), [#66531](https://github.com/anomalyco/opencode/pull/66531))
- **OpenMono Default Font**: Code blocks and the built-in terminal in Desktop now use OpenMono with bundled Nerd Font icons by default. Existing custom font settings stay unchanged. ([#64797](https://github.com/anomalyco/opencode/pull/64797))

### Core

#### Improvements

- Voice, embedding, and transcription models are now read from model config and Console settings instead of assuming hosted voice is always enabled. ([#66627](https://github.com/anomalyco/opencode/pull/66627))
- Markdown agent files (`.opencode/agents/**/*.md` and `~/.config/opencode/agents/**/*.md`) now support an optional `name` frontmatter field to set the agent ID. ([#67051](https://github.com/anomalyco/opencode/pull/67051))
- Request bodies sent to OpenCode endpoints are now gzip-compressed. ([#67053](https://github.com/anomalyco/opencode/pull/67053))
- Claude Agent subagent processes now stop automatically once the subagent goes idle. ([#66229](https://github.com/anomalyco/opencode/pull/66229))
- Mobile push notifications now include question, answer, error, and permission details. ([#66451](https://github.com/anomalyco/opencode/pull/66451))
- Added MCP skills improvements, including per-version approval prompts when loading a skill from an MCP server. ([#66731](https://github.com/anomalyco/opencode/pull/66731))
- Added `agent()` and `llm()` with optional JSON Schema output in Code Mode (behind the `codemode_agents` flag) and native Windows machine worker support (behind the `machines` flag). ([#66278](https://github.com/anomalyco/opencode/pull/66278), [#66912](https://github.com/anomalyco/opencode/pull/66912))

#### Bug fixes

- Improved built-in tools and Code Mode reliability: `read` now returns whole lines, `grep` windows long lines and caps output at 50 KB, `edit` replaces all matches in a single pass, and Code Mode reports failing tool calls and missing keys more clearly. ([#66927](https://github.com/anomalyco/opencode/pull/66927), [#67017](https://github.com/anomalyco/opencode/pull/67017), [#67060](https://github.com/anomalyco/opencode/pull/67060), [#66665](https://github.com/anomalyco/opencode/pull/66665), [#67075](https://github.com/anomalyco/opencode/pull/67075), [#66504](https://github.com/anomalyco/opencode/pull/66504), [#66647](https://github.com/anomalyco/opencode/pull/66647))
- Fixed MCP OAuth, connection pooling, and error handling: refreshed tokens send granted scopes (fixing Entra), Google OAuth requests refresh tokens, HTTP 5xx probe errors fall back to legacy, pooled connections share across equivalent configs and stop leaked event streams on disconnect/removal, and local MCP stderr forwards to debug logs. ([#66636](https://github.com/anomalyco/opencode/pull/66636), [#66588](https://github.com/anomalyco/opencode/pull/66588), [#66914](https://github.com/anomalyco/opencode/pull/66914), [#66923](https://github.com/anomalyco/opencode/pull/66923), [#67164](https://github.com/anomalyco/opencode/pull/67164), [#66685](https://github.com/anomalyco/opencode/pull/66685))
- Fixed a batch of ACP issues covering attachment MIME/encoding, model display names, command error messages, subagent cost totals, selection echoes, title updates, skill commands, and worktree `cwd` matching. ([#66631](https://github.com/anomalyco/opencode/pull/66631))
- Fixed Claude Agent attachment handling (earlier-turn images, attachment filenames, and unreadable files) and ChatGPT multi-account OAuth registration. ([#66755](https://github.com/anomalyco/opencode/pull/66755), [#66756](https://github.com/anomalyco/opencode/pull/66756), [#66757](https://github.com/anomalyco/opencode/pull/66757), [#64945](https://github.com/anomalyco/opencode/pull/64945))
- Fixed CLI and runtime edge cases: native PTY cleanup on shell exit, `opencode run`/`mini` using `process.cwd()` instead of `PWD`, unborn git repository project IDs, invalid `service.json` protection, empty `XDG_STATE_HOME` handling, and plugin directory watchers ignoring `node_modules` and `.git`. Thanks @JorgeRojas2712. ([#66720](https://github.com/anomalyco/opencode/pull/66720), [#67047](https://github.com/anomalyco/opencode/pull/67047), [#67144](https://github.com/anomalyco/opencode/pull/67144), [#66687](https://github.com/anomalyco/opencode/pull/66687), [#61288](https://github.com/anomalyco/opencode/pull/61288), [#66471](https://github.com/anomalyco/opencode/pull/66471))
- Fixed provider handling across Copilot GPT (prompt cache on effort switch), Google Interactions, Z.AI, Tencent, Muse, OpenAI Responses, and random web search failover. ([#66648](https://github.com/anomalyco/opencode/pull/66648), [#67146](https://github.com/anomalyco/opencode/pull/67146), [#66643](https://github.com/anomalyco/opencode/pull/66643), [#66796](https://github.com/anomalyco/opencode/pull/66796), [#65028](https://github.com/anomalyco/opencode/pull/65028), [#66881](https://github.com/anomalyco/opencode/pull/66881))
- Fixed watched status bursts waking sessions multiple times, nested permission metadata serialization, and session title regeneration ignoring the current title. ([#66332](https://github.com/anomalyco/opencode/pull/66332), [#66763](https://github.com/anomalyco/opencode/pull/66763), [#66391](https://github.com/anomalyco/opencode/pull/66391), [#67135](https://github.com/anomalyco/opencode/pull/67135))

### TUI

#### Improvements

- Added **Find in session** behind the **Find in session** experiment (`experimental["session-find"]: true`): press `<leader>f`, `super+f`, or run `/find` to search loaded messages incrementally. ([#64870](https://github.com/anomalyco/opencode/pull/64870))
- Text selections now render using theme colors (`text.selection` and `background.selection`), and provider lists now use the same ordering as Desktop and `opencode auth login`. ([#65776](https://github.com/anomalyco/opencode/pull/65776), [#66736](https://github.com/anomalyco/opencode/pull/66736))

#### Bug fixes

- Fixed three batches of TUI issues covering session list pinning and renaming, stashed input modes, pinned permission prompts, `"none"` in keybind arrays, "Jump to latest", Mermaid bold tags and unspaced edge labels, symlinked `cli.json` live reload, clickable bare URLs in user messages, unmatched leader sequences, and `opencode mini --replay-limit`, plus an empty slot-path hang. ([#66795](https://github.com/anomalyco/opencode/pull/66795), [#66813](https://github.com/anomalyco/opencode/pull/66813), [#66841](https://github.com/anomalyco/opencode/pull/66841), [#66863](https://github.com/anomalyco/opencode/pull/66863))

### Desktop

#### Improvements

- Shipped the **Automations** view to all builds in the sidebar, titlebar, and Home. View each automation's schedule or event trigger, folder, creator, and target session, and pause, resume, or delete automations directly. ([#66393](https://github.com/anomalyco/opencode/pull/66393), [#66899](https://github.com/anomalyco/opencode/pull/66899), [#66900](https://github.com/anomalyco/opencode/pull/66900))
- Added 11 new built-in themes (Modus, Alabaster, VS Code, Cyberdream, Poimandres, Oxocarbon, Sakura, Espresso, Witch Hazel, E-Ink, and Dune) and calibrated all 35 existing non-default themes for WCAG 2.2 contrast and elevation. ([#66521](https://github.com/anomalyco/opencode/pull/66521), [#66528](https://github.com/anomalyco/opencode/pull/66528), [#66531](https://github.com/anomalyco/opencode/pull/66531))
- Bundled OpenMono (with Nerd Font icons) as the default monospace font for code and the built-in terminal. Saved font preferences are unchanged. ([#64797](https://github.com/anomalyco/opencode/pull/64797))
- Added a first-quit notice explaining that OpenCode continues running in the background for active sessions, terminals, and MCP servers, along with a **Keep running in the background** toggle under **Settings > General**. ([#66499](https://github.com/anomalyco/opencode/pull/66499))
- Added an opt-in **Install updates on quit** toggle (off by default) under **Settings > General > Updates**, and a **Smooth scrolling** toggle (off by default) under **Settings > General** on Linux. ([#66501](https://github.com/anomalyco/opencode/pull/66501), [#66622](https://github.com/anomalyco/opencode/pull/66622))
- Added a browser address bar and recent pages list to the side panel's New tab view, a searchable model list after connecting a provider, and a **Copy** submenu on session menus (Session ID, Session title, Project ID). ([#66818](https://github.com/anomalyco/opencode/pull/66818), [#66608](https://github.com/anomalyco/opencode/pull/66608), [#66576](https://github.com/anomalyco/opencode/pull/66576))
- Quotes, file-line comments, and page-element notes in sent user messages now render inline in the user bubble in every build, and the **New question UI** experiment now lets you answer custom responses from the composer. ([#66823](https://github.com/anomalyco/opencode/pull/66823), [#66825](https://github.com/anomalyco/opencode/pull/66825))

#### Bug fixes

- `opencode://open-project` and `opencode://new-session` links now ask for confirmation (including a preview of any pre-filled prompt) before opening a folder and reject relative paths, network shares, and control or bidirectional characters. ([#65803](https://github.com/anomalyco/opencode/pull/65803), [#67170](https://github.com/anomalyco/opencode/pull/67170))
- Fixed images returned by tool calls not appearing in the session timeline, and fixed timeline layout issues (sticky file headers, grouped script output, truncated tool-group labels, subagent card spacing, and error card height). ([#66430](https://github.com/anomalyco/opencode/pull/66430), [#66519](https://github.com/anomalyco/opencode/pull/66519), [#66637](https://github.com/anomalyco/opencode/pull/66637), [#66638](https://github.com/anomalyco/opencode/pull/66638), [#66751](https://github.com/anomalyco/opencode/pull/66751), [#66821](https://github.com/anomalyco/opencode/pull/66821), [#66918](https://github.com/anomalyco/opencode/pull/66918), [#67006](https://github.com/anomalyco/opencode/pull/67006))
- Fixed inbox sidebar navigation and focus stability, side-panel tab widths while closing tabs with the mouse, and Windows installer progress bar updates. ([#66558](https://github.com/anomalyco/opencode/pull/66558), [#66500](https://github.com/anomalyco/opencode/pull/66500), [#66547](https://github.com/anomalyco/opencode/pull/66547), [#66494](https://github.com/anomalyco/opencode/pull/66494), [#66496](https://github.com/anomalyco/opencode/pull/66496), [#66887](https://github.com/anomalyco/opencode/pull/66887), [#66506](https://github.com/anomalyco/opencode/pull/66506))
- Fixed translation bugs across Turkish, Russian, Persian, Vietnamese, Ukrainian, Hungarian, Croatian, Icelandic, and Lithuanian (including native desktop menu labels and `shell`/`subagent` permission descriptions). Thanks @olcanaskar, @OrlovKS, @MiRHaDi, @dat-rd, @KPGVM, @ZXLyyds100, and @Wang-Zephyr. ([#66805](https://github.com/anomalyco/opencode/pull/66805))

### SDK

#### Improvements

- `OpenCodeWorkerd` (`@opencode/sdk/workerd` and `@opencode/sdk/workerd/effect`) now exposes `fetch`, `password`, `cors`, `workspace`, machine-link WebSocket upgrades, Durable Object WebSocket hibernation handlers, and a host `imageResizer` hook, with demand-driven background timers so Durable Objects can hibernate. ([#67022](https://github.com/anomalyco/opencode/pull/67022), [#67023](https://github.com/anomalyco/opencode/pull/67023), [#67026](https://github.com/anomalyco/opencode/pull/67026), [#67037](https://github.com/anomalyco/opencode/pull/67037))

#### Bug fixes

- Treated an empty `XDG_STATE_HOME` environment variable as unset in `@opencode/client`, and fixed `@opencode/client/solid` dropping location-less catalog `*.updated` events. Thanks @JorgeRojas2712. ([#61288](https://github.com/anomalyco/opencode/pull/61288), [#66813](https://github.com/anomalyco/opencode/pull/66813))

### Extensions

#### Improvements

- Tools can now invoke other registered tools through `context.tool.call(name, input)`, preserving input validation, hooks, and permission checks. ([#66919](https://github.com/anomalyco/opencode/pull/66919))

#### Bug fixes

- Fixed `session.update` in the plugin host silently ignoring the `archived` field. Thanks @LuckUVeryX. ([#61036](https://github.com/anomalyco/opencode/pull/61036))

## v2.4.2 — 2026-11-25

### Highlights

- **GPT-6.2 System Prompt**: GPT-6.2 Sol and Astra, and the `gpt-latest` aliases, use a system prompt written for GPT-6.2. ([#66297](https://github.com/anomalyco/opencode/pull/66297))
- **OpenCode Go Onboarding Fix**: After you connect OpenCode, the model picker lists OpenCode Go first. ([#66363](https://github.com/anomalyco/opencode/pull/66363))
- **Esc Takes Back Your Last Message**: If the composer is empty, stopping a response with Esc before the model has written anything or called a tool removes your message and puts it back in the composer, images included, so you can edit it and send again. ([#65505](https://github.com/anomalyco/opencode/pull/65505))

### Upgrade notes

- **"Always allow" for a web fetch allows that site only.** It used to allow every URL. Approvals saved by earlier versions stay as they were. ([#66000](https://github.com/anomalyco/opencode/pull/66000))
- **Automations keep running after a failed run.** A failed run is recorded and the next one runs on schedule. Automations still pause when the session that created them or their directory is gone, or when their setup is no longer valid. A shell command in an automation's code that runs past its timeout is now stopped and fails the call instead of moving to the background. ([#66422](https://github.com/anomalyco/opencode/pull/66422), [#65626](https://github.com/anomalyco/opencode/pull/65626))
- **Sending to an archived session unarchives it.** This applies to messages, commands, skills and shell commands, including ones sent through the API. ([#66348](https://github.com/anomalyco/opencode/pull/66348))
- **Plan mode's rules are in the system prompt.** Sessions already in Plan mode get the rules once more after upgrading. ([#63669](https://github.com/anomalyco/opencode/pull/63669))

### Core

#### Improvements

- Added a system prompt for GPT-6.2. ([#66297](https://github.com/anomalyco/opencode/pull/66297))
- Moving a session also moves its subagents. ([#66215](https://github.com/anomalyco/opencode/pull/66215))
- The `report` skill checks the docs, searches for duplicate issues and includes the relevant log lines. ([#66290](https://github.com/anomalyco/opencode/pull/66290))
- Cost estimates for service tiers that list their own prices use those prices, including their long-context rates. ([#65861](https://github.com/anomalyco/opencode/pull/65861), [#65984](https://github.com/anomalyco/opencode/pull/65984))

#### Bug fixes

- Fixed sign-in to MCP servers whose configured URL has a query string, such as the AWS MCP Server. ([#66036](https://github.com/anomalyco/opencode/pull/66036))
- Fixed Plan mode re-adding its reminder after every compaction, which could keep a session running in a loop. ([#63669](https://github.com/anomalyco/opencode/pull/63669))
- Fixed tools staying visible to the model when a blanket deny was followed by narrower denies. ([#65899](https://github.com/anomalyco/opencode/pull/65899))
- Fixed PDFs with bytes before the `%PDF-` header not being read as PDFs. ([#65967](https://github.com/anomalyco/opencode/pull/65967))
- Fixed branches whose names end in `/HEAD` missing from the branch list. ([#65904](https://github.com/anomalyco/opencode/pull/65904))
- Fixed files added by a patch losing a trailing blank line. ([#66378](https://github.com/anomalyco/opencode/pull/66378))
- Fixed moving a session to a `~\` path on Windows. ([#66269](https://github.com/anomalyco/opencode/pull/66269))
- Fixed OpenAI custom tool calls failing as malformed on providers that end them only with the completed response. ([#65849](https://github.com/anomalyco/opencode/pull/65849))

### TUI

#### Improvements

- The model picker stays responsive with large catalogs, such as OpenRouter's. ([#66370](https://github.com/anomalyco/opencode/pull/66370))
- The goal dialog scrolls when the goal is long. ([#65906](https://github.com/anomalyco/opencode/pull/65906))
- Updated OpenTUI to 0.9.9. ([#65919](https://github.com/anomalyco/opencode/pull/65919))

#### Bug fixes

- Fixed `/models` showing only free models when the TUI opened a session in another directory. ([#66424](https://github.com/anomalyco/opencode/pull/66424))
- Fixed type-to-filter in Message Actions. ([#65903](https://github.com/anomalyco/opencode/pull/65903))
- Fixed removing `theme` from config not switching back to the default theme. ([#65925](https://github.com/anomalyco/opencode/pull/65925))
- Fixed quick successive settings changes overwriting each other. ([#65761](https://github.com/anomalyco/opencode/pull/65761))
- Fixed the session list losing the selected row after a deletion. ([#65855](https://github.com/anomalyco/opencode/pull/65855))

### Desktop

#### Improvements

- On macOS and Windows, desktop updates download only the parts of the app that changed instead of the full installer again. ([#66042](https://github.com/anomalyco/opencode/pull/66042))
- Enter in the question dock moves to the next question and submits on the last one. Set **Submit question answers with** to Cmd/Ctrl+Enter in **Settings → Preferences** to keep the previous behavior. ([#66169](https://github.com/anomalyco/opencode/pull/66169))
- To move the file tree to the right in the Files and Review panels, right-click its header and choose **Sidebar position → Right**. ([#66012](https://github.com/anomalyco/opencode/pull/66012))
- `/rename` with no title generates a new title, and `/rename <title>` sets one. ([#66396](https://github.com/anomalyco/opencode/pull/66396))
- Search sessions also finds archived sessions and shows them dimmed. ([#66356](https://github.com/anomalyco/opencode/pull/66356))
- In the Inbox sidebar, you can pin sessions, open archived sessions in a collapsible section and choose where working sessions appear. Archived sessions waiting on you show under Needs attention. ([#65961](https://github.com/anomalyco/opencode/pull/65961), [#66327](https://github.com/anomalyco/opencode/pull/66327))
- Cmd+Shift+S (Ctrl+Shift+S on Windows and Linux) unarchives the open session when it's archived. ([#66327](https://github.com/anomalyco/opencode/pull/66327))
- Custom answers to questions can span several lines. ([#66169](https://github.com/anomalyco/opencode/pull/66169))
- Subagent sessions show their parent session's side panel tabs. ([#65957](https://github.com/anomalyco/opencode/pull/65957))
- Sessions in open tabs keep browser access after a restart or when an automation wakes them. ([#65969](https://github.com/anomalyco/opencode/pull/65969))

#### Bug fixes

- Fixed older messages you had loaded disappearing after a reconnect. ([#66035](https://github.com/anomalyco/opencode/pull/66035))
- Fixed the timeline jumping while older history loads or a focused row scrolls out of view, and made scrolling in long sessions smoother. ([#66014](https://github.com/anomalyco/opencode/pull/66014), [#65921](https://github.com/anomalyco/opencode/pull/65921), [#66034](https://github.com/anomalyco/opencode/pull/66034), [#65631](https://github.com/anomalyco/opencode/pull/65631))
- Fixed the background indicator flashing "1 shell" for each shell command a script runs. ([#66402](https://github.com/anomalyco/opencode/pull/66402))
- Fixed screen readers skipping a reply while it's being written. ([#66120](https://github.com/anomalyco/opencode/pull/66120))
- Fixed the app menu missing from the side tabs header on Linux. ([#65912](https://github.com/anomalyco/opencode/pull/65912))
- Fixed the model list jumping when you unfavorite a model with the mouse. ([#65649](https://github.com/anomalyco/opencode/pull/65649))

### SDK

- `@opencode/sdk/workerd`: forward your Durable Object's `alarm()` to `opencode.alarm()` so idle remote workspaces suspend. ([#66183](https://github.com/anomalyco/opencode/pull/66183), [#66240](https://github.com/anomalyco/opencode/pull/66240))

### Extensions

- Promise plugin API calls honor `signal`. Aborting rejects the call. ([#65980](https://github.com/anomalyco/opencode/pull/65980))
- Plugins can give an agent `instructions` that apply while that agent is selected, without busting the prompt cache. Switching agents or changing the instructions mid-session sends an update instead of rewriting the system prompt. ([#63669](https://github.com/anomalyco/opencode/pull/63669))

## v2.4.1 — 2026-11-23

### Highlights

- **macOS 12 Session Fix**: OpenCode can save assistant messages again on the older SQLite version included with macOS 12. ([#65771](https://github.com/anomalyco/opencode/pull/65771))
- **Config-Only Providers Show Their Models**: Providers you set up only in your config, such as Ollama, now show their models in `/models` without a `/connect` login. ([#65793](https://github.com/anomalyco/opencode/pull/65793))
- **Unread `/btw` Answers**: When a side question finishes behind another side-panel tab, its tab shows an unread dot until you open it. ([#65821](https://github.com/anomalyco/opencode/pull/65821))

### Core

#### Improvements

- With `experimental.model_speeds` enabled, model service tiers are exposed as remembered speeds instead of separate model-picker entries. ([#65749](https://github.com/anomalyco/opencode/pull/65749))

#### Bug fixes

- Fixed assistant messages failing to save on macOS 12 because its system SQLite does not support the JSON operator used in v2.4.0. ([#65771](https://github.com/anomalyco/opencode/pull/65771))
- Fixed compaction retaining more recent history than `keep.tokens`, including when a single newest message already exceeds the allowance. ([#65768](https://github.com/anomalyco/opencode/pull/65768))
- Fixed occasional extra cache cost in long goal sessions after a compaction. ([#65788](https://github.com/anomalyco/opencode/pull/65788))

### TUI

#### Improvements

- With `experimental.model_speeds` enabled, `/speed` and `/fast` list the current model’s service tiers and relative prices. The `speed.list` and `speed.cycle` keybinds are available without default bindings. ([#65749](https://github.com/anomalyco/opencode/pull/65749))

#### Bug fixes

- Fixed `/models` hiding models from config-only providers such as Ollama when no `/connect` login exists. ([#65793](https://github.com/anomalyco/opencode/pull/65793))

### Desktop

#### Improvements

- With `experimental.model_speeds` enabled, models with service tiers have a speed dropdown beside the variant selector; `/speed` cycles through the available speeds. ([#65749](https://github.com/anomalyco/opencode/pull/65749))
- Layout choices in Settings now use consistent navigation-card previews and accent styling. ([#65757](https://github.com/anomalyco/opencode/pull/65757), [#65800](https://github.com/anomalyco/opencode/pull/65800))

#### Bug fixes

- Fixed `/btw` answers completed behind another side-panel tab providing no unread indication. The tab now shows a dot until viewed. ([#65821](https://github.com/anomalyco/opencode/pull/65821))
- Fixed the timeline, Home list, file viewers and tool output adding invisible or oversized stops to keyboard Tab navigation. They remain focusable by clicking for keyboard scrolling. ([#65758](https://github.com/anomalyco/opencode/pull/65758), [#65785](https://github.com/anomalyco/opencode/pull/65785))
- Fixed unwanted focus rings around clicked Settings pages, error details, What’s New and the terminal, and corrected the split button’s focus-ring corners. ([#65783](https://github.com/anomalyco/opencode/pull/65783), [#65785](https://github.com/anomalyco/opencode/pull/65785))
- Fixed folder paths showing middle-truncation markers unnecessarily at fractional UI zoom levels. ([#65225](https://github.com/anomalyco/opencode/pull/65225))

### SDK

#### Bug fixes

- An aborted shared event subscription now stops immediately even when the source has already completed or failed with buffered events remaining. Thanks @chirag127. ([#65441](https://github.com/anomalyco/opencode/pull/65441))

### Extensions

#### Improvements

- Effect and Promise plugins can create, list and delete automations through `ctx.experimental.automation.{create,list,delete}`. ([#65747](https://github.com/anomalyco/opencode/pull/65747))
- `@opencode/plugin` now supports `@opentui/core` and `@opentui/solid` from version 0.8.0, allowing plugins capped below OpenTUI 0.9 to install again. ([#65819](https://github.com/anomalyco/opencode/pull/65819))

## v2.4.0 — 2026-11-23

### Highlights

- **Built-In Desktop Browser**: Import your sign-ins and browsing history from Chrome, Edge, Firefox or Safari, and add extensions from Chromium browsers or the Chrome and Edge stores. Everything stays in one persistent desktop profile: chat links open signed in, your tabs survive restarts and the agent can read and drive the same pages without you switching apps. ([#63002](https://github.com/anomalyco/opencode/pull/63002), [#65073](https://github.com/anomalyco/opencode/pull/65073))
- **Automations**: Ask the agent to run a prompt, a script or a shell command on a timer, on a cron schedule or when an MCP server sends an event, and manage them with `/automation`. Set `"automations": false` in your config if you don't want them. ([#65296](https://github.com/anomalyco/opencode/pull/65296), [#65186](https://github.com/anomalyco/opencode/pull/65186))
- **Generate Videos**: When a connected provider has a video model, the agent can make videos with `generate_video`. It keeps working while the video renders and saves the files into your workspace when they're ready. ([#63666](https://github.com/anomalyco/opencode/pull/63666), [#65664](https://github.com/anomalyco/opencode/pull/65664))
- **New TUI Look**: The TUI's new designs are on by default, and the `opencode` theme is the new one. Pick `opencode-classic` in **Theme** to keep the previous colors. ([#64988](https://github.com/anomalyco/opencode/pull/64988))
- **Windows Taskbar Status**: On Windows, the taskbar button shows session progress, counts sessions that need you and flashes when a permission or question is waiting. ([#65317](https://github.com/anomalyco/opencode/pull/65317), [#65318](https://github.com/anomalyco/opencode/pull/65318), [#65319](https://github.com/anomalyco/opencode/pull/65319))

### Upgrade notes

- **Image tool renamed.** `experimental_image_generate` is now `generate_image`. Permission rules with the old name are mapped automatically, but saved "always allow" approvals are not, so it asks again once. ([#65682](https://github.com/anomalyco/opencode/pull/65682))
- **Plugins that follow a version now update on their own.** A plugin written as `name@latest`, a version range (such as `name@^1.2.0`), a Git branch or a Git `semver:` range is checked on startup and every 24 hours, and a newer match is installed and reloaded. Ranges never leave their range, and if a new version fails to load the previous one keeps running. A bare `name`, an exact version, another tag such as `@next`, a Git tag or a commit hash doesn't update itself; `opencode plugin update` still updates those by hand. ([#64764](https://github.com/anomalyco/opencode/pull/64764), [#65052](https://github.com/anomalyco/opencode/pull/65052), [#65056](https://github.com/anomalyco/opencode/pull/65056))
- **GitHub Copilot no longer reads `GITHUB_TOKEN`.** Set `COPILOT_GITHUB_TOKEN` or sign in with OAuth. ([#64697](https://github.com/anomalyco/opencode/pull/64697))
- **MCP servers are tried on the newest protocol first.** A server without a `protocol` setting is probed before falling back to the legacy handshake. Set `protocol: "legacy"` on a server that misbehaves. ([#65282](https://github.com/anomalyco/opencode/pull/65282))
- **The TUI `opencode` theme changed.** It now means the new theme; set `opencode-classic` for the previous look, and `experimental["new-designs"]: false` in your TUI config for the previous designs. ([#64988](https://github.com/anomalyco/opencode/pull/64988))
- **Chat links open in the browser pane.** In the desktop app, web links from the chat open beside the conversation. Modifier-click a link to open it in your system browser. A `browser` deny in your permission rules refuses every agent browser call. ([#63002](https://github.com/anomalyco/opencode/pull/63002))
- **OpenCode Go connects through OpenCode.** The connect dialogs and `opencode auth login` list one **OpenCode** option that includes Go models. **OpenCode Go** is only listed when a Go key is already saved, and saved keys keep working. ([#65466](https://github.com/anomalyco/opencode/pull/65466))
- **New desktop shortcut.** `Cmd+Shift+S` (`Ctrl+Shift+S` on Windows and Linux) now archives the open session. The composer's `Cmd+U` and `Escape`/`Ctrl+G` now follow the **Attach file** and **Stop session** shortcuts. ([#65428](https://github.com/anomalyco/opencode/pull/65428), [#64394](https://github.com/anomalyco/opencode/pull/64394))
- **Code Mode session tool paths moved.** `tools.opencode.session_rename` and `session_move` are now `tools.opencode.session.rename` and `.move`. Direct tool names and permission actions are unchanged. ([#65080](https://github.com/anomalyco/opencode/pull/65080))
- **TUI plugins need OpenTUI 0.9.4.** `@opencode/plugin` requires `@opentui/core` and `@opentui/solid` 0.9.4 or later. Renderers passed to `registerCodeBlockRenderer` now receive an OpenTUI block (`block.text`) instead of a Markdown token; `codeBlockStyle` and `escaped` are gone. ([#63989](https://github.com/anomalyco/opencode/pull/63989))
- **SDK: plugins load in the background again.** Plugins are meant to load asynchronously, and the server never waits for them. In v2.2.7 the model, provider, `generate.*`, `voice.*` and `websearch.query` endpoints started waiting up to 5 seconds for plugins and returning 503 after that ([#63040](https://github.com/anomalyco/opencode/pull/63040)); this release removes that wait. Right after startup these endpoints answer with whatever has loaded, so a list can be empty or partial. Long-lived clients should refresh on the matching `*.updated` event, such as `model.updated`. One-shot scripts should wait on their side, for example by polling `plugin.list` until it returns plugins, or the endpoint until the entry they need appears. ([#63814](https://github.com/anomalyco/opencode/pull/63814))
- **Desktop voice needs a matching server.** The app reads each voice model's engine, which older servers don't report, so voice shows as unavailable against a server from before this release. ([#65506](https://github.com/anomalyco/opencode/pull/65506))
- **Storage write path.** Assistant parts are now saved as their own rows. `experimental.part_rows: false` restores the old path for this release. ([#65039](https://github.com/anomalyco/opencode/pull/65039))

### Core

#### Improvements

- Added automations. Agents can schedule prompts, Code Mode scripts or fixed shell commands to run once, on an interval, on a cron schedule or when a connected MCP server pushes an event. Use the `/automation` command or the `automation` tools. A shell action asks for approval once, when it's created, and records each run's exit code and output. Set `"automations": false` to turn them off. ([#65296](https://github.com/anomalyco/opencode/pull/65296), [#65186](https://github.com/anomalyco/opencode/pull/65186), [#65217](https://github.com/anomalyco/opencode/pull/65217), [#65236](https://github.com/anomalyco/opencode/pull/65236), [#65001](https://github.com/anomalyco/opencode/pull/65001), [#65699](https://github.com/anomalyco/opencode/pull/65699))
- MCP Events shipped: OpenCode follows the MCP Events beta for push delivery, with argument checks, heartbeats and automatic reconnects. An event too large for its prompt is skipped and its automation keeps running. ([#65271](https://github.com/anomalyco/opencode/pull/65271), [#65673](https://github.com/anomalyco/opencode/pull/65673))
- MCP servers without a `protocol` setting now negotiate the newest MCP protocol and fall back to the legacy handshake. ([#65282](https://github.com/anomalyco/opencode/pull/65282))
- Agents can generate videos with `generate_video` whenever a connected provider has a video model. The job runs in the background, survives a server restart, saves the finished videos into the workspace and wakes the agent with their paths. Set a default model with `experimental.video_generate.model`. The image tool is now called `generate_image`. ([#63666](https://github.com/anomalyco/opencode/pull/63666), [#64546](https://github.com/anomalyco/opencode/pull/64546), [#65664](https://github.com/anomalyco/opencode/pull/65664), [#65682](https://github.com/anomalyco/opencode/pull/65682))
- Plugins that follow a version (`name@latest`, a version range, a Git branch or a Git `semver:` range) are checked on startup and every 24 hours, and a newer match is installed and reloaded without a restart. A range stays within its range, and if a new version fails to load, the previous one keeps running. Other plugins still only report updates. ([#64764](https://github.com/anomalyco/opencode/pull/64764), [#65052](https://github.com/anomalyco/opencode/pull/65052), [#65056](https://github.com/anomalyco/opencode/pull/65056))
- The Claude Agent provider has a `configDir` setting for a Claude config folder other than the default. Given a list of folders, a chat moves to the next account when one hits its usage limit. Claude Agent sessions also show up in Claude Code as coming from `opencode`. ([#62514](https://github.com/anomalyco/opencode/pull/62514), [#65035](https://github.com/anomalyco/opencode/pull/65035), [#65016](https://github.com/anomalyco/opencode/pull/65016))
- Removing a Sign in with ChatGPT account, with `opencode auth logout` or the remove button in the app, now also revokes it with OpenAI. ([#64947](https://github.com/anomalyco/opencode/pull/64947))
- The ChatGPT plan model lists now come from models.dev, so new models show up without an OpenCode update. ([#65579](https://github.com/anomalyco/opencode/pull/65579))
- Voice models are now listed from models.dev, adding newer OpenAI models such as `gpt-live-1.1`. ([#65491](https://github.com/anomalyco/opencode/pull/65491))
- Reading far into a large file with `read`, or reading its tail, takes far fewer reads, which is much faster on remote workspaces. ([#65611](https://github.com/anomalyco/opencode/pull/65611))
- The shell tool's result says why a command ended without an exit code, and lists its output after the smaller fields so they survive truncation. ([#65365](https://github.com/anomalyco/opencode/pull/65365), [#65513](https://github.com/anomalyco/opencode/pull/65513))
- Code Mode scripts can define getters and setters, errors have a `stack` showing where they were thrown, and a failed import says why. ([#64908](https://github.com/anomalyco/opencode/pull/64908), [#64939](https://github.com/anomalyco/opencode/pull/64939), [#64587](https://github.com/anomalyco/opencode/pull/64587))
- A `timeout` set on a provider now applies to every request, including image, video, speech, transcription, embedding and compaction requests, which previously could hang forever on a stalled provider. ([#64692](https://github.com/anomalyco/opencode/pull/64692))
- Gemma 4 models on Google's Interactions API offer the `none` and `thinking` variants, and the provider's `safetySettings` are sent to Interactions. ([#65038](https://github.com/anomalyco/opencode/pull/65038), [#65036](https://github.com/anomalyco/opencode/pull/65036))
- Added `claude-agent` as a web search provider. With Claude Agent connected, set `"websearch": { "provider": "claude-agent" }` to run `websearch` through Claude Code's WebSearch, which Claude plans include, so any model can search without a search API key. ([#65704](https://github.com/anomalyco/opencode/pull/65704))
- With `full_codemode` on, agents can call `tools.opencode.session.interrupt` to stop another session, its background jobs and its subagents. ([#65718](https://github.com/anomalyco/opencode/pull/65718))
- Stored blobs, such as generated videos, are deleted a week after they were written, so the data folder no longer grows without limit. Copies saved into your project are untouched; `GET /api/experimental/blob/:id` returns 404 for a deleted blob. ([#65671](https://github.com/anomalyco/opencode/pull/65671))
- Config now reloads only when a file that feeds it changes, not on every write under `.opencode` such as editing a skill. ([#62158](https://github.com/anomalyco/opencode/pull/62158))
- Each streamed assistant part is saved as its own row instead of rewriting the whole message on every update, so long steps with many tool calls save reliably. ([#65039](https://github.com/anomalyco/opencode/pull/65039))

#### Bug fixes

- Fixed GitHub Copilot picking up `GITHUB_TOKEN`, which git tooling and GitHub Actions often set without Copilot access. It now reads `COPILOT_GITHUB_TOKEN`. ([#64697](https://github.com/anomalyco/opencode/pull/64697))
- Fixed shell commands the scanner can't analyze, such as dynamic execution, failing outright. They now ask for permission, and a matching `shell` deny rule still blocks them. ([#65269](https://github.com/anomalyco/opencode/pull/65269))
- Fixed sessions getting stuck on provider 400 errors after a model called a tool by a dotted name such as a Code Mode path. A Code Mode tool called at the top level now runs as that tool, with a note telling the model to use `execute`. ([#65292](https://github.com/anomalyco/opencode/pull/65292), [#65193](https://github.com/anomalyco/opencode/pull/65193), [#65494](https://github.com/anomalyco/opencode/pull/65494))
- Fixed a forced tool choice for a namespaced tool naming a tool the request never declared on every provider except native OpenAI Responses. ([#65621](https://github.com/anomalyco/opencode/pull/65621), [#65726](https://github.com/anomalyco/opencode/pull/65726))
- Fixed the shell tool's description not saying which OS and shell commands run in when `full_codemode` is on. ([#65712](https://github.com/anomalyco/opencode/pull/65712))
- Fixed a revoked or expired ChatGPT sign-in failing every prompt with "Request failed: 400". It now asks you to connect again. ([#65289](https://github.com/anomalyco/opencode/pull/65289))
- Fixed `edit` and `patch` replacing every non-UTF-8 character (Latin-1, cp1252, GBK…) with `�` across the whole file. They now refuse to rewrite such files. ([#64868](https://github.com/anomalyco/opencode/pull/64868))
- Fixed the review pane showing every line as changed in repositories with `core.autocrlf=true`, and symlinks as modified with `core.symlinks=false`. ([#64884](https://github.com/anomalyco/opencode/pull/64884))
- Fixed file permission rules not matching other capitalizations of the same path on macOS. Thanks @knp-sap. ([#64626](https://github.com/anomalyco/opencode/pull/64626))
- Fixed the model picker staying empty while a slow project was still loading. ([#63814](https://github.com/anomalyco/opencode/pull/63814))
- Fixed Claude Agent processes staying alive after their session was deleted. Thanks @WTLAIB. ([#62649](https://github.com/anomalyco/opencode/pull/62649))
- Fixed Claude Agent models becoming unavailable after Claude Code renamed them, and Claude Agent now waits up to 60 seconds for its process to start. ([#65032](https://github.com/anomalyco/opencode/pull/65032), [#65064](https://github.com/anomalyco/opencode/pull/65064))
- Fixed shell commands failing with "failed to open output file" after OpenCode's shell output directory was removed. ([#64889](https://github.com/anomalyco/opencode/pull/64889))
- Fixed concurrent shell commands failing on Windows with PowerShell 7 from the Microsoft Store, and stopping one such command killing the others. ([#64901](https://github.com/anomalyco/opencode/pull/64901))
- Fixed `opencode service set password` writing the password to the CLI log. ([#64911](https://github.com/anomalyco/opencode/pull/64911))
- Fixed `opencode run` hanging when a FIFO is passed as an attachment; it's now rejected right away. Thanks @yang0228. ([#64696](https://github.com/anomalyco/opencode/pull/64696))
- Fixed `opencode <name>` crashing with a stack trace when `<name>` is neither a command nor a directory. It now prints help and the error. ([#65262](https://github.com/anomalyco/opencode/pull/65262))
- Fixed the background service becoming unresponsive at startup with a large database write-ahead log on a slow disk. ([#64532](https://github.com/anomalyco/opencode/pull/64532))
- Fixed a client that opens a session during a running tool call not seeing that tool's progress, such as a running subagent's session. ([#64929](https://github.com/anomalyco/opencode/pull/64929))
- Fixed Markdown commands dropping a separate `variant` next to `model`, and agents being skipped when frontmatter repair turned inline lists or objects into strings. ([#65118](https://github.com/anomalyco/opencode/pull/65118), [#65119](https://github.com/anomalyco/opencode/pull/65119))
- Fixed Google Interactions responses stopping early when Google splits a response across requests. ([#65006](https://github.com/anomalyco/opencode/pull/65006))
- Fixed GPT models over OpenAI's WebSocket transport resending the whole conversation after a freeform tool call such as `execute` or `patch`. ([#64706](https://github.com/anomalyco/opencode/pull/64706))
- Fixed `gpt-6.2-astra` and later Astra models getting a 500k context window with ChatGPT sign-in; they stay at 272k. ([#64725](https://github.com/anomalyco/opencode/pull/64725))
- OpenAI `cyber_policy` and Gemini "terms of use" refusals are now reported as content policy errors. Thanks @lu-zero. ([#64844](https://github.com/anomalyco/opencode/pull/64844), [#64910](https://github.com/anomalyco/opencode/pull/64910))
- Fixed MiniMax text-to-video requests without an aspect ratio being rejected; they now default to `16:9`. ([#64822](https://github.com/anomalyco/opencode/pull/64822))
- Fixed several Code Mode built-ins to match Bun: `localeCompare` and `Date` `toLocale*` honor their locale and options, `toBase64`/`fromBase64` honor their options, `Buffer` `map`, `filter`, `slice` and `subarray` return a Buffer, and `Uint8Array.BYTES_PER_ELEMENT` is defined. ([#64935](https://github.com/anomalyco/opencode/pull/64935), [#64938](https://github.com/anomalyco/opencode/pull/64938), [#64931](https://github.com/anomalyco/opencode/pull/64931), [#64933](https://github.com/anomalyco/opencode/pull/64933), [#64930](https://github.com/anomalyco/opencode/pull/64930), [#64965](https://github.com/anomalyco/opencode/pull/64965))
- Fixed large file views not refreshing when only the end of the file changed. ([#65114](https://github.com/anomalyco/opencode/pull/65114))
- Fixed the install script failing with a disk-space error when `curl` is installed through Snap. ([#65132](https://github.com/anomalyco/opencode/pull/65132))

### TUI

#### Improvements

- The new TUI designs are on by default, and the theme named `opencode` is the new theme. The previous default is available as `opencode-classic`, and `opencode2` keeps working as an alias of `opencode`. To go back to the previous designs, turn off **New designs** in the Experiments dialog. ([#64988](https://github.com/anomalyco/opencode/pull/64988))
- `/login` and `/auth` open the same dialog as `/connect`, which now lists a single **OpenCode** entry that includes OpenCode Go models. ([#65265](https://github.com/anomalyco/opencode/pull/65265), [#65466](https://github.com/anomalyco/opencode/pull/65466))
- Pressing `↓` opens the picker on the first tab with something running, the same tab that clicking the footer opens. ([#64972](https://github.com/anomalyco/opencode/pull/64972))
- Text prompt dialogs such as rename session, `/btw`, worktree names and connect forms end with a **Submit** button, and prompt and export dialogs have tighter spacing. ([#64944](https://github.com/anomalyco/opencode/pull/64944))
- The `opencode` theme's light mode uses lighter grays for the prompt box, selected tabs and hovered rows. ([#64962](https://github.com/anomalyco/opencode/pull/64962))

#### Bug fixes

- Fixed connect forms built from integration fields, such as the Azure resource name, showing an empty row between the title and the input. ([#64944](https://github.com/anomalyco/opencode/pull/64944))
- Fixed list dialogs ending with two blank rows, and the **Manage workspaces** footer not staying at the bottom. ([#64983](https://github.com/anomalyco/opencode/pull/64983))
- Fixed long dialog lists replacing their last visible row with a stray `…`. ([#64934](https://github.com/anomalyco/opencode/pull/64934))
- Fixed the selection bar of a delete-confirmation row staying blue instead of red. ([#64936](https://github.com/anomalyco/opencode/pull/64936))
- Fixed file, agent and skill mentions landing on the wrong text when you restore a prompt sent from the desktop or web app that contains tabs or wide characters. ([#63989](https://github.com/anomalyco/opencode/pull/63989))

### Desktop

#### Improvements

- The browser pane keeps you signed in. Links from the chat open beside the conversation in one saved profile, you can import sign-ins and browsing history from Chrome, Edge, Firefox, Safari and other browsers, and you can install store extensions after reviewing what they can access. The pane gains a right-click menu, find in page, page dialogs, permission prompts, pop-up blocking and readable error pages, and the address bar completes from your history. The agent can read and drive the same signed-in tabs. ([#63002](https://github.com/anomalyco/opencode/pull/63002), [#65073](https://github.com/anomalyco/opencode/pull/65073))
- New tabs that a page opens in the browser pane appear beside the tab they came from, and middle-clicking a link opens it in a new tab. ([#65126](https://github.com/anomalyco/opencode/pull/65126), [#65091](https://github.com/anomalyco/opencode/pull/65091))
- Comments in the browser pane, file viewer and review diff can be sent to the session right away with `Mod+Enter`. Depending on your follow-up setting, they send, steer or queue. ([#65264](https://github.com/anomalyco/opencode/pull/65264))
- Added **Wrap code blocks** under Settings › General › Timeline, plus a **Wrap lines** button on timeline code blocks with lines too long to fit. ([#64545](https://github.com/anomalyco/opencode/pull/64545), [#64576](https://github.com/anomalyco/opencode/pull/64576))
- Added **Keep side panel open across sessions** in Settings › General. ([#64950](https://github.com/anomalyco/opencode/pull/64950))
- Added an **Archive session** command, bound to `Cmd+Shift+S` (`Ctrl+Shift+S` on Windows and Linux). ([#65428](https://github.com/anomalyco/opencode/pull/65428))
- The Home session menu has **Open** and **Open in background**, and Home shows the provider connect hint when nothing is connected. ([#65209](https://github.com/anomalyco/opencode/pull/65209), [#65212](https://github.com/anomalyco/opencode/pull/65212), [#64885](https://github.com/anomalyco/opencode/pull/64885))
- The Inbox layout's sidebar has a **Drafts** group for unsent new-session drafts. ([#65525](https://github.com/anomalyco/opencode/pull/65525))
- Conversation search (`Cmd+F` / `Ctrl+F`) has previous and next match buttons. ([#64865](https://github.com/anomalyco/opencode/pull/64865))
- The connect dialog lists one **OpenCode** option that includes OpenCode Go models, Settings › Providers follows the same rule, and the free model picker has a tighter layout. ([#65466](https://github.com/anomalyco/opencode/pull/65466), [#65740](https://github.com/anomalyco/opencode/pull/65740), [#64927](https://github.com/anomalyco/opencode/pull/64927))
- When you reach your ChatGPT Business workspace's usage limit, a dialog explains it and offers **Copy request for admin**. ([#64926](https://github.com/anomalyco/opencode/pull/64926))
- Voice uses the newest GPT-Live model the server lists. ([#65506](https://github.com/anomalyco/opencode/pull/65506))
- Shortcuts go through the same keymap engine as the TUI, and the new **Stop session** command can be changed in Settings › Shortcuts. ([#64394](https://github.com/anomalyco/opencode/pull/64394))
- Shortcuts can be key chords, such as `Mod+K Mod+C` or `G I`. In Settings › Shortcuts, click **+** on a shortcut you just recorded to add another key, up to 4. While a chord is pending, a panel lists the keys that continue it. ([#64395](https://github.com/anomalyco/opencode/pull/64395))
- The activity pill keeps a subagent listed while work it started is still running. ([#64790](https://github.com/anomalyco/opencode/pull/64790))
- The goal pill has a new design with the labels Following goal, Goal paused and Goal reached. ([#60001](https://github.com/anomalyco/opencode/pull/60001))
- Keyboard focus shows as one consistent ring across the app, no longer appears after a mouse click, and moves to the next item when the focused one is removed. The timeline and the composer no longer draw a ring around their whole frame. ([#64909](https://github.com/anomalyco/opencode/pull/64909), [#64976](https://github.com/anomalyco/opencode/pull/64976), [#65082](https://github.com/anomalyco/opencode/pull/65082), [#65084](https://github.com/anomalyco/opencode/pull/65084), [#65100](https://github.com/anomalyco/opencode/pull/65100), [#65690](https://github.com/anomalyco/opencode/pull/65690))
- Only the latest response shows its Copy button all the time; older ones show it on hover or focus. ([#64640](https://github.com/anomalyco/opencode/pull/64640))
- Added experimental tab groups for side tabs under Settings › Experimental. ([#64407](https://github.com/anomalyco/opencode/pull/64407))
- On Windows, the taskbar button shows session status as a progress bar, a count badge for sessions that need you, and flashes when a permission or question is waiting. Notifications say what is being asked and disappear once you answer. ([#65317](https://github.com/anomalyco/opencode/pull/65317), [#65318](https://github.com/anomalyco/opencode/pull/65318), [#65319](https://github.com/anomalyco/opencode/pull/65319), [#65325](https://github.com/anomalyco/opencode/pull/65325), [#65421](https://github.com/anomalyco/opencode/pull/65421))
- On Windows, the jump list has **New Session** and **New Window**, you can drag files from the file tree into other apps, and **Open in** includes Windows Terminal and lists only installed apps. ([#65327](https://github.com/anomalyco/opencode/pull/65327), [#65330](https://github.com/anomalyco/opencode/pull/65330), [#65320](https://github.com/anomalyco/opencode/pull/65320))
- The web app can be built to run under a path prefix, for example behind a reverse proxy, with `bun --cwd packages/app build --base=/opencode/`. ([#64597](https://github.com/anomalyco/opencode/pull/64597))
- The background activity menu stays smooth with many subagents, and the model picker stays responsive with catalogs of thousands of models. ([#65634](https://github.com/anomalyco/opencode/pull/65634), [#65189](https://github.com/anomalyco/opencode/pull/65189), [#65635](https://github.com/anomalyco/opencode/pull/65635))

#### Bug fixes

- Fixed `opencode://open-project` and `opencode://new-session` links doing nothing. ([#65332](https://github.com/anomalyco/opencode/pull/65332))
- Fixed file links like `~/Downloads/clip.mp4` showing "File not found". `~` now opens in the server's home folder. ([#65689](https://github.com/anomalyco/opencode/pull/65689))
- Fixed an open session's side panel tabs disappearing after you had used many other sessions. ([#65328](https://github.com/anomalyco/opencode/pull/65328), [#65322](https://github.com/anomalyco/opencode/pull/65322))
- Fixed the app freezing when opening a session on a remote server with **Share sign-ins with remote servers** on. ([#65339](https://github.com/anomalyco/opencode/pull/65339))
- Fixed the app freezing for several seconds when you open a group of long Code Mode scripts. An Execute row now lists its latest 10 calls, with **+N more** for the earlier ones. ([#65696](https://github.com/anomalyco/opencode/pull/65696))
- Fixed the browser pane showing "The browser couldn't open" in a project whose server had only just started. ([#65720](https://github.com/anomalyco/opencode/pull/65720))
- Fixed **Clear browsing data** clearing everything on the first click; it now asks first. ([#65124](https://github.com/anomalyco/opencode/pull/65124))
- Fixed browser tabs showing a generic globe instead of the site's icon, saved tabs appearing late after the app reopens, and the page going blank while a panel is resized on Windows. ([#65094](https://github.com/anomalyco/opencode/pull/65094), [#65067](https://github.com/anomalyco/opencode/pull/65067), [#65083](https://github.com/anomalyco/opencode/pull/65083))
- Fixed sites in the browser pane replacing the app's badge on the taskbar or Dock. ([#65646](https://github.com/anomalyco/opencode/pull/65646))
- Fixed the mouse Back and Forward buttons doing nothing. ([#65129](https://github.com/anomalyco/opencode/pull/65129))
- Fixed a subagent's pending permission request not reappearing after a reload or reconnect. ([#65120](https://github.com/anomalyco/opencode/pull/65120))
- Fixed background jobs that changed while the job list was loading showing the wrong state, and rows in the activity menu jumping around. ([#64966](https://github.com/anomalyco/opencode/pull/64966), [#65312](https://github.com/anomalyco/opencode/pull/65312))
- Fixed the session view crashing when a timeline row disappeared mid-update. ([#64565](https://github.com/anomalyco/opencode/pull/64565))
- Fixed earlier replies being folded into the "Used N tools" group when a session was woken without a new message. ([#64917](https://github.com/anomalyco/opencode/pull/64917))
- Fixed the Context tab showing the latest instruction update as the "System Prompt". ([#64991](https://github.com/anomalyco/opencode/pull/64991))
- Fixed the session header briefly showing the wrong worktree while a new session starts. ([#65190](https://github.com/anomalyco/opencode/pull/65190))
- Fixed Grep, Glob and List rows showing the parent of the folder they searched, and Windows paths not showing relative to the project. ([#65460](https://github.com/anomalyco/opencode/pull/65460), [#65639](https://github.com/anomalyco/opencode/pull/65639))
- Fixed server event streams going stale after Windows wakes from sleep, and windows reopening in the wrong place after being snapped or minimized. ([#65321](https://github.com/anomalyco/opencode/pull/65321), [#65323](https://github.com/anomalyco/opencode/pull/65323))
- Fixed the Windows caption buttons being hard to see with a contrast theme. ([#65324](https://github.com/anomalyco/opencode/pull/65324))
- Fixed **Open in PowerShell** on Windows opening Windows PowerShell instead of PowerShell 7 when it's installed. ([#64873](https://github.com/anomalyco/opencode/pull/64873))
- Fixed builds packaged without `app-update.yml`, such as AUR packages, showing update-check errors. Settings now shows **Updates unavailable**. ([#64681](https://github.com/anomalyco/opencode/pull/64681))
- Fixed the message menu's "Today" and "Yesterday" labels, and Home's date headers staying invisible while scrolling. ([#65081](https://github.com/anomalyco/opencode/pull/65081), [#64665](https://github.com/anomalyco/opencode/pull/64665))
- Fixed clipped or misleading focus rings, the side panel's add button being skipped by `Tab`, and the **Compacted** label only partly highlighting on hover. ([#65215](https://github.com/anomalyco/opencode/pull/65215), [#65192](https://github.com/anomalyco/opencode/pull/65192), [#65176](https://github.com/anomalyco/opencode/pull/65176), [#65177](https://github.com/anomalyco/opencode/pull/65177), [#65211](https://github.com/anomalyco/opencode/pull/65211), [#65213](https://github.com/anomalyco/opencode/pull/65213), [#65644](https://github.com/anomalyco/opencode/pull/65644))
- Fixed the Hex voice tip showing on phones and tablets, and a fringe on project icon corners. ([#64583](https://github.com/anomalyco/opencode/pull/64583), [#64582](https://github.com/anomalyco/opencode/pull/64582))

### SDK

#### Improvements

- Added `experimental.job.cancel` to cancel a running background job, and an `experimental.job.updated` event when a job starts, moves to the background or ends. `@opencode/client/solid`'s `createData` has a `job` slice. ([#64790](https://github.com/anomalyco/opencode/pull/64790), [#65266](https://github.com/anomalyco/opencode/pull/65266), [#64956](https://github.com/anomalyco/opencode/pull/64956))
- The video endpoints (`experimental.generate.video.create` and `.get`) no longer need a flag. Video jobs survive a server restart, can return more than one video, and stay readable for 24 hours after they finish. ([#65664](https://github.com/anomalyco/opencode/pull/65664), [#64546](https://github.com/anomalyco/opencode/pull/64546))
- The automation endpoints work without a flag, and an automation can run a shell command as its action. ([#65296](https://github.com/anomalyco/opencode/pull/65296), [#65186](https://github.com/anomalyco/opencode/pull/65186))

### Extensions

#### Improvements

- A plugin tool can set `options.codemode` to an object (`{ pinned?, description?, input?, output? }`) to give its Code Mode form its own description and schemas. Top-level `options.pinned` still works but is deprecated. ([#64515](https://github.com/anomalyco/opencode/pull/64515))
- The `execute.before` and `execute.after` tool hooks receive `info`, the tool's definition, and `codemode`, which is true when a Code Mode script made the call. ([#64515](https://github.com/anomalyco/opencode/pull/64515))
- An integration's OAuth method can define `revoke` to sign a credential out remotely before it's removed. ([#64947](https://github.com/anomalyco/opencode/pull/64947))
- TUI plugins can read a session's running background jobs with `api.data.job.list(sessionID)` (experimental). ([#64956](https://github.com/anomalyco/opencode/pull/64956))
- `experimental.idle` background entries can have the kind `video`. ([#63666](https://github.com/anomalyco/opencode/pull/63666))
- GUI plugins can declare their own SVG icons with `Plugin.define({ icons })` and use them through `ctx.icons`. The built-in `outline-pair` and `outline-steer` icons were removed. ([#64577](https://github.com/anomalyco/opencode/pull/64577))
- The GUI composer API adds `composer.send(commentID)` and `composer.delivery()`, and the `Browser` contract adds `experimental.open` and `experimental.close`. ([#65264](https://github.com/anomalyco/opencode/pull/65264), [#63002](https://github.com/anomalyco/opencode/pull/63002))
- GUI `System.open` only launches HTTP, HTTPS and mail URLs, and `Browser.open` refuses `file://` URLs outside the built-in preview. ([#63002](https://github.com/anomalyco/opencode/pull/63002))

## v2.3.2 — 2026-11-18

### Highlights

- **GPT-6.2 Prompt Caching**: GPT-6.2 models don't cache a system prompt sent in the Responses `instructions` field, so every step re-billed it as uncached input. OpenCode now sends it as a leading developer message on every Responses route, including OpenAI (API key and ChatGPT sign-in), GitHub Copilot, Zen, Azure and OpenRouter, so it is cached from the second step on. ([#64542](https://github.com/anomalyco/opencode/pull/64542), [#64544](https://github.com/anomalyco/opencode/pull/64544))

### Core

#### Bug fixes

- Fixed GPT-6.2 models re-billing the system prompt as uncached input on every step. On GitHub Copilot `gpt-6.2-sol`, uncached input per step dropped from about 14,000 tokens to 3. Compaction through `/responses/compact` now reads the same cached prefix. ([#64542](https://github.com/anomalyco/opencode/pull/64542), [#64544](https://github.com/anomalyco/opencode/pull/64544))
- `webfetch` structured output no longer repeats the `url` and `format` it was called with. ([#64534](https://github.com/anomalyco/opencode/pull/64534))

## v2.3.1 — 2026-11-17

### Highlights

- **Timed-Out Shell Commands Keep Running**: A shell command still running when its timeout expires now moves to the background instead of being killed, so long builds and test runs finish and report back. A foreground `timeout: 0` now means the default 120 seconds. ([#63699](https://github.com/anomalyco/opencode/pull/63699))
- **Compaction Without the Wait**: As a session nears automatic compaction, the summary is now written in the background, so your next prompt doesn't pause for it. Set `compaction.background: false` to turn it off; a background summary that ends up unused still costs tokens. ([#64290](https://github.com/anomalyco/opencode/pull/64290))
- **GPT 6.2 with ChatGPT Sign-In**: GPT 6.2 Sol and GPT 6.2 Astra, plus their fast variants, now show up in the model picker when you sign in with ChatGPT. ([#64508](https://github.com/anomalyco/opencode/pull/64508))
- **Update Plugins from Settings**: Open **Settings › Extensions**, click **Check for updates**, then **Update** on any plugin with a new version. ([#64511](https://github.com/anomalyco/opencode/pull/64511))
- **Comment on Selected Code**: Selecting code in diff and file viewers now just selects it, so you can copy it, and an **Add comment** toolbar appears beside the selection. ([#64410](https://github.com/anomalyco/opencode/pull/64410))

### Core

#### Improvements

- Shell commands still running when their timeout expires now move to the background instead of being killed, in every build. The `shell_timeout_background` flag is gone; configs that still set it keep loading. A foreground `timeout: 0` now uses the default 120 second timeout instead of waiting until the command exits. ([#63699](https://github.com/anomalyco/opencode/pull/63699))
- Background compaction is now on by default: as a session nears automatic compaction, the summary is written in the background so the next prompt doesn't wait for it. Turn it off with `compaction.background: false`; a background summary that is never used still costs tokens. The `experimental.background_compaction` setting is removed. ([#64290](https://github.com/anomalyco/opencode/pull/64290))
- OpenCode again reads `CLAUDE.md` in any directory that has no `AGENTS.md`, and falls back to `~/.claude/CLAUDE.md` when the global `AGENTS.md` is missing. This also applies to instructions found when the agent reads nested files. Set `OPENCODE_DISABLE_CLAUDE_CODE` or `OPENCODE_DISABLE_CLAUDE_CODE_PROMPT` to skip every `CLAUDE.md`. ([#64474](https://github.com/anomalyco/opencode/pull/64474), [#64533](https://github.com/anomalyco/opencode/pull/64533))
- Added GPT 6.2 Sol and GPT 6.2 Astra, plus their fast variants, to the ChatGPT model list. ([#64508](https://github.com/anomalyco/opencode/pull/64508))
- `websearch` now returns a flat list of results, each with its `url`, `title`, `content` and `published` date. ([#64471](https://github.com/anomalyco/opencode/pull/64471))
- Code Mode and plugins get a simpler structured result from `read`: `text` (with `offset`, `lineCount` and `next`), `directory` (entry names) or `media` (a URI instead of base64). What the model sees is unchanged. ([#64361](https://github.com/anomalyco/opencode/pull/64361))
- Code Mode programs can use Node's `Buffer` for encoding and decoding bytes. ([#64365](https://github.com/anomalyco/opencode/pull/64365))
- In Code Mode, `search("issues")` now works as shorthand for `search({ query: "issues" })`. ([#64347](https://github.com/anomalyco/opencode/pull/64347))
- Code Mode tool summaries in the catalog can now be up to 500 characters instead of 120, so the model sees more of each tool's description. ([#64341](https://github.com/anomalyco/opencode/pull/64341))
- The `glob` and `grep` tools now report a malformed filename glob (for example `[`) as an error that names the parameter to fix, instead of returning no results. ([#63960](https://github.com/anomalyco/opencode/pull/63960))
- Server requests that crash now return a 500 with a readable JSON `UnknownError` body instead of an empty one. Storage problems name the cause (for example "Storage is full" or "Storage is read-only"); other crashes include a `ref` you can find in the server log. ([#64022](https://github.com/anomalyco/opencode/pull/64022))
- The shell tool description now tells the model that its session ID is in the `OPENCODE_SESSION_ID` environment variable. ([#63718](https://github.com/anomalyco/opencode/pull/63718))
- Experimental schedules are now automations, behind the `automations` flag (the old `schedules` flag still works). An automation runs on a time, an interval, a cron or a pushed MCP event, and either sends a prompt (to the creating session, another session or a new subagent) or runs a Code Mode program that decides whether to send one. Use `/automation` or the `automation_*` tools. Active or paused plain prompt schedules carry over; schedules with a condition or run limit, and finished ones, are dropped. ([#64160](https://github.com/anomalyco/opencode/pull/64160))

#### Bug fixes

- Fixed finished shell commands leaving zombie processes under `opencode-pty`. The process daemon now cleans each command up when it exits. Background processes started by a successful command (`cmd &`) keep running, and a failed command's leftovers are stopped. ([#64266](https://github.com/anomalyco/opencode/pull/64266), [#64251](https://github.com/anomalyco/opencode/pull/64251))
- Fixed ChatGPT and OpenAI subscription logins losing their sharing-limit safeguards and context caps when a token refresh failed. ([#64470](https://github.com/anomalyco/opencode/pull/64470))
- Fixed Claude Agent models falling back to a 200K context window when Claude Code adds or renames a model. Thanks @Tarquinen. ([#64107](https://github.com/anomalyco/opencode/pull/64107))
- Fixed requests being rejected after switching models mid-session on OpenAI-compatible providers. Models that declare a different reasoning field (such as `reasoning_content`) no longer receive `reasoning_details` from earlier turns. ([#64243](https://github.com/anomalyco/opencode/pull/64243))
- Rejecting a permission request now rejects only the other pending requests from the same step, not every pending request in the session. ([#64343](https://github.com/anomalyco/opencode/pull/64343))
- Fixed a finished subagent being reported to its parent as still running when its answer quoted the "Background work still running" heading. ([#64026](https://github.com/anomalyco/opencode/pull/64026))
- Fixed ACP clients missing turns that a background shell woke after the original turn ended. ([#64262](https://github.com/anomalyco/opencode/pull/64262))
- Reading a small text file now applies the default line and byte limits, so a short file with very many lines is paged instead of returned whole. ([#63810](https://github.com/anomalyco/opencode/pull/63810))
- Paged reads that select a single blank line now return that line instead of an empty result. ([#63809](https://github.com/anomalyco/opencode/pull/63809))
- `read` now rejects `limit: 0` with "Limit must be a positive integer". ([#63808](https://github.com/anomalyco/opencode/pull/63808))
- Text files that start with `BM` are no longer mistaken for BMP images, and only real `GIF87a`/`GIF89a` headers count as GIFs, so these files read as text again. ([#63822](https://github.com/anomalyco/opencode/pull/63822), [#63811](https://github.com/anomalyco/opencode/pull/63811))
- Fixed shell output pages, grep previews, generated titles, read lines and shell output tails splitting emoji and other multi-byte characters, which showed up as `�`. ([#63984](https://github.com/anomalyco/opencode/pull/63984), [#63967](https://github.com/anomalyco/opencode/pull/63967))
- Shell commands using unknown ANSI-C escapes such as `$'\q'` are now read the same way Bash and Zsh read them, so permission rules can match them. ([#64263](https://github.com/anomalyco/opencode/pull/64263))
- Session title search is now case-insensitive for non-ASCII letters, such as Cyrillic and accented text. ([#64259](https://github.com/anomalyco/opencode/pull/64259))
- Fixed `grep` results being dropped when a matching line or path is not valid UTF-8. Thanks @Tarquinen. ([#62249](https://github.com/anomalyco/opencode/pull/62249))
- The `@` file picker now finds files in hidden folders such as `.github/` and dotfiles such as `.env.example` when file search uses ripgrep (the default on Windows and outside git repos). `.git` and gitignored files stay excluded. Thanks @Tarquinen. ([#62577](https://github.com/anomalyco/opencode/pull/62577))
- An unreachable well-known integration source is now skipped instead of dropping every well-known source. Thanks @Tarquinen. ([#62578](https://github.com/anomalyco/opencode/pull/62578))
- A corrupt cached project ID is now ignored instead of being used. Thanks @Tarquinen. ([#62576](https://github.com/anomalyco/opencode/pull/62576))
- Plugin tool renames from `tool.execute.before` now apply to calls inside Code Mode programs, and a renamed call returns the new tool's structured result. ([#63633](https://github.com/anomalyco/opencode/pull/63633), [#64333](https://github.com/anomalyco/opencode/pull/64333))
- In Code Mode, calling a tool that doesn't exist now returns a rejected promise, so `.catch` and `Promise.allSettled` can handle it instead of the whole script failing. ([#64510](https://github.com/anomalyco/opencode/pull/64510))
- A Code Mode program that only logs no longer shows a stray `null` line before its logs. ([#64344](https://github.com/anomalyco/opencode/pull/64344))

### TUI

#### Improvements

- Permission prompts from a subagent, and from that subagent's own subagents, now appear while you view the subagent's session. Prompts also show in front of an open composer. ([#64343](https://github.com/anomalyco/opencode/pull/64343))
- The export dialog under the new designs can save to the system temp directory as well as the project folder. Thanks @Tarquinen. ([#62490](https://github.com/anomalyco/opencode/pull/62490))
- Removed time to first token (ttft) from the assistant message footer. Tokens per second still shows when `session.tps` is on. ([#63759](https://github.com/anomalyco/opencode/pull/63759))

#### Bug fixes

- When another TUI sharing your tabs closes the session you're viewing, closing it here now moves to the neighbouring tab. ([#64261](https://github.com/anomalyco/opencode/pull/64261))
- Fixed broken characters at the edges of the shell output viewer and the inline shell display when output is long. ([#63967](https://github.com/anomalyco/opencode/pull/63967), [#63984](https://github.com/anomalyco/opencode/pull/63984))

### Desktop

#### Improvements

- You can check for and install plugin package updates from **Settings › Extensions**. Use **Check for updates** to look for new versions, then click **Update** on any plugin that has one. ([#64511](https://github.com/anomalyco/opencode/pull/64511), [#64525](https://github.com/anomalyco/opencode/pull/64525))
- Selecting code in diff and file viewers now just selects text, so you can copy it. An **Add comment** toolbar appears next to the selection to comment on those lines; line numbers and the gutter `+` still start a comment directly. ([#64410](https://github.com/anomalyco/opencode/pull/64410))
- Cmd+F (Ctrl+F) now finds text in Markdown, Mermaid, CSV and HTML previews in the side panel, using the same find bar as the code view. ([#63663](https://github.com/anomalyco/opencode/pull/63663))
- Disconnecting a provider or removing an account in **Settings → Providers** now asks for confirmation first. Disconnecting OpenCode Console says how many providers will stop working. ([#64212](https://github.com/anomalyco/opencode/pull/64212))
- The model picker's variant flyout now follows the keyboard: it opens beside the highlighted row, `→` enters it to pick a variant or toggle Favorite, and `←` or `Escape` goes back. A model's Console budget and reset time now show in the flyout. ([#64409](https://github.com/anomalyco/opencode/pull/64409), [#64423](https://github.com/anomalyco/opencode/pull/64423))
- When **New worktree** is selected for a new session, the composer shows the base branch (`from dev ▾`). Click it to pick another base; the choice applies immediately, and **Use main checkout** switches back. ([#64228](https://github.com/anomalyco/opencode/pull/64228))
- Redesigned the folder picker for remote servers, with a path bar, up to three recent-project pills plus a **More projects** menu, and a search box that shows the selected folder. ([#64241](https://github.com/anomalyco/opencode/pull/64241))
- ` ```latex ` and ` ```math ` code fences now render as display math once complete. ([#64380](https://github.com/anomalyco/opencode/pull/64380))
- The new icon set is now the default, and the **New icons** experiment has been removed. ([#64466](https://github.com/anomalyco/opencode/pull/64466), [#64451](https://github.com/anomalyco/opencode/pull/64451))
- The copy button under assistant messages is now always visible. Message metadata still appears on hover. ([#64478](https://github.com/anomalyco/opencode/pull/64478))
- Text files opened in side-panel tabs now have the same copy and download actions as other files. ([#64463](https://github.com/anomalyco/opencode/pull/64463))
- **Manage models** now shows every provider as a card with a `⋯` menu, whether or not you're signed in to OpenCode Console. ([#64235](https://github.com/anomalyco/opencode/pull/64235))
- The connect provider dialog has a cleaner layout for every sign-in step: breadcrumbs, method icons, full-width device codes, and a "Signing in from another device?" row for pasting a redirect URL. ([#63829](https://github.com/anomalyco/opencode/pull/63829))
- **Collapse long messages** is no longer experimental. It is now a setting under **Timeline** preferences. ([#64441](https://github.com/anomalyco/opencode/pull/64441))
- Settings now opens on your client preferences, which are listed first, pairing is grouped with Servers, and there's a **Help & feedback** link. ([#64440](https://github.com/anomalyco/opencode/pull/64440), [#64220](https://github.com/anomalyco/opencode/pull/64220))
- Automatic compactions now always show as a single quiet divider; manual and failed compactions still show the full record. ([#64290](https://github.com/anomalyco/opencode/pull/64290))
- Pairing QR codes can carry a server name, which becomes the paired server's default name. ([#64139](https://github.com/anomalyco/opencode/pull/64139))
- Image attachment thumbnails are larger, with a 3:2 crop, and a failed image no longer moves the message below it when retried. ([#64215](https://github.com/anomalyco/opencode/pull/64215))
- The Hex voice tip no longer appears when Hex is already installed, its copy now says what Hex is, and tips wait an hour after first launch before the first one shows. ([#64130](https://github.com/anomalyco/opencode/pull/64130), [#64131](https://github.com/anomalyco/opencode/pull/64131), [#63974](https://github.com/anomalyco/opencode/pull/63974), [#63760](https://github.com/anomalyco/opencode/pull/63760))
- Added missing translations for every non-English language, about 920 strings each. ([#64205](https://github.com/anomalyco/opencode/pull/64205))

#### Bug fixes

- Fixed the desktop app failing to start when `drafts.sqlite` was a symlink to or copy of the CLI's `opencode.db`. The desktop now moves that file aside and creates its own, leaving the CLI database untouched. ([#64203](https://github.com/anomalyco/opencode/pull/64203))
- Switching session tabs with a keyboard shortcut now focuses the composer. ([#64418](https://github.com/anomalyco/opencode/pull/64418))
- Long prompts now stay folded while a new session is being created. ([#64452](https://github.com/anomalyco/opencode/pull/64452))
- On macOS, the browser pane stays live while you resize panels instead of showing a still image. ([#64443](https://github.com/anomalyco/opencode/pull/64443))
- Submenus now open one at a time and swap without blinking, and stay open while you move the pointer across other items to reach them. ([#63739](https://github.com/anomalyco/opencode/pull/63739))
- Pressing a button now dismisses its tooltip until you hover it again, and copy buttons show "Copied" for two seconds, including in the `/btw` panel. ([#63834](https://github.com/anomalyco/opencode/pull/63834))
- Dialogs now use consistent sizes, corner radius and row styles across the command palette, session search, model picker, location picker and other lists. ([#63432](https://github.com/anomalyco/opencode/pull/63432), [#64216](https://github.com/anomalyco/opencode/pull/64216), [#64206](https://github.com/anomalyco/opencode/pull/64206))
- Sessions on OpenCode Go no longer show a $0.00 cost. ([#63744](https://github.com/anomalyco/opencode/pull/63744))
- **Use main checkout** now stays on one line in the branch picker, and wrapped question descriptions have better spacing. ([#64450](https://github.com/anomalyco/opencode/pull/64450), [#64446](https://github.com/anomalyco/opencode/pull/64446))
- Restyled the **Timeline detail** slider and visibility buttons in settings so they read as clickable. ([#64186](https://github.com/anomalyco/opencode/pull/64186))
- Polished small details: animated counts no longer look faded at rest, the sidebar resize pill is hidden, the sidebar peek insets match, subagent breadcrumbs show a hover background, and screen readers name the redirect URL field after its label only. ([#64155](https://github.com/anomalyco/opencode/pull/64155), [#64219](https://github.com/anomalyco/opencode/pull/64219), [#64192](https://github.com/anomalyco/opencode/pull/64192), [#63742](https://github.com/anomalyco/opencode/pull/63742), [#63885](https://github.com/anomalyco/opencode/pull/63885))

### SDK

#### Improvements

- Unhandled server errors now return a JSON `UnknownError` body (`message` and `ref`) with status 500 instead of an empty body. ([#64022](https://github.com/anomalyco/opencode/pull/64022))
- Experimental automation endpoints replace the schedule endpoints: `/api/experimental/automation` and `client.experimental.automation.*` (`create`, `list`, `get`, `pause`, `resume`, `delete`). `/api/experimental/schedule` and `client.experimental.schedule.*` are removed. ([#64160](https://github.com/anomalyco/opencode/pull/64160))
- Config adds `compaction.background`; `experimental.background_compaction` and the `shell_timeout_background` flag are removed. ([#64290](https://github.com/anomalyco/opencode/pull/64290), [#63699](https://github.com/anomalyco/opencode/pull/63699))

#### Bug fixes

- Apps embedding the SDK with an in-memory database no longer import the user's legacy `auth.json` credentials. Only a database file opened by path imports them. ([#63716](https://github.com/anomalyco/opencode/pull/63716))

### Extensions

#### Improvements

- Each tool call inside a Code Mode program now has its own call ID in plugin hooks and traces. Its permission requests still show on the `execute` call's row. ([#64324](https://github.com/anomalyco/opencode/pull/64324))
- Plugin `SessionIdleBackground` items can now be `{ kind: "codemode", sessionID, jobID }`, and GUI plugin `BridgeLayout` accepts an optional `clip` rectangle. ([#64343](https://github.com/anomalyco/opencode/pull/64343), [#63819](https://github.com/anomalyco/opencode/pull/63819))

#### Bug fixes

- The browser extension's URL bar action buttons are now spaced 6px apart. ([#64214](https://github.com/anomalyco/opencode/pull/64214))

## v2.3.0 — 2026-11-13

### Highlights

- **Background Subagents by Default**: Subagents now return immediately, continue in the background, and report back whenever they become idle. You can keep working in the parent session while multiple subagents run concurrently. ([#63382](https://github.com/anomalyco/opencode/pull/63382))
- **Quieter Transcripts by Default**: The TUI now summarizes each run of tool calls and thoughts into one collapsible activity row, so the answer is easier to follow. To see every step again, set **Verbosity** to `medium` or `high` in settings, or set `session.verbosity` in your TUI config; an existing setting is kept. ([#63207](https://github.com/anomalyco/opencode/pull/63207))
- **Jump to an Earlier Prompt**: In the desktop app, open **Jump to message** from the command palette or press `Cmd+Alt+G` (`Ctrl+Alt+G` on Windows and Linux) to search prompts across the current session and jump directly to one. ([#63585](https://github.com/anomalyco/opencode/pull/63585))

### Core

#### Improvements

- Subagents now always run in the background, return their session ID immediately, and report results to their parent whenever they become idle. ([#63382](https://github.com/anomalyco/opencode/pull/63382))
- Added experimental support for MCP events, behind the `mcp_events` flag. ([#63254](https://github.com/anomalyco/opencode/pull/63254), [#63261](https://github.com/anomalyco/opencode/pull/63261), [#63269](https://github.com/anomalyco/opencode/pull/63269))
- Shell commands now survive server handoffs and keep their output when interrupted.
- Added experimental support for moving a shell command to the background when its timeout expires, behind the `shell_timeout_background` flag. With the flag on, an explicit timeout on a background command stops it. ([#63024](https://github.com/anomalyco/opencode/pull/63024), [#63703](https://github.com/anomalyco/opencode/pull/63703))
- Local Windows shell commands now run through the process daemon.
- Added support for freeform tool input on compatible models.
- Added LM Studio decision-model support.
- Agents are now told when their session is a fork. Thanks @hasta84. ([#63235](https://github.com/anomalyco/opencode/pull/63235))
- Tool output truncation now keeps the beginning of the output and preserves a usable preview if the full output cannot be saved.
- Tail reads no longer load the entire file into memory.
- Providers can present a client certificate for gateways that require mutual TLS. Set `settings.tls` with `cert`, `key` and an optional `passphrase` on the provider; values accept `{file:}` and `{env:}` like `apiKey`. ([#61832](https://github.com/anomalyco/opencode/pull/61832))
- When a subagent goes idle while its own background work is still running, its report to the parent now says it is still running, so the parent waits for the final report instead of treating the partial answer as done. ([#63675](https://github.com/anomalyco/opencode/pull/63675))
- Code Mode gets simpler structured results from file and skill tools: `write` and `edit` return their confirmation as a string, `patch` returns an empty result, and `skill` returns the skill's directory and content. ([#63616](https://github.com/anomalyco/opencode/pull/63616), [#63635](https://github.com/anomalyco/opencode/pull/63635), [#63618](https://github.com/anomalyco/opencode/pull/63618), [#63623](https://github.com/anomalyco/opencode/pull/63623))

#### Bug fixes

- Fixed case-only file renames in patches on case-insensitive filesystems.
- Fixed stale thinking being retained after Claude Agent prompts or tools change.
- Fixed directly driven child sessions not resuming after a restart.
- Fixed plugin replacement stopping when cleanup of an earlier plugin fails.
- Fixed MCP OAuth refreshes and localhost redirects when a server rewrites `127.0.0.1`.
- Fixed saved API keys being omitted from local-model discovery.
- Local model discovery (Ollama, LM Studio, vLLM) waits up to 15 seconds per request instead of 1, so remote or tunnelled endpoints list their models, and a slow endpoint no longer delays other endpoints or config reloads. ([#63700](https://github.com/anomalyco/opencode/pull/63700))
- In Code Mode, calling a namespace as if it were a tool now suggests up to three real tools under it. ([#63697](https://github.com/anomalyco/opencode/pull/63697))
- Fixed retryable provider streams losing completed work when interrupted.
- Fixed GitHub Copilot requests using the wrong endpoint before models finish loading.
- Fixed exhausted request rate limits being treated as terminal. Thanks @Kyle-j-bush. ([#59816](https://github.com/anomalyco/opencode/pull/59816))
- Fixed LM Studio models with a null context length and accepted decision-type models. Thanks @tomzhu1024. ([#56214](https://github.com/anomalyco/opencode/pull/56214))

### TUI

#### Improvements

- Transcript verbosity now defaults to `low`, which summarizes each run of tools and thoughts into one activity row. A `session.verbosity` you already set is kept. ([#63207](https://github.com/anomalyco/opencode/pull/63207))
- Session IDs found in messages can now be opened directly.
- Activity tabs are clickable and open the correct view.
- Shell mode has its own prompt color under the new designs.

#### Bug fixes

- Restored pasted text when undo brings back its placeholder.
- Restored the live draft after browsing prompt history.
- Fixed copying a paste from within the prompt selection.
- Preserved the Mini composer caret when closing the command palette.
- Prevented image bytes from being retained in transcript storage when image previews are disabled.
- Fixed paste-chip contrast across light and dark themes.
- Fixed plugin-provided themes updating live.
- Session lists now open at the top rather than at the current session.
- Mini scrollback now shows the subagent card instead of obsolete launch instructions.

### Desktop

#### Improvements

- Added **Jump to message** to the command palette with `Cmd+Alt+G` / `Ctrl+Alt+G`, including prompts not yet loaded in the timeline. Thanks @usrnk1. ([#63585](https://github.com/anomalyco/opencode/pull/63585))
- Added the experimental **Recent** sessions sidebar, with cross-server recency, local pins, reordering, and standard session-row actions.
- Recent sessions are limited to the last seven days and 30 rows, and can be hidden or muted.
- Added an experimental customizable sessions sidebar.
- Mermaid diagrams can now be maximized for zooming and panning. ([#59250](https://github.com/anomalyco/opencode/pull/59250))
- Added `Alt+Enter` to place a follow-up first in the queue and `Mod+Enter` to steer the next queued prompt.
- Holding the modifier key now shows tab shortcut numbers.
- Each server’s terminal shell can be selected from its menu.
- Added a free-limit panel in place of the composer when applicable.
- Session IDs are easier to find and copy.

#### Bug fixes

- Recent sessions now keep stable recency ordering through list reloads, renames, and completed runs.
- Fixed browser panes not retrying after server plugins finish loading.
- Fixed mention suggestions being recreated while typing.
- Fixed SSH prompts failing to advance or close after connection.
- Fixed pasted provider-auth redirect URLs being rejected.
- Restored message footers in the New timeline.
- Fixed links whose labels contain inline code.
- Fixed the desktop main process freezing while probing the login-shell environment.
- Fixed the drag region after changing layout direction.
- Fixed vertical-tab previews snapping to the wrong tab.
- Fixed the file-tree sidebar opening animation.
- Fixed pairing QR-code contrast in light themes. Thanks @ssskay. ([#63220](https://github.com/anomalyco/opencode/pull/63220))
- Fixed activity-tab navigation and click handling. Thanks @OpeOginni. ([#60168](https://github.com/anomalyco/opencode/pull/60168))

### SDK

#### Improvements

- Event subscriptions can now receive `experimental.mcp.event` events from MCP event subscriptions.
- Model capability schemas now advertise supported freeform tool-input formats.
- Session throughput is now measured from the first streamed token.
- Session creation documentation now clarifies the `parentID` field.

### Extensions

#### Improvements

- Promise-based tools can cooperatively stop through `ToolContext.signal`.
- Added the experimental `session.fork` hook.
- Promise plugin cleanup failures no longer prevent subsequent plugin replacements.
- `@opencode/plugin/effect` now exports `Tool`, so an `execute.before` hook can reject a call with `Tool.Error` without importing `@opencode/schema/tool`. ([#63698](https://github.com/anomalyco/opencode/pull/63698))

## v2.2.7 — 2026-11-10

### Highlights

- **GitHub Copilot Auto**: Pick **Auto** in the model picker when your Copilot account has an Auto pool, and Copilot's router chooses the model for each session at the Auto discount. If routing fails, OpenCode falls back to the account's default chat model. ([#62997](https://github.com/anomalyco/opencode/pull/62997))
- **Side Panel Tab Shortcuts**: Right-click a side panel tab and choose **Close tabs to the right**. `⌘W` now closes side panel tabs wherever focus is, `⌥⌘W` or `Ctrl+Alt+W` always closes the session tab, and `⌘⇧T` reopens the last closed tab of either kind where it was. ([#62922](https://github.com/anomalyco/opencode/pull/62922))
- **Mark Sessions Read or Unread**: Open the menu on a tab, Home row, project row or inbox card and choose **Mark as unread** to keep its dot until you next visit. ([#62889](https://github.com/anomalyco/opencode/pull/62889))

### Breaking changes

#### `@opencode/ai`: `ImageResponse.image` is removed

This affects code that imports `@opencode/ai` directly. Read `response.images[0]` instead of `response.image`. ([#63011](https://github.com/anomalyco/opencode/pull/63011))

#### SDK: fewer endpoints wait for plugins to load

On a Location that is still loading plugins, `agent.list` returns the agents loaded so far, and `integration.list`, `usage.limits`, `vcs.init`, `rpc.call` and `artifact.*` no longer wait up to 5 seconds. Entries and actions that a plugin provides appear when it finishes loading, so refresh on the matching `*.updated` event. Model, provider, `generate.*`, `voice.*` and `websearch.query` endpoints still wait. ([#62796](https://github.com/anomalyco/opencode/pull/62796), [#63040](https://github.com/anomalyco/opencode/pull/63040))

### Core

#### Improvements

- **MCP Logins Stay Signed In**: Remote MCP servers that rotate refresh tokens no longer sign you out when several clients refresh at once or the token endpoint fails for a moment. ([#62827](https://github.com/anomalyco/opencode/pull/62827), [#63012](https://github.com/anomalyco/opencode/pull/63012))
- `read` accepts a negative `offset` to read from the end of a file, such as `-50` for the last 50 lines. An offset past the end returns the last lines and the file's line count instead of failing. ([#62147](https://github.com/anomalyco/opencode/pull/62147))
- When `read` can't find a file, it suggests close names: different capitalization, another extension, a small typo, or the matching path inside the project. ([#62147](https://github.com/anomalyco/opencode/pull/62147))
- Shell results end with `Exit code: N`. Commands killed by a signal show the signal name, and timeouts say how long they waited and suggest a larger timeout. ([#62141](https://github.com/anomalyco/opencode/pull/62141))
- Prompt cache warming times its pings from the model's `cache.ttl` by default (`interval: "auto"`), or every 4 minutes without a TTL. Models whose cache outlasts the warming `duration` are no longer pinged. ([#62831](https://github.com/anomalyco/opencode/pull/62831))
- When MCP servers connect, disconnect or change tools, Code Mode sends the model a short list of what changed instead of the whole tool catalog. ([#62176](https://github.com/anomalyco/opencode/pull/62176))

#### Bug fixes

- GitHub Copilot session costs use the amount Copilot charged instead of the catalog estimate, and content-filter errors name the filter that blocked the response. ([#62034](https://github.com/anomalyco/opencode/pull/62034))
- GitHub Copilot picks up a new API endpoint after a plan change on its next model refresh, so you no longer have to sign in again. ([#62171](https://github.com/anomalyco/opencode/pull/62171))
- Remote MCP servers that rotate refresh tokens no longer log you out when the TUI, desktop app, background service or several projects refresh the same login at once. ([#62827](https://github.com/anomalyco/opencode/pull/62827))
- A temporary failure while refreshing an MCP OAuth token keeps your login for the next try instead of marking the server `needs_auth`. ([#63012](https://github.com/anomalyco/opencode/pull/63012))
- MCP tool calls no longer fail when the server's result doesn't match the tool's own output schema, so completed actions aren't reported as failed. ([#61254](https://github.com/anomalyco/opencode/pull/61254))
- MCP prompts stay available when refreshing a server's prompt list fails. ([#62266](https://github.com/anomalyco/opencode/pull/62266))
- With `background_compaction` on, a background summary no longer stops a running Claude Agent session mid tool call. ([#63025](https://github.com/anomalyco/opencode/pull/63025))
- After `opencode auth logout` on a `.well-known` integration, its remote providers and policies stop applying until you log back in. ([#62760](https://github.com/anomalyco/opencode/pull/62760))
- OpenCode Console workspace policies still apply when Console's instructions or skills fail to load. ([#62702](https://github.com/anomalyco/opencode/pull/62702))
- Cloudflare AI Gateway providers set up with only `gatewayApiKey` now send that key. ([#62574](https://github.com/anomalyco/opencode/pull/62574))
- A v1 model override that sets only some capabilities no longer resets the others, so catalog capabilities like PDF input are kept. ([#62573](https://github.com/anomalyco/opencode/pull/62573))
- A v1 provider config that sets both `api` and `options.baseURL` keeps `options.baseURL`. ([#62570](https://github.com/anomalyco/opencode/pull/62570))
- Legacy model references with an inline variant, such as `"openai/gpt-5#high"`, keep the variant. ([#62254](https://github.com/anomalyco/opencode/pull/62254))
- A fresh install imports saved provider credentials from the legacy `auth.json`, and skips an invalid one with a warning instead of stopping setup. ([#62568](https://github.com/anomalyco/opencode/pull/62568))
- Cache warming stops for a session when a ping rebuilds the cache instead of reading it, counts its interval from when a request was sent, and no longer pings during compaction or after the session is deleted. ([#62926](https://github.com/anomalyco/opencode/pull/62926), [#62941](https://github.com/anomalyco/opencode/pull/62941), [#62972](https://github.com/anomalyco/opencode/pull/62972))
- Tokens and cost from `session.generate` requests, including cache warming pings, count toward the session's totals. ([#63006](https://github.com/anomalyco/opencode/pull/63006))
- Under zsh, a glob that matches nothing, like `rm *.tmp`, is passed through as bash does instead of stopping the command. ([#62141](https://github.com/anomalyco/opencode/pull/62141))
- Truncated shell output that starts mid-line drops the partial first line, so the "showing lines X–Y" notice is exact. ([#62141](https://github.com/anomalyco/opencode/pull/62141))
- On Windows, multi-line commands no longer lose everything after the first line with PowerShell 7 from the Microsoft Store. ([#62522](https://github.com/anomalyco/opencode/pull/62522))
- `read` no longer cuts an emoji in half when it shortens a long line. ([#62575](https://github.com/anomalyco/opencode/pull/62575))
- Generated session titles no longer include the model's commentary. Thanks [@shanebishop1](https://github.com/shanebishop1). ([#62267](https://github.com/anomalyco/opencode/pull/62267))
- Markdown agents whose `description` starts with a bracketed tag, like `[Beta] Reviews code`, now load. ([#62250](https://github.com/anomalyco/opencode/pull/62250))
- Markdown agent and command files that fail to load log a warning with the file path and frontmatter error. ([#62464](https://github.com/anomalyco/opencode/pull/62464), [#62251](https://github.com/anomalyco/opencode/pull/62251))
- Markdown agent discovery skips `node_modules`. ([#62571](https://github.com/anomalyco/opencode/pull/62571))
- Failed plugin installs from git show git's own error instead of "An unknown git error occurred". ([#62261](https://github.com/anomalyco/opencode/pull/62261))

### TUI

#### Improvements

- The update and confirm dialogs have buttons you can move between with `←`/`→` and `Tab`/`Shift+Tab`. ([#62906](https://github.com/anomalyco/opencode/pull/62906))
- The model picker no longer has a **Usage** action; use `/usage` instead. ([#62927](https://github.com/anomalyco/opencode/pull/62927))

#### Bug fixes

- Session exports are saved in the current working directory instead of the system temp folder. ([#62253](https://github.com/anomalyco/opencode/pull/62253))
- Typing a child session's exact ID in the open-session menu lists that session. ([#62262](https://github.com/anomalyco/opencode/pull/62262))
- The TUI follows the terminal's current light or dark mode instead of a cached palette. ([#62248](https://github.com/anomalyco/opencode/pull/62248))

### Desktop

#### Improvements

- Right-click a side panel tab to **Close tabs to the right**. `⌘W` closes side panel tabs wherever focus is, the new **Close session tab** command (`⌥⌘W` or `Ctrl+Alt+W`) always closes the session tab, and `⌘⇧T` reopens the last closed side panel or session tab where it was. ([#62922](https://github.com/anomalyco/opencode/pull/62922))
- Added **Mark as read** and **Mark as unread** to the menus for tabs, Home rows, project rows and inbox cards, and **Rename** to inbox cards. ([#62889](https://github.com/anomalyco/opencode/pull/62889))
- The answer you pick in the question dock shows as a raised card. ([#62896](https://github.com/anomalyco/opencode/pull/62896))
- Inline rename and custom-answer fields no longer show a focus border. ([#62919](https://github.com/anomalyco/opencode/pull/62919))

#### Bug fixes

- On Windows and Linux, `Ctrl+Shift+R` toggles the review panel again instead of reloading the window. ([#62567](https://github.com/anomalyco/opencode/pull/62567))
- Closing the last side panel tab slides the panel shut. ([#62758](https://github.com/anomalyco/opencode/pull/62758))
- Selects, menus, tooltips and toasts opened from a dialog are reachable by screen readers. ([#62913](https://github.com/anomalyco/opencode/pull/62913))
- An error appears when a path can't be opened in its default app. ([#62572](https://github.com/anomalyco/opencode/pull/62572))
- Cut, Copy, Paste and Select All in the right-click menu follow the app language. ([#62252](https://github.com/anomalyco/opencode/pull/62252))
- Ukrainian tool titles use nouns. ([#62263](https://github.com/anomalyco/opencode/pull/62263))
- Scrolling titlebar search results no longer jumps back when late results arrive, the inbox no longer announces already-running sessions as working on load, and the quote toolbar comes back after `Escape`. ([#62597](https://github.com/anomalyco/opencode/pull/62597))

### SDK

#### Improvements

- `session.generate` returns `tokens` and `cost` along with `text`. ([#62835](https://github.com/anomalyco/opencode/pull/62835))
- `credential.updated` includes the `integrationID` and `credentialID` of the login that changed. ([#62762](https://github.com/anomalyco/opencode/pull/62762))
- Predicate questions in `client.experimental.generate.decisions` accept optional `criteria: { true?, false? }`. ([#62819](https://github.com/anomalyco/opencode/pull/62819))

### Extensions

#### Improvements

- ACP clients can redirect a running turn with the `_session/steering` extension, advertised as `_meta.steering.supported` in `initialize`. Thanks [@smagnuso](https://github.com/smagnuso). ([#54394](https://github.com/anomalyco/opencode/pull/54394))

## v2.2.6 — 2026-11-06

### Highlights

- **Shared MCP Connections**: Turn on pooling for an MCP server to share one connection across projects with the same setup, so you run fewer processes and start faster. ([#61185](https://github.com/anomalyco/opencode/pull/61185))
- **GUI Plugin Themes and New Slots**: GUI plugins can now add color themes, render or add actions to code blocks, and use native settings and menu components. ([#61485](https://github.com/anomalyco/opencode/pull/61485), [#61533](https://github.com/anomalyco/opencode/pull/61533), [#61527](https://github.com/anomalyco/opencode/pull/61527), [#61509](https://github.com/anomalyco/opencode/pull/61509))
- **Mobile Composer Dock**: On phones and tablets, composer actions now sit in a touch dock above the keyboard with larger buttons. ([#61773](https://github.com/anomalyco/opencode/pull/61773))
- **Scripted Runs in Worktrees**: Run `opencode run -w` to start the session in a new git worktree, or `--worktree=<name>` to name it. ([#60712](https://github.com/anomalyco/opencode/pull/60712))
- **Automatically Archived Runs**: Add `--archived` to `opencode run` to keep scripted and CI sessions out of your inbox and session lists. ([#61270](https://github.com/anomalyco/opencode/pull/61270))

### Core

#### Improvements

- Added opt-in MCP connection sharing through `pool: true`. ([#61185](https://github.com/anomalyco/opencode/pull/61185))
- Added `opencode run --archived`, which creates the session already archived so scripted and CI runs stay out of the inbox, home, and session lists. Archived sessions are also hidden from the TUI session list and skipped by `--continue`. ([#61270](https://github.com/anomalyco/opencode/pull/61270))
- Added `opencode run --worktree` (`-w`), which starts the session in a new git worktree. Use `--worktree=<name>` to choose the worktree name. It cannot be combined with `--continue` or `--session`. ([#60712](https://github.com/anomalyco/opencode/pull/60712))
- Added provider- and model-specific session warming settings, including an `interval: "auto"` mode based on cache TTL. ([#60025](https://github.com/anomalyco/opencode/pull/60025), [#60969](https://github.com/anomalyco/opencode/pull/60969))
- Added the `websearch.use` policy action and switches for enabling all feature flags with `OPENCODE_FLAGS=all` or `experimental.all_flags`. ([#61557](https://github.com/anomalyco/opencode/pull/61557), [#61826](https://github.com/anomalyco/opencode/pull/61826))
- Added an experimental bytecode VM for Code Mode. It is off by default; turn it on with `experimental.codemode_vm: true` or `OPENCODE_FLAGS=codemode_vm`. ([#62358](https://github.com/anomalyco/opencode/pull/62358))
- Added support for Microsoft Store installations of PowerShell 7 on Windows. ([#61952](https://github.com/anomalyco/opencode/pull/61952))
- Added Azure Messages support for Foundry Claude models. ([#60934](https://github.com/anomalyco/opencode/pull/60934))

#### Bug fixes

- `opencode run` now waits for the background shell commands, subagents, and image jobs that its prompt started, then lets the model respond to their results before it exits. While it waits, it prints `waiting for N background job(s)` (a `background_wait` event with `--format json`). There is no time limit: a job that never exits, such as a dev server or file watcher, keeps the run open until you press Ctrl+C or send SIGTERM, so set a timeout on CI jobs. ([#60699](https://github.com/anomalyco/opencode/pull/60699), [#61911](https://github.com/anomalyco/opencode/pull/61911))
- Reworked noninteractive `opencode run` execution so arguments, cancellation, compiled WebSocket upgrades, and service shutdown complete reliably. SIGTERM now cancels the session and its background jobs and exits with code 143. ([#61911](https://github.com/anomalyco/opencode/pull/61911), [#61721](https://github.com/anomalyco/opencode/pull/61721), [#61518](https://github.com/anomalyco/opencode/pull/61518), [#61564](https://github.com/anomalyco/opencode/pull/61564))
- Serve file reads and media from the server API as sandboxed downloads, and refuse cross-site browser navigations and requests from disallowed origins to `/api/*`, so a file in your project cannot run scripts on the server's origin. ([#62422](https://github.com/anomalyco/opencode/pull/62422))
- Webfetch and Code Mode `fetch` now reject URLs that contain credentials and ignore the `#fragment` when matching permission rules, and Code Mode `fetch` checks every redirect against your webfetch rules. ([#60502](https://github.com/anomalyco/opencode/pull/60502), [#61701](https://github.com/anomalyco/opencode/pull/61701), [#62373](https://github.com/anomalyco/opencode/pull/62373))
- Ask for `external_directory` permission before `session_move` leaves the current project. ([#62204](https://github.com/anomalyco/opencode/pull/62204))
- Wait up to 2 seconds for MCP servers that are still connecting before a model call, so tools from servers that connect quickly reach the first prompt and `opencode run`. Also expand `~` in local MCP working directories, handle legacy stdio servers, and send `logo_uri` during dynamic registration. ([#60490](https://github.com/anomalyco/opencode/pull/60490), [#61496](https://github.com/anomalyco/opencode/pull/61496), [#61817](https://github.com/anomalyco/opencode/pull/61817), [#59031](https://github.com/anomalyco/opencode/pull/59031))
- Time out OpenCode Console config requests after 5 seconds, so startup no longer hangs when the Console accepts the connection but never answers. ([#62404](https://github.com/anomalyco/opencode/pull/62404))
- Retry provider requests while their host is unreachable and recover prematurely ended Cohere streams. ([#61880](https://github.com/anomalyco/opencode/pull/61880), [#61184](https://github.com/anomalyco/opencode/pull/61184))
- Keep legacy custom providers whose models set only part of `limit`, such as only `limit.context`, instead of dropping the whole provider without an error. Thanks @Tarquinen. ([#62240](https://github.com/anomalyco/opencode/pull/62240))
- `opencode acp` now removes a session that a client creates with `session/new` and closes without prompting, so IDE integrations no longer leave empty sessions behind. ([#62189](https://github.com/anomalyco/opencode/pull/62189))
- Prevent repeated zsh `q` flags from freezing shell permission scanning. Thanks @yangguan-xue. ([#60791](https://github.com/anomalyco/opencode/pull/60791))
- Allow npm upgrade install scripts again. Thanks @renatomoselli. ([#51554](https://github.com/anomalyco/opencode/pull/51554))

### TUI

#### Improvements

- Added **Scroll on send** in Settings. Choose **Keep** (`session.submit_scroll: "keep"`) to retain your reading position after submitting a prompt. ([#61460](https://github.com/anomalyco/opencode/pull/61460))

#### Bug fixes

- Allow Ctrl+Z to suspend OpenCode while a form or dialog is open. ([#62118](https://github.com/anomalyco/opencode/pull/62118))
- Keep focus on an open dialog when a question arrives and contain plugin dialogs that throw during rendering. ([#60365](https://github.com/anomalyco/opencode/pull/60365), [#62110](https://github.com/anomalyco/opencode/pull/62110))
- Show an error when Ctrl+V cannot read the clipboard. Thanks @jimmyallinai. ([#61094](https://github.com/anomalyco/opencode/pull/61094))
- Prevent session titles containing newlines from crashing the TUI. Thanks @vishalshekhar. ([#57523](https://github.com/anomalyco/opencode/pull/57523))
- Improved message spacing and prevented older history from flashing while scrolling. ([#62104](https://github.com/anomalyco/opencode/pull/62104), [#59236](https://github.com/anomalyco/opencode/pull/59236))
- Jump to the first or last message with Home, End, and Ctrl+G in subagent sessions. Thanks @ricky9408. ([#60817](https://github.com/anomalyco/opencode/pull/60817))
- Keypad Home, End, Page Up, and Page Down now navigate the transcript like the main keys in terminals that use the kitty keyboard protocol. Thanks @argszero. ([#59770](https://github.com/anomalyco/opencode/pull/59770))
- `opencode mini` now uses the agent colors from your config. Thanks @ferdinandyb. ([#62067](https://github.com/anomalyco/opencode/pull/62067))
- Return to the `/mcp` list after signing in to an MCP server, with that server still selected. Thanks @Tarquinen. ([#62245](https://github.com/anomalyco/opencode/pull/62245))
- Allow favoriting models with Ctrl+F in `/models` when they come from a provider declared in config or an add-on instead of a saved connection. Thanks @Tarquinen. ([#62244](https://github.com/anomalyco/opencode/pull/62244))

### Desktop

#### Improvements

- Added a mobile composer dock for touch devices, with 44px action targets and predictable multiline input. ([#61773](https://github.com/anomalyco/opencode/pull/61773))
- Added close-other-tabs and close-tabs-after actions to the tab menu. ([#61631](https://github.com/anomalyco/opencode/pull/61631))
- Added unread-session grouping in Inbox and failed-run indicators on tabs. ([#61691](https://github.com/anomalyco/opencode/pull/61691), [#62077](https://github.com/anomalyco/opencode/pull/62077))
- MCP sign-in now accepts a pasted redirect URL when automatic redirection is unavailable. ([#61706](https://github.com/anomalyco/opencode/pull/61706))
- Markdown file previews now display frontmatter as a properties list. ([#60333](https://github.com/anomalyco/opencode/pull/60333))
- The command palette shows a date instead of "Xd ago" for sessions 7 or more days old. Hover the time to see the full date and time. ([#62314](https://github.com/anomalyco/opencode/pull/62314))
- Prompt history now keeps up to 200 prompts. Past the newest 100, only prompts without attachments are kept. ([#62313](https://github.com/anomalyco/opencode/pull/62313))

#### Bug fixes

- Improved prompt submission and timeline behavior during loading, reconnects, retries, scrolling, compaction, and optimistic delivery. ([#62025](https://github.com/anomalyco/opencode/pull/62025), [#62037](https://github.com/anomalyco/opencode/pull/62037), [#61932](https://github.com/anomalyco/opencode/pull/61932), [#62151](https://github.com/anomalyco/opencode/pull/62151))
- Surface loading and offline failures in review previews, file search, details, Word pages, and review diffs instead of showing empty or clean results. ([#62114](https://github.com/anomalyco/opencode/pull/62114), [#61862](https://github.com/anomalyco/opencode/pull/61862))
- Fixed provider connection, MCP sign-in, settings, and plugin loading flows that could become stuck after failures. ([#62102](https://github.com/anomalyco/opencode/pull/62102), [#61917](https://github.com/anomalyco/opencode/pull/61917), [#61580](https://github.com/anomalyco/opencode/pull/61580))
- Preserve drafts, focus, caret position, queued prompts, and selected terminal tabs across failed or concurrent transitions. ([#61579](https://github.com/anomalyco/opencode/pull/61579), [#61969](https://github.com/anomalyco/opencode/pull/61969), [#61852](https://github.com/anomalyco/opencode/pull/61852))
- Restart plugins after failed update handoffs and recover the renderer, storage, event stream, and background-service connection from transient failures. ([#61649](https://github.com/anomalyco/opencode/pull/61649), [#61908](https://github.com/anomalyco/opencode/pull/61908), [#61804](https://github.com/anomalyco/opencode/pull/61804), [#61748](https://github.com/anomalyco/opencode/pull/61748))
- Corrected V2 file labels and mention syntax. Thanks @velmet and @cheapredwine. ([#55677](https://github.com/anomalyco/opencode/pull/55677), [#60737](https://github.com/anomalyco/opencode/pull/60737))
- Attach only the `@mentions` in a line comment that match an existing file or folder, so a comment such as `Check @here` no longer fails the send. Render partial diffs in the review pane when it shows all lines, instead of a blank pane. Thanks @Tarquinen. ([#62242](https://github.com/anomalyco/opencode/pull/62242), [#62241](https://github.com/anomalyco/opencode/pull/62241))
- Keep pasted images sendable after the clipboard tool deletes its temporary file. Thanks @lfscqk67. ([#62057](https://github.com/anomalyco/opencode/pull/62057))
- While an input method is composing text, Escape, Enter, and Tab go to the input method instead of stopping the agent or picking a suggestion. ([#62318](https://github.com/anomalyco/opencode/pull/62318))
- Fixed padding in the WSL distribution picker, the position of worktree and branch labels in Home search results, and the selected ring on the Interface layout setting. Thanks @inuyume. ([#53676](https://github.com/anomalyco/opencode/pull/53676), [#62317](https://github.com/anomalyco/opencode/pull/62317), [#62309](https://github.com/anomalyco/opencode/pull/62309))

### SDK

#### Improvements

- Added `client.experimental.job.list()` and its Effect equivalent for listing background shell, subagent, and image jobs, with session, descendant, kind, and status filters. ([#60698](https://github.com/anomalyco/opencode/pull/60698))
- Server embedders can provide a custom `fetch` implementation for OpenCode HTTP, model, web, and remote MCP traffic. ([#61582](https://github.com/anomalyco/opencode/pull/61582))

### Extensions

#### Improvements

- Added `CodeBlock` and `CodeBlockAction` GUI registries for custom fenced-code rendering and actions. ([#61533](https://github.com/anomalyco/opencode/pull/61533))
- GUI plugins can contribute themes through the `Theme` registry. ([#61485](https://github.com/anomalyco/opencode/pull/61485))
- Added `ctx.ui.Select`, settings layout components, and menu-row components for native-looking plugin interfaces. ([#61527](https://github.com/anomalyco/opencode/pull/61527))
- GUI plugin side panels can set, read, and persist their preferred width. ([#61509](https://github.com/anomalyco/opencode/pull/61509))

#### Bug fixes

- Isolated plugin dialogs, Markdown renderers, terminal views, lazy chunks, and artifact viewers so failures do not take down their host surface. ([#62110](https://github.com/anomalyco/opencode/pull/62110), [#62123](https://github.com/anomalyco/opencode/pull/62123), [#61993](https://github.com/anomalyco/opencode/pull/61993))

## v2.2.5 — 2026-10-30

### Highlights

- **Worktree and Shell Mode Shortcuts**: Press `⌘⌥O` on macOS or `Ctrl+Alt+O` on Windows and Linux to choose a worktree, and `⌘⌥B` or `Ctrl+Alt+B` to choose its base branch. `⌘⇧X` or `Ctrl+Shift+X` now toggles shell mode in the composer. ([#60713](https://github.com/anomalyco/opencode/pull/60713))
- **Send Quotes From the Comment Popup**: Hold `⌘` or `Ctrl` in the quote popup to turn its checkmark into send, or press `⌘Enter` or `Ctrl+Enter`, to send just that quote and comment while leaving the rest of the composer untouched. ([#60640](https://github.com/anomalyco/opencode/pull/60640))
- **Percentage Compaction Buffer**: Set `"compaction": { "buffer": "20%" }` in `opencode.json` to keep a share of each model's context window free, so one setting fits models with small and large windows. Token counts still work. ([#60647](https://github.com/anomalyco/opencode/pull/60647))

### Core

#### Improvements

- `compaction.buffer` accepts a percentage of the model's context window, such as `"20%"`, in addition to a token count. ([#60647](https://github.com/anomalyco/opencode/pull/60647))
- When `read` misses because a folder is missing, the error names that folder and the nearest one that exists. ([#60688](https://github.com/anomalyco/opencode/pull/60688))
- When `edit` can't find `oldString`, the error shows the file's closest lines, or says the change is already there. ([#60689](https://github.com/anomalyco/opencode/pull/60689))
- Calls to a tool named `bash` now run as `shell` instead of failing, with the same permissions. A plugin tool actually named `bash` still takes precedence. ([#60687](https://github.com/anomalyco/opencode/pull/60687))

#### Bug fixes

- MCP servers that send stdio messages larger than 10 MiB no longer get disconnected, and large messages are read much faster. ([#60694](https://github.com/anomalyco/opencode/pull/60694))
- Idle locations no longer restart their MCP servers right after shutting down. ([#60668](https://github.com/anomalyco/opencode/pull/60668))
- Compaction now caps its prompt at the model's context window when the input limit is larger. ([#60660](https://github.com/anomalyco/opencode/pull/60660))
- LiteLLM context window errors now trigger compaction instead of stopping the session. ([#60692](https://github.com/anomalyco/opencode/pull/60692))
- Reasoning is no longer turned into plain text when you switch models or resume an interrupted response, which caused request errors on some providers. ([#60498](https://github.com/anomalyco/opencode/pull/60498))

### TUI

#### Bug fixes

- The connect menu no longer lists MCP servers, which are managed in their own place. ([#60675](https://github.com/anomalyco/opencode/pull/60675))

### Desktop

#### Improvements

- Added keyboard shortcuts to choose a worktree and its base branch, shown in tooltips, and a shortcut to toggle shell mode. The worktree path can be selected to copy the full directory. ([#60713](https://github.com/anomalyco/opencode/pull/60713))
- Hold `⌘` or `Ctrl` in the quote popup to send a quote and its comment directly. ([#60640](https://github.com/anomalyco/opencode/pull/60640))
- Added flat input surfaces and a compact input size. ([#60598](https://github.com/anomalyco/opencode/pull/60598))

#### Bug fixes

- The connect menu no longer lists MCP servers. ([#60675](https://github.com/anomalyco/opencode/pull/60675))
- Added the missing top inset to the search field in the recently closed menu. ([#60652](https://github.com/anomalyco/opencode/pull/60652))

## v2.2.4 — 2026-10-30

### Highlights

- **Persistent Desktop Terminals**: Desktop terminals now belong to the session, survive server restarts with their scrollback, and stay synchronized with the TUI and other windows. Renamed terminals also keep their names across restarts. ([#60346](https://github.com/anomalyco/opencode/pull/60346))
- **Publish Interactive Artifacts**: Enable `"experimental": { "artifacts": true }` in `opencode.json` to let agents publish, update, and serve HTML or static artifacts through the built-in local provider or plugin-provided storage. ([#60351](https://github.com/anomalyco/opencode/pull/60351))
- **Guided Claude Agent Setup**: Select **Claude Agent** from the provider picker to copy `claude auth login`, install Claude Code, and verify the connection before continuing to model selection. ([#60603](https://github.com/anomalyco/opencode/pull/60603))
- **Choose a Base Branch Quickly**: While creating a worktree, open **Choose base branch** with `⌘⌥.` on macOS or `Ctrl+Alt+.` on Windows and Linux. The command is also available in the command palette and Settings › Shortcuts. ([#60579](https://github.com/anomalyco/opencode/pull/60579))

### Core

#### Improvements

- Added opt-in artifacts with `artifact_create`, `artifact_read`, `artifact_update`, and `artifact_delete`, including a built-in local static-file provider. ([#60351](https://github.com/anomalyco/opencode/pull/60351))
- Made enabled schedules run under `opencode serve` and coordinated multiple server processes so a schedule fires only once. Schedules remain opt-in through `experimental.schedules`. ([#60478](https://github.com/anomalyco/opencode/pull/60478))
- Raised OpenCode Go limits for DeepSeek V4.1 Flash. ([#60625](https://github.com/anomalyco/opencode/pull/60625))

#### Bug fixes

- Allowed user, project, and remote configuration to override Console-supplied provider names, limits, variants, settings, and headers. ([#60597](https://github.com/anomalyco/opencode/issues/60597))
- Kept local OpenCode service requests out of environment-configured proxies. ([#60441](https://github.com/anomalyco/opencode/pull/60441))
- Replaced Claude Code’s misleading `/login` instruction with `claude auth login`. Thanks [@Tarquinen](https://github.com/Tarquinen). ([#60592](https://github.com/anomalyco/opencode/pull/60592))

### TUI

#### Bug fixes

- Preserved prompt cursor styles applied by plugins when themes or unrelated prompt state change. ([#60599](https://github.com/anomalyco/opencode/pull/60599))
- Added missing right padding to edit and patch diffs. ([#60614](https://github.com/anomalyco/opencode/pull/60614))
- Extended the vertical session-tab activity pulse across the full tab width. ([#60338](https://github.com/anomalyco/opencode/pull/60338))

### Desktop

#### Improvements

- Moved terminals to persistent session PTYs shared with the TUI and other windows, with restored scrollback, server-side renaming, and restart persistence. ([#60346](https://github.com/anomalyco/opencode/pull/60346))
- Added guided Claude Agent installation, sign-in, connection checking, and recovery from **Needs sign-in**. ([#60603](https://github.com/anomalyco/opencode/pull/60603))
- Added **Choose base branch** to the command palette and shortcuts, bound to `⌘⌥.` or `Ctrl+Alt+.`. ([#60579](https://github.com/anomalyco/opencode/pull/60579))
- Simplified the session location popover and made long paths easier to read. ([#60492](https://github.com/anomalyco/opencode/pull/60492))

#### Bug fixes

- Kept terminal tab clicks and rename fields attached to the intended tab. ([#60645](https://github.com/anomalyco/opencode/pull/60645))
- Listed matching commands before sessions in command-palette search. ([#60616](https://github.com/anomalyco/opencode/pull/60616))
- Restored copying user messages from an open actions menu. ([#60576](https://github.com/anomalyco/opencode/pull/60576))
- Reduced repeated work and allocations while streaming Markdown, especially in long sessions. ([#60549](https://github.com/anomalyco/opencode/pull/60549), [#60562](https://github.com/anomalyco/opencode/pull/60562), [#60577](https://github.com/anomalyco/opencode/pull/60577))

### SDK

#### Improvements

- Added `client.experimental.artifacts.providers`, `list`, `create`, `get`, `update`, `delete`, and `view`. ([#60351](https://github.com/anomalyco/opencode/pull/60351))
- Extended `client.experimental.persistentPty.update` to rename terminals or clear a user title, and exposed `userTitle` plus `persistent-pty.updated` events. ([#60329](https://github.com/anomalyco/opencode/pull/60329))

### Extensions

#### Improvements

- Added `ctx.experimental.artifact.transform(...)` to Effect and Promise plugins for registering artifact providers, capabilities, prompts, and the default provider. ([#60351](https://github.com/anomalyco/opencode/pull/60351))

## v2.2.3 — 2026-10-30

### Highlights

- **Use Claude Code in OpenCode**: Install Claude Code, run `claude auth login`, then select **Claude Agent** in `/connect` to use your Claude Code login and models. ([#58782](https://github.com/anomalyco/opencode/pull/58782))
- **Faster Long Sessions in Desktop**: Streaming replies and long conversations now do much less rendering work. ([#60489](https://github.com/anomalyco/opencode/pull/60489), [#60521](https://github.com/anomalyco/opencode/pull/60521), [#60513](https://github.com/anomalyco/opencode/pull/60513), [#60481](https://github.com/anomalyco/opencode/pull/60481))
- **Desktop Stability Fixes**: Fixes side-panel tabs, repeated "Session not found" toasts, and **Open file** over HTTP. ([#60430](https://github.com/anomalyco/opencode/pull/60430), [#60436](https://github.com/anomalyco/opencode/pull/60436), [#60459](https://github.com/anomalyco/opencode/pull/60459), [#60462](https://github.com/anomalyco/opencode/pull/60462))


### Breaking changes

#### TUI plugins require OpenTUI 0.8

`@opencode/plugin` now requires `@opentui/core` and `@opentui/solid` 0.8.0 or later. In OpenTUI 0.8, a ScrollBox's `wrapper`, `viewport`, `content`, and scrollbars are facade objects instead of renderables, and a custom `RenderContext` must implement `clock` and `onAnimationTick`. See the [OpenTUI 0.8.0 release notes](https://opentui.com/docs/releases/0.8.0). ([#60385](https://github.com/anomalyco/opencode/pull/60385))

#### Managed policy: `integration.use` covers integrations only

`integration.use` now controls which integration accounts can be used, and the new `mcp.use`, `skill.use`, and `plugin.use` actions control MCP servers, skills, and plugins. Rules with the old `mcp:`, `skill:`, and `plugin:` resource prefixes are converted automatically, but a bare `integration.use` rule no longer applies to MCP servers, skills, or plugins. ([#60315](https://github.com/anomalyco/opencode/pull/60315))

### Core

#### Improvements

- Added the built-in **Claude Agent** provider. Install Claude Code, run `claude auth login`, and select **Claude Agent** in `/connect`; `OPENCODE_CLAUDE_PATH` can override the Claude executable. Thanks [@Tarquinen](https://github.com/Tarquinen). ([#58782](https://github.com/anomalyco/opencode/pull/58782))
- Added Code Mode JavaScript checks to experimental schedules, including statically authorized tool calls, persistent state, and custom wake messages. ([#60140](https://github.com/anomalyco/opencode/pull/60140))
- Added separate managed-policy actions for connecting to integrations and using integrations, MCP servers, skills, and plugins. ([#60315](https://github.com/anomalyco/opencode/pull/60315))

#### Bug fixes

- Preserved plugin-provided model variants and delayed dynamic provider fallback until external SDK hooks have run. ([#60097](https://github.com/anomalyco/opencode/pull/60097), [#60380](https://github.com/anomalyco/opencode/pull/60380))
- Preserved permission reasons and feedback in MCP failures, and made Code Mode failures match direct tool-call failures. ([#60102](https://github.com/anomalyco/opencode/pull/60102), [#60109](https://github.com/anomalyco/opencode/pull/60109))
- Fixed invalid Code Mode schedule checks so creation fails immediately and existing invalid checks pause without repeated execution. ([#60349](https://github.com/anomalyco/opencode/pull/60349))
- Removed a session’s persistent terminals when the session is deleted. ([#60322](https://github.com/anomalyco/opencode/pull/60322))
- Kept nested tool progress from replacing the parent `execute` call rows. ([#60480](https://github.com/anomalyco/opencode/pull/60480))

### TUI

#### Improvements

- Added lazy loading for stored image references when `experimental.media_blob` is enabled. Images are downloaded only for previews, while undo, revert, fork, and prompt recall restore referenced attachments safely. ([#60116](https://github.com/anomalyco/opencode/pull/60116))
- Added a distinct marker for the selected composer suggestion in the new designs. ([#60393](https://github.com/anomalyco/opencode/pull/60393))

#### Bug fixes

- Fixed PHP syntax highlighting for code blocks without an opening `<?php` tag. ([#60359](https://github.com/anomalyco/opencode/pull/60359))
- Preserved `#` in file-search paths unless it introduces a valid line range. ([#60336](https://github.com/anomalyco/opencode/pull/60336))
- Kept the configured default cursor style after config reloads. ([#60302](https://github.com/anomalyco/opencode/pull/60302))
- Matched the search cursor to the highlighted row when a selection dialog has no query. ([#60310](https://github.com/anomalyco/opencode/pull/60310))

### Desktop

#### Improvements

- Added a Desktop spellcheck toggle under **Settings → General** and system-language dictionary selection on Windows and Linux. ([#59129](https://github.com/anomalyco/opencode/pull/59129))
- Added `PageUp` and `PageDown` timeline paging from the composer without moving the draft cursor or focus. ([#59426](https://github.com/anomalyco/opencode/pull/59426))
- Added independently configurable question notifications and sounds under **Settings → Notifications → Questions**. Thanks [@YuriNek0](https://github.com/YuriNek0). ([#60358](https://github.com/anomalyco/opencode/pull/60358))
- Added separate project and worktree actions to the new-session control. ([#60486](https://github.com/anomalyco/opencode/pull/60486))
- Added one-click version copying in **Settings → About**. ([#52356](https://github.com/anomalyco/opencode/pull/52356))
- Grouped added projects in workspace settings. ([#60221](https://github.com/anomalyco/opencode/pull/60221))
- Made question-answer text selectable. ([#60372](https://github.com/anomalyco/opencode/pull/60372))
- Adapted the session header to narrow timeline widths. ([#59512](https://github.com/anomalyco/opencode/pull/59512))

#### Bug fixes

- Side-panel tabs close again and New tab launchers respond to clicks, fixing a 2.2.2 regression. ([#60430](https://github.com/anomalyco/opencode/pull/60430), [#60436](https://github.com/anomalyco/opencode/pull/60436))
- **Open file** in the side panel works again in the web app over HTTP. ([#60462](https://github.com/anomalyco/opencode/pull/60462))
- Kept question options and submit controls reachable on mobile. ([#60335](https://github.com/anomalyco/opencode/pull/60335))
- Preserved simultaneous request notifications and inbox scroll position when opening sessions. ([#60378](https://github.com/anomalyco/opencode/pull/60378), [#60356](https://github.com/anomalyco/opencode/pull/60356))
- Fixed consecutive dropped files so every file mention is inserted into the composer. ([#60463](https://github.com/anomalyco/opencode/pull/60463))
- Kept the current `@` and command-menu selection stable while results update under a stationary pointer. ([#59434](https://github.com/anomalyco/opencode/pull/59434), [#60368](https://github.com/anomalyco/opencode/pull/60368))
- Fixed `⌘W` side-panel closing and focus restoration when no closable tabs remain. ([#59002](https://github.com/anomalyco/opencode/pull/59002), [#60435](https://github.com/anomalyco/opencode/pull/60435))
- Kept the mobile session drawer open while a session loads. ([#59427](https://github.com/anomalyco/opencode/pull/59427))
- Restored maximized windows on their saved display and retained renderer permissions across shared-session windows. ([#60482](https://github.com/anomalyco/opencode/pull/60482), [#60458](https://github.com/anomalyco/opencode/pull/60458))
- Fixed timeline growth, zoom-end scrolling, highlighting, and DOM-observer performance issues in long sessions. ([#60489](https://github.com/anomalyco/opencode/pull/60489), [#60481](https://github.com/anomalyco/opencode/pull/60481), [#60488](https://github.com/anomalyco/opencode/pull/60488), [#60513](https://github.com/anomalyco/opencode/pull/60513), [#60521](https://github.com/anomalyco/opencode/pull/60521))
- Kept models with unknown release dates visible. Thanks [@joe-ieta](https://github.com/joe-ieta). ([#60496](https://github.com/anomalyco/opencode/pull/60496))
- Fixed reasoning-capability detection for models that expose reasoning through variants or compatibility metadata. ([#60457](https://github.com/anomalyco/opencode/pull/60457))
- Evicted deleted sessions after a `404` instead of retrying or showing repeated errors. ([#60459](https://github.com/anomalyco/opencode/pull/60459))
- Fixed the macOS application icon and added the required folder-access description to the app bundle. ([#60020](https://github.com/anomalyco/opencode/pull/60020), [#60503](https://github.com/anomalyco/opencode/pull/60503))

### SDK

#### Improvements

- Preserved partial `LLMResponse` output on `AIError.partial` when generation, object generation, or a tool loop fails. ([#60477](https://github.com/anomalyco/opencode/pull/60477))
- Unified Effect and Promise tool declarations around `tool(...)`, with optional output schemas and executable or declaration-only tools. ([#60407](https://github.com/anomalyco/opencode/pull/60407))
- Added typed OpenRouter `debug`, `models`, `plugins`, `provider`, and `user` options to the Responses route. ([#60044](https://github.com/anomalyco/opencode/pull/60044))
- Added `withMediaRefs`, `mediaHashFromUri`, and `MediaRequestOptions` to the Promise client for experimental stored-media references. ([#60116](https://github.com/anomalyco/opencode/pull/60116))

#### Bug fixes

- Matched the Promise AI client more closely to the Effect API and accepted typed tools in loops. ([#60465](https://github.com/anomalyco/opencode/pull/60465), [#60390](https://github.com/anomalyco/opencode/pull/60390))
- Kept tools whose `execute` handler can throw available to the AI client. ([#60431](https://github.com/anomalyco/opencode/pull/60431))
- Continued polling queued media generations when providers return unknown intermediate statuses. ([#59988](https://github.com/anomalyco/opencode/pull/59988))
- Stopped sending an incompatible `filename` alongside `file_url` on OpenAI Responses requests. ([#60382](https://github.com/anomalyco/opencode/pull/60382))

### Extensions

#### Improvements

- Added persistent-terminal renaming to the process daemon, including capability discovery and user titles that override shell-provided titles until cleared. ([#60324](https://github.com/anomalyco/opencode/pull/60324))

#### Bug fixes

- Preserved `null` values in Code Mode text encoding. Thanks [@xiajiahang](https://github.com/xiajiahang). ([#57639](https://github.com/anomalyco/opencode/pull/57639))
- Tidied nested Extensions menus. ([#59468](https://github.com/anomalyco/opencode/pull/59468))

## v2.2.2 — 2026-10-29

### Highlights

- **Image Generation by Default**: When a connected provider supports image models, agents can now use `experimental_image_generate` without additional configuration. Set its preferred model through `experimental.image_generate.model`. ([#60258](https://github.com/anomalyco/opencode/pull/60258))
- **Faster Worktree Selection**: On the new-session screen, click the current Git branch to open that project’s “Run session in” worktree picker directly. ([#60263](https://github.com/anomalyco/opencode/pull/60263))
- **Unified Quotes and Annotations**: Timeline quotes, terminal quotes, and browser annotations now share a compact optional-comment editor, while source highlights remain attached to local drafts. ([#60164](https://github.com/anomalyco/opencode/pull/60164))

### Core

#### Improvements

- Enabled `experimental_image_generate` by default when an image-capable provider is connected. ([#60258](https://github.com/anomalyco/opencode/pull/60258))
- Recorded the start time of each session’s latest execution.

#### Bug fixes

- Rejected persistent terminal requests whose working directory no longer exists.
- Preserved media when sessions are forked or imported.
- Associated image-generation notices with the correct background job.

### TUI

#### Bug fixes

- Preserved captured attachments and their original source paths. Thanks [@OpeOginni](https://github.com/OpeOginni). ([#60222](https://github.com/anomalyco/opencode/pull/60222))
- Prevented middle-truncated paths from overflowing at very narrow terminal widths.
- Improved Go usage-limit messages with the reset time and account page link.
- Correctly typed and displayed Go and ChatGPT usage-limit errors.

### Desktop

#### Improvements

- Made the Git branch on the new-session screen open the current project’s worktree picker directly. ([#60263](https://github.com/anomalyco/opencode/pull/60263))
- Unified timeline quotes, terminal quotes, and browser annotations around one optional-comment workflow. ([#60164](https://github.com/anomalyco/opencode/pull/60164))
- Restored classic question cards by default and added **Settings → Experimental → New question UI** for the redesigned keyboard-oriented dock. ([#59723](https://github.com/anomalyco/opencode/pull/59723))
- Added a side-panel tab menu and kept close buttons visible when tabs overflow.
- Moved user-message actions into a compact menu.
- Redesigned the active todo pill to show the current task and concurrent work more clearly.
- Added consistent styling for searchable dialogs and composer pills.

#### Bug fixes

- Stopped queued prompts from dropping frames as their content grows.
- Counted queued quotes and browser annotations as attachments.
- Reported failures to persist composer attachments through the normal error UI.
- Made Markdown fragment links scroll to the referenced heading.
- Kept each tab’s timeline state when switching directories.
- Ordered the inbox’s **Working** shelf by execution start time.
- Fixed side-panel launchers and automatic closing when the final tab is removed.
- Focused the matching navigation arrow while reviewing changes.
- Preserved pending model labels only when a queued prompt actually changes models.
- Added reset details, an account link, and a composer tray for Go usage limits.

### SDK

#### Improvements

- Added `if` and `until` inputs for `client.experimental.schedule.create`, plus schedule check results and output fields. ([#60137](https://github.com/anomalyco/opencode/pull/60137))
- Exposed `SessionInfo.time.busy` for the latest execution’s start time.
- Added optional source metadata to prompt file attachments.

### Extensions

#### Improvements

- Added optional `title` and `subtitle` fields to composer notes, source-relative quote positioning, and focus options for composer integrations. ([#60164](https://github.com/anomalyco/opencode/pull/60164))

#### Bug fixes

- Corrected visible flowchart edges connected through Merman subgraphs.

## v2.2.1 — 2026-10-29

### Highlights

- **Keep Working Toward a Goal**: Run `/goal <objective>` in the TUI or Desktop to let the session continue until a reviewer confirms the objective is met. Use `/goal pause`, `/goal resume`, or `/goal clear` to control it. ([#59437](https://github.com/anomalyco/opencode/pull/59437))
- **Generate Images**: Enable `experimental.image_generate` to let agents create or edit images with the new `image_generate` tool. You can optionally set its default model with `experimental.image_generate.model`. ([#59939](https://github.com/anomalyco/opencode/pull/59939), [#60096](https://github.com/anomalyco/opencode/pull/60096))
- **Inspect Background Shells**: Click a running shell in the Desktop activity pill to see its live output and stop it without leaving the menu. ([#59496](https://github.com/anomalyco/opencode/pull/59496))
- **New Default Model Picker**: Search favorites, recent models, providers, and variants from the redesigned model picker, which is now the default in Desktop. ([#59997](https://github.com/anomalyco/opencode/pull/59997))

### Breaking changes

#### `@opencode/ai` provider removals and renames

These changes affect code that imports `@opencode/ai` directly. They don't change the CLI, Desktop, or the HTTP API.

- The fal, Black Forest Labs, Replicate, and Stability providers are removed, along with their `./providers/fal`, `./providers/black-forest-labs`, `./providers/replicate`, and `./providers/stability` entry points. ([#59977](https://github.com/anomalyco/opencode/pull/59977))
- Five legacy entry points are removed. Import the nested paths instead, which 2.2.0 already exports: `./providers/amazon-bedrock-mantle` → `./providers/amazon-bedrock/mantle`, and `./providers/google-vertex-chat`, `-interactions`, `-mistral`, and `-responses` → `./providers/google-vertex/chat`, `/interactions`, `/mistral`, and `/responses`. ([#59506](https://github.com/anomalyco/opencode/pull/59506))
- Each provider's `configure()` input type is now named `Config`, for example `Groq.LanguageModelOptions` → `Groq.Config`, and `model()` settings are optional when every setting is optional. ([#59765](https://github.com/anomalyco/opencode/pull/59765))

### Core

#### Improvements

- Add `/goal <objective>` with pause, resume, and clear controls, plus automatic progress review until the objective is met. ([#59437](https://github.com/anomalyco/opencode/pull/59437))
- Add opt-in scheduled prompts through `/schedule`, agent tools, and `experimental.schedules`. ([#59401](https://github.com/anomalyco/opencode/pull/59401), [#59457](https://github.com/anomalyco/opencode/pull/59457))
- Add the opt-in `image_generate` tool for background image creation and editing, with automatic or configured model selection. ([#59939](https://github.com/anomalyco/opencode/pull/59939), [#60096](https://github.com/anomalyco/opencode/pull/60096))
- Offer GPT Image 2 after Codex sign-in and add MiniMax and Meta Muse image generation support. ([#60085](https://github.com/anomalyco/opencode/pull/60085), [#59929](https://github.com/anomalyco/opencode/pull/59929), [#60081](https://github.com/anomalyco/opencode/pull/60081))
- Add Responses API support for OpenRouter, DigitalOcean, and Venice, including freeform tools. ([#59991](https://github.com/anomalyco/opencode/pull/59991), [#59963](https://github.com/anomalyco/opencode/pull/59963))
- Improve snapshot performance by coalescing captures and avoiding repeated ignore-file work. ([#59419](https://github.com/anomalyco/opencode/pull/59419))

#### Bug fixes

- Preserve more context headroom when fitting tool output into the context window. ([#59934](https://github.com/anomalyco/opencode/pull/59934))
- Retry provider throttling correctly instead of reporting it as context overflow. ([#59649](https://github.com/anomalyco/opencode/pull/59649))
- Send image-edit references and image sizes in the formats expected by OpenRouter, Google, and Vercel Grok. ([#60067](https://github.com/anomalyco/opencode/pull/60067), [#59927](https://github.com/anomalyco/opencode/pull/59927))
- Keep credential metadata and prompt-cache settings out of model settings and variants. ([#60057](https://github.com/anomalyco/opencode/pull/60057), [#59500](https://github.com/anomalyco/opencode/pull/59500))
- Keep Git snapshots working in repositories that use a split index. ([#59417](https://github.com/anomalyco/opencode/pull/59417))
- Expose Console web search only when the workspace enables it. ([#59592](https://github.com/anomalyco/opencode/pull/59592))
- Improve Code Mode diagnostics for parse errors, stalled awaits, and promise-like search results. ([#59834](https://github.com/anomalyco/opencode/pull/59834), [#59749](https://github.com/anomalyco/opencode/pull/59749), [#59981](https://github.com/anomalyco/opencode/pull/59981))

### TUI

#### Improvements

- Show `/goal` status below the prompt and provide a dialog for pausing, resuming, or clearing it. ([#59437](https://github.com/anomalyco/opencode/pull/59437))

#### Bug fixes

- Show execution failures that occur before the first model step. ([#60079](https://github.com/anomalyco/opencode/pull/60079))
- Keep the activity spinner visible while a continued subagent runs. ([#59950](https://github.com/anomalyco/opencode/pull/59950))
- Send pasted image and PDF paths correctly when connected to a local server. ([#59833](https://github.com/anomalyco/opencode/pull/59833))
- Improve spacing in an empty `/usage` dialog. Thanks [@Tarquinen](https://github.com/Tarquinen). ([#59918](https://github.com/anomalyco/opencode/pull/59918))

### Desktop

#### Improvements

- Add `/reload` to reload configuration without restarting. ([#59887](https://github.com/anomalyco/opencode/pull/59887))
- Make the redesigned searchable model picker the default, with dedicated Favorites and Recent sections and keyboard-accessible provider controls. ([#59997](https://github.com/anomalyco/opencode/pull/59997))
- Show live output and a Stop action when you select a background shell from the activity pill. ([#59496](https://github.com/anomalyco/opencode/pull/59496))
- Show `/goal` state and actions in a composer pill. ([#59437](https://github.com/anomalyco/opencode/pull/59437))
- Redesign the integrations dialog and always include OpenCode free models in the model picker. ([#59976](https://github.com/anomalyco/opencode/pull/59976), [#60047](https://github.com/anomalyco/opencode/pull/60047))
- Add project, worktree, open-in-app, and terminal actions to the session location menu. ([#59607](https://github.com/anomalyco/opencode/pull/59607))
- Refine project and worktree selection, command search, prompt-history focus, composer model labels, and artifact preview controls. ([#59397](https://github.com/anomalyco/opencode/pull/59397), [#59604](https://github.com/anomalyco/opencode/pull/59604), [#59626](https://github.com/anomalyco/opencode/pull/59626), [#59735](https://github.com/anomalyco/opencode/pull/59735), [#59657](https://github.com/anomalyco/opencode/pull/59657))
- Highlight quoted timeline content while you write its first comment. ([#59286](https://github.com/anomalyco/opencode/pull/59286))
- Keep draft attachment bytes local when using experimental media URIs. ([#59104](https://github.com/anomalyco/opencode/pull/59104))

#### Bug fixes

- Follow each plugin server’s configured endpoint when connecting to its event stream. ([#60087](https://github.com/anomalyco/opencode/pull/60087))
- Treat the reachable scroll boundary as the end when Desktop zoom is active. ([#60034](https://github.com/anomalyco/opencode/pull/60034))
- Prevent shell text from showing through copy buttons and avoid restyling the transcript when closing a side panel. ([#59901](https://github.com/anomalyco/opencode/pull/59901), [#59878](https://github.com/anomalyco/opencode/pull/59878))
- Keep rendering malformed tool metadata instead of crashing the timeline. ([#59736](https://github.com/anomalyco/opencode/pull/59736))
- Make dropdowns open immediately and keep the new-session location shortcut working after tooltip interactions. ([#59268](https://github.com/anomalyco/opencode/pull/59268), [#59680](https://github.com/anomalyco/opencode/pull/59680))
- Remove edge halos from macOS application icons. ([#59900](https://github.com/anomalyco/opencode/pull/59900))

### SDK

#### Improvements

- Add `client.experimental.schedule.{create,list,get,pause,resume,delete}` for managing scheduled prompts. ([#59457](https://github.com/anomalyco/opencode/pull/59457))
- Group experimental generated-client methods under `client.experimental`; previous locations remain as deprecated aliases until the next minor release. ([#59072](https://github.com/anomalyco/opencode/pull/59072))
- Expose compaction through the Promise AI client. ([#59987](https://github.com/anomalyco/opencode/pull/59987))
- Add freeform tool support and Responses routes for OpenRouter, DigitalOcean, and Venice. ([#59963](https://github.com/anomalyco/opencode/pull/59963), [#59991](https://github.com/anomalyco/opencode/pull/59991))

### Extensions

#### Improvements

- Add the experimental `experimental.idle` Session hook so plugins can continue work before a session goes idle. ([#59437](https://github.com/anomalyco/opencode/pull/59437))
- Let Code Mode extension globals return Effects and declare required services. ([#59948](https://github.com/anomalyco/opencode/pull/59948))
- Add custom composer-pill popovers for GUI plugins. ([#59437](https://github.com/anomalyco/opencode/pull/59437))

## v2.2.0 — 2026-10-27

### Highlights

- Create, install and share [Desktop plugins](https://opencode.ai/docs/build/plugins/gui) (experimental) ([#55246](https://github.com/anomalyco/opencode/pull/55246), [#59469](https://github.com/anomalyco/opencode/pull/59469), [#59489](https://github.com/anomalyco/opencode/pull/59489))
- Refreshed the desktop app experience ([#56898](https://github.com/anomalyco/opencode/pull/56898), [#58865](https://github.com/anomalyco/opencode/pull/58865), [#55838](https://github.com/anomalyco/opencode/pull/55838), [#57962](https://github.com/anomalyco/opencode/pull/57962))
- Add experimental image and decision generation APIs to plugins and sdk, allowing image generation or decision model (think typesafe, clef, etc) workflows. ([#59190](https://github.com/anomalyco/opencode/pull/59190), [#59380](https://github.com/anomalyco/opencode/pull/59380), [#58758](https://github.com/anomalyco/opencode/pull/58758))
- Plugins can now attach and update keyed session instructions with ctx.session.instructions.entry.put/list/remove. Instead of editing the system prompt and busting the prompt cache, each change is added as a small update at the next step. The entries also survive compaction and reverts, and they don't start an extra model turn. ([#56550](https://github.com/anomalyco/opencode/pull/56550))
- Restored the Todo tool in desktop via opt-in ([#59092](https://github.com/anomalyco/opencode/pull/59092))
- Add configurable prompt cache TTLs per provider/model ([#59157](https://github.com/anomalyco/opencode/pull/59157))

### Breaking changes

#### `@opencode/ai` root is now the Promise API

`@opencode/ai` now works like `@opencode/sdk` and `@opencode/client`: the package root exports the Promise API, and the Effect API moved to `@opencode/ai/effect`. `@opencode/ai/promise` is removed, and the wildcard subpath export is replaced with an explicit list of provider and protocol entry points. ([#58847](https://github.com/anomalyco/opencode/pull/58847), [#59183](https://github.com/anomalyco/opencode/pull/59183))

```diff
-import { AI } from "@opencode/ai/promise"
-import { LLM } from "@opencode/ai"
+import { AI } from "@opencode/ai"
+import { LLM } from "@opencode/ai/effect"
```

#### The OpenCode GitHub Action is removed

The OpenCode GitHub Action is no longer published. Remove it from your workflows. ([#59032](https://github.com/anomalyco/opencode/pull/59032))

#### TUI plugins require OpenTUI 0.7

`@opencode/plugin` now requires `@opentui/core` and `@opentui/solid` 0.7.0, up from 0.6.8 or later. Plugins that depend on OpenTUI 0.6 fail to install until they upgrade. In OpenTUI 0.7, custom renderables read their hooks from their class at construction: assign `renderBefore`, `renderAfter`, and `onLifecyclePass` in the constructor instead of as class fields, call `refreshHooks()` after adding a hook by reflection, and replace `defineNativeIntegration()` with a `static nativeIntegration` declaration. See the [OpenTUI 0.7.0 release notes](https://opentui.com/docs/releases/0.7.0). ([#59295](https://github.com/anomalyco/opencode/pull/59295))

### Core

#### Improvements

- Add experimental image and decision generation API endpoints. ([#59190](https://github.com/anomalyco/opencode/pull/59190))
- Add image and decision entrypoints for catalog providers. ([#59380](https://github.com/anomalyco/opencode/pull/59380))
- Improve integration rebuild performance. ([#59402](https://github.com/anomalyco/opencode/pull/59402))
- Let custom model configuration set a model type. ([#59388](https://github.com/anomalyco/opencode/pull/59388))
- Let model-list API requests filter by type. ([#59355](https://github.com/anomalyco/opencode/pull/59355))
- Make external-directory permission checks use the project's filesystem. ([#59089](https://github.com/anomalyco/opencode/pull/59089))
- Reduce memory use when code search finds very large lines. ([#59205](https://github.com/anomalyco/opencode/pull/59205))
- Let plugins filter event subscriptions by type. ([#58864](https://github.com/anomalyco/opencode/pull/58864))
- Add configurable prompt-cache TTLs. ([#59157](https://github.com/anomalyco/opencode/pull/59157))
- Move image resizing off the main process and release idle image memory. ([#58820](https://github.com/anomalyco/opencode/pull/58820))
- Reduce repeated session-history loading during a step. ([#59091](https://github.com/anomalyco/opencode/pull/59091))
- Add an experimental API for session media and opt-in media URI support. ([#59103](https://github.com/anomalyco/opencode/pull/59103))
- Add the machine hostname to `/api/info`. ([#59090](https://github.com/anomalyco/opencode/pull/59090))
- Add experimental content-addressed blob storage for session media behind `experimental.media_blob`. ([#58656](https://github.com/anomalyco/opencode/pull/58656), [#58741](https://github.com/anomalyco/opencode/pull/58741))
- Start session history from the latest completed compaction. ([#59020](https://github.com/anomalyco/opencode/pull/59020))
- Reduce work encoding durable event payloads that are not persisted. ([#58923](https://github.com/anomalyco/opencode/pull/58923))
- Expose MCP server titles from `serverInfo`. ([#58950](https://github.com/anomalyco/opencode/pull/58950))
- Apply OpenCode Console workspace configuration as a configuration layer. ([#57703](https://github.com/anomalyco/opencode/pull/57703))
- Replace experimental evaluations with Decision APIs in the AI pkg, including OpenAI Decisions, System One, and Cloudflare Run models. ([#58758](https://github.com/anomalyco/opencode/pull/58758), [#58382](https://github.com/anomalyco/opencode/pull/58382), [#58379](https://github.com/anomalyco/opencode/pull/58379), [#58381](https://github.com/anomalyco/opencode/pull/58381))
- Convert tool schemas once to speed up tool execution. ([#58798](https://github.com/anomalyco/opencode/pull/58798), [#58848](https://github.com/anomalyco/opencode/pull/58848))
- Make Git project discovery faster while recognizing repository changes. ([#58616](https://github.com/anomalyco/opencode/pull/58616))
- Show OpenCode Console budget limits and Go usage where they block you. ([#58694](https://github.com/anomalyco/opencode/pull/58694), [#58714](https://github.com/anomalyco/opencode/pull/58714))
- Record provider-reported session costs. ([#58562](https://github.com/anomalyco/opencode/pull/58562))
- Find Git more reliably on macOS. ([#58602](https://github.com/anomalyco/opencode/pull/58602))
- Resolve model details once per prompt step. ([#58601](https://github.com/anomalyco/opencode/pull/58601))
- Let plugins manage session instruction entries for subsequent model requests. ([#56550](https://github.com/anomalyco/opencode/pull/56550))
- Add GPT-6.1 Terra and GPT-6.1 Terra Fast to Sign in with ChatGPT. ([#59359](https://github.com/anomalyco/opencode/pull/59359))

#### Bug fixes

- Wait for plugins to finish reloading before each session step and tool call. Thanks [@kernel-oops](https://github.com/kernel-oops) and [@Tarquinen](https://github.com/Tarquinen). ([#51133](https://github.com/anomalyco/opencode/pull/51133))
- Size session compaction from the provider's reported token count to preserve usable context. ([#59441](https://github.com/anomalyco/opencode/pull/59441))
- Skip unavailable models.dev API entrypoints instead of failing model catalog updates. ([#59475](https://github.com/anomalyco/opencode/pull/59475))
- Return a server error with a reference ID when the server cannot encode a response. ([#59459](https://github.com/anomalyco/opencode/pull/59459))
- Avoid warming a session while its model request is running. ([#59325](https://github.com/anomalyco/opencode/pull/59325))
- Preserve legacy MCP `codemode` settings during migration. Thanks [@tneemo](https://github.com/tneemo). ([#59126](https://github.com/anomalyco/opencode/pull/59126))
- Use the correct Vertex AI endpoints for the `eu` and `us` multi-regions. ([#59335](https://github.com/anomalyco/opencode/pull/59335))
- Accept Databricks hosts that include `http://` or `https://`. ([#59334](https://github.com/anomalyco/opencode/pull/59334))
- Keep files intact when patch edits move a file onto itself. ([#59197](https://github.com/anomalyco/opencode/pull/59197))
- Preserve literal `$0` and `$ARGUMENTS` text in custom command input. ([#59198](https://github.com/anomalyco/opencode/pull/59198))
- Close project locations concurrently during shutdown. ([#59326](https://github.com/anomalyco/opencode/pull/59326))
- Treat equivalent directory paths, including trailing slashes, as one location. ([#59327](https://github.com/anomalyco/opencode/pull/59327))
- Send valid tool schemas to Kimi for tuple, default, and keyword-like arguments. ([#59207](https://github.com/anomalyco/opencode/pull/59207))
- Expose Code Mode MCP tools directly when the `execute` permission is denied. ([#59315](https://github.com/anomalyco/opencode/pull/59315))
- Coordinate OAuth credential refreshes across locations and processes. ([#54023](https://github.com/anomalyco/opencode/pull/54023))
- List and search remote Git branches correctly without bare remote names. ([#58597](https://github.com/anomalyco/opencode/pull/58597))
- Detect AVIF, HEIC/HEIF, QuickTime, and M4A attachments correctly. ([#58480](https://github.com/anomalyco/opencode/pull/58480), [#58886](https://github.com/anomalyco/opencode/pull/58886), [#58887](https://github.com/anomalyco/opencode/pull/58887))
- Reduce memory retained by long-running tool calls and unchanged hooked model requests. ([#58448](https://github.com/anomalyco/opencode/pull/58448), [#58449](https://github.com/anomalyco/opencode/pull/58449))
- Load session diffs without reading every message, improving performance for large sessions. ([#57686](https://github.com/anomalyco/opencode/pull/57686))
- Keep active locations alive when session events use an equivalent directory path. ([#56259](https://github.com/anomalyco/opencode/pull/56259))
- Reload compatibility skills only when their own sources change. ([#59086](https://github.com/anomalyco/opencode/pull/59086))
- Avoid publishing redundant catalog updates when configuration is unchanged. ([#56267](https://github.com/anomalyco/opencode/pull/56267))
- Avoid booting idle or deleted project locations while polling session forms. ([#59083](https://github.com/anomalyco/opencode/pull/59083))
- Wait for plugins before returning agent and provider lists, preventing incomplete catalogs. ([#59082](https://github.com/anomalyco/opencode/pull/59082))
- Manage sessions and instruction entries after their project directory is deleted. ([#58997](https://github.com/anomalyco/opencode/pull/58997))
- Start fuzzy file search only on first use, reducing project startup work. ([#58959](https://github.com/anomalyco/opencode/pull/58959))
- Exit after 10 seconds when shutdown hangs and report pending work. ([#58817](https://github.com/anomalyco/opencode/pull/58817))
- Keep the models catalog fresh without redownloading it when unchanged. ([#58813](https://github.com/anomalyco/opencode/pull/58813))
- Send xAI Responses `top_k` settings and stop sending unsupported penalties. ([#58868](https://github.com/anomalyco/opencode/pull/58868))
- Honor shared parallel tool-call and service-tier settings for Groq. ([#58871](https://github.com/anomalyco/opencode/pull/58871))
- Retry throttled requests instead of misreporting them as context overflows. ([#58866](https://github.com/anomalyco/opencode/pull/58866))
- Preserve streamed text and reasoning that arrive after an OpenAI Chat finish reason. ([#58851](https://github.com/anomalyco/opencode/pull/58851))
- Classify AWS REST JSON errors consistently regardless of where the error type appears. ([#58770](https://github.com/anomalyco/opencode/pull/58770))
- Validate large base64 attachments without slowdowns or hangs. ([#58811](https://github.com/anomalyco/opencode/pull/58811))
- Retry Bedrock throttling errors as rate limits instead of context overflows. Thanks [@Irish-Joseph](https://github.com/Irish-Joseph). ([#58759](https://github.com/anomalyco/opencode/pull/58759))
- Keep working MCP tools available when a server returns malformed ones. ([#58350](https://github.com/anomalyco/opencode/pull/58350))
- Match absolute instruction-file globs across directories. Thanks [@heimoshuiyu](https://github.com/heimoshuiyu). ([#58749](https://github.com/anomalyco/opencode/pull/58749))
- Use configured provider regions in Bedrock endpoint URLs. ([#58538](https://github.com/anomalyco/opencode/pull/58538))
- Handle unknown OpenAI Chat finish reasons without failing the response. ([#58608](https://github.com/anomalyco/opencode/pull/58608))
- Avoid unnecessary Azure model updates when endpoint transforms make no change. ([#58600](https://github.com/anomalyco/opencode/pull/58600))
- Prefer JPEG for opaque browser screenshots, reducing attachment size. ([#56990](https://github.com/anomalyco/opencode/pull/56990))
- Detect generated image types from their bytes when compatible hosts omit the format. ([#58475](https://github.com/anomalyco/opencode/pull/58475))
- Keep project services alive while sessions run long tools or wait for input, with a 24-hour inactivity cap. ([#57274](https://github.com/anomalyco/opencode/pull/57274))
- Prevent unrelated configuration changes and compatibility-skill update bursts from repeatedly reloading skills. ([#56260](https://github.com/anomalyco/opencode/pull/56260))

### TUI

#### Improvements

- Reduce CPU use while animated session-tab pulses are visible. ([#59235](https://github.com/anomalyco/opencode/pull/59235))
- List OpenCode Console before OpenCode Go in the integration picker. ([#59107](https://github.com/anomalyco/opencode/pull/59107))
- Add `/usage`, model-picker, prompt, sidebar, warning, and error details for OpenCode Console usage limits. ([#58731](https://github.com/anomalyco/opencode/pull/58731))
- Make CLI service registration more reliable when concurrent processes update its files. ([#59105](https://github.com/anomalyco/opencode/pull/59105))

#### Bug fixes

- Return `opencode run --format json` server connection errors as JSON. Thanks [@andreivince](https://github.com/andreivince). ([#59366](https://github.com/anomalyco/opencode/pull/59366))
- Preserve pasted prompt text when copying it back out. ([#59209](https://github.com/anomalyco/opencode/pull/59209))
- Reliably update the background service on Windows when its files are briefly locked. ([#59105](https://github.com/anomalyco/opencode/pull/59105))
- Keep the background service state directory out of tool shells and identify processes blocking its port. ([#58815](https://github.com/anomalyco/opencode/pull/58815))
- Refresh Git branch details after switching branches. ([#58982](https://github.com/anomalyco/opencode/pull/58982))
- Keep the TUI running when a plugin slot or route renders bare text. Thanks [@anmol0b](https://github.com/anmol0b) and [@Tarquinen](https://github.com/Tarquinen). ([#58144](https://github.com/anomalyco/opencode/pull/58144))
- Accept `--server` and `--standalone` anywhere in supported CLI commands. ([#58505](https://github.com/anomalyco/opencode/pull/58505))
- Release closed and background session transcripts to prevent memory growth. ([#58434](https://github.com/anomalyco/opencode/pull/58434), [#57025](https://github.com/anomalyco/opencode/pull/57025))
- Connect remote access tunnels through HTTP proxies. ([#58464](https://github.com/anomalyco/opencode/pull/58464))
- Keep development builds on a separate server, database, and port from released builds. ([#58331](https://github.com/anomalyco/opencode/pull/58331))

### Desktop

#### Improvements

- Manage desktop plugins from Settings › Extensions › Plugins. ([#59489](https://github.com/anomalyco/opencode/pull/59489))
- Add a persistent desktop zoom setting. ([#59277](https://github.com/anomalyco/opencode/pull/59277))
- Capture heap snapshots in desktop debug builds on `SIGUSR2` when explicitly enabled. ([#58317](https://github.com/anomalyco/opencode/pull/58317))
- Show the open session title in the browser tab. ([#59131](https://github.com/anomalyco/opencode/pull/59131))
- Show todowrite tasks above the composer. ([#59092](https://github.com/anomalyco/opencode/pull/59092))
- Load session history once when returning to a session tab. ([#59166](https://github.com/anomalyco/opencode/pull/59166))
- Answer questions with number keys and show multi-select choices as checkboxes. ([#58595](https://github.com/anomalyco/opencode/pull/58595))
- Add an always-available Add project action to the location picker. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Let you rewind or fork from any message. ([#58865](https://github.com/anomalyco/opencode/pull/58865))
- Let you edit line comments and copy shell output. ([#58970](https://github.com/anomalyco/opencode/pull/58970), [#58974](https://github.com/anomalyco/opencode/pull/58974))
- Render Mermaid diagrams in messages much faster, sized to fit the column. ([#57483](https://github.com/anomalyco/opencode/pull/57483), [#57004](https://github.com/anomalyco/opencode/pull/57004))
- Add opt-in memory logging and remote debugging for desktop debug builds. ([#58315](https://github.com/anomalyco/opencode/pull/58315))
- Show web sources for a turn behind the experimental Sources setting. ([#58307](https://github.com/anomalyco/opencode/pull/58307))
- Jump from a completed shell notification to its shell output. ([#58663](https://github.com/anomalyco/opencode/pull/58663))
- Keep the composer usable while the voice-call panel floats. ([#58587](https://github.com/anomalyco/opencode/pull/58587))
- Use the Soft Radar activity spinner by default and provide experimental variations. ([#58010](https://github.com/anomalyco/opencode/pull/58010), [#57903](https://github.com/anomalyco/opencode/pull/57903))
- Add an experimental new model picker. ([#58413](https://github.com/anomalyco/opencode/pull/58413))
- Add experimental Console voice calls in Desktop beta. ([#58249](https://github.com/anomalyco/opencode/pull/58249))
- Add a timeline width setting. ([#58308](https://github.com/anomalyco/opencode/pull/58308))
- Improve command, session, and model search lists with sticky sections. ([#58222](https://github.com/anomalyco/opencode/pull/58222))
- Add search to recently closed sessions. ([#55721](https://github.com/anomalyco/opencode/pull/55721))
- Open extension configuration and skills in side tabs. ([#58023](https://github.com/anomalyco/opencode/pull/58023))
- Open session extension lists on hover and follow keyboard navigation. ([#58021](https://github.com/anomalyco/opencode/pull/58021))
- Add video previews with zoom controls. ([#57924](https://github.com/anomalyco/opencode/pull/57924))
- Add generated project avatars and an experimental avatar-style switcher. ([#57871](https://github.com/anomalyco/opencode/pull/57871), [#57930](https://github.com/anomalyco/opencode/pull/57930))
- Add recently closed side tabs to the new-tab view. ([#57863](https://github.com/anomalyco/opencode/pull/57863))
- Add a searchable prompt history picker. ([#57716](https://github.com/anomalyco/opencode/pull/57716))
- Find settings from the command palette. ([#57651](https://github.com/anomalyco/opencode/pull/57651))
- Group queued and steered messages, and group consecutive user messages under one metadata line. ([#57561](https://github.com/anomalyco/opencode/pull/57561), [#57552](https://github.com/anomalyco/opencode/pull/57552))
- Improve file-tree and folder-picker performance. ([#57573](https://github.com/anomalyco/opencode/pull/57573), [#57557](https://github.com/anomalyco/opencode/pull/57557))
- Keep branch search results visible while new results load. ([#57531](https://github.com/anomalyco/opencode/pull/57531))
- Add a session-details menu to the session header. ([#57528](https://github.com/anomalyco/opencode/pull/57528))
- Show a subagent's model, status, and elapsed time in its composer area. ([#57473](https://github.com/anomalyco/opencode/pull/57473))
- Let you delete sessions from tab menus and rename the current session with Ctrl+R. ([#57453](https://github.com/anomalyco/opencode/pull/57453), [#57423](https://github.com/anomalyco/opencode/pull/57423))
- Restore session summary and project menu actions. ([#57781](https://github.com/anomalyco/opencode/pull/57781))
- Let you place the background-activity capsule at the left, center, right, or hide it. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Show project and worktree details in the session header and location menu. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Add text-rendering controls to the debug bar. ([#57326](https://github.com/anomalyco/opencode/pull/57326))
- Show elapsed time for background work. ([#57218](https://github.com/anomalyco/opencode/pull/57218))
- Improve streamed Markdown rendering reliability and performance. ([#57016](https://github.com/anomalyco/opencode/pull/57016))
- Split the side pane and add a draggable bottom pane with tabs. ([#56960](https://github.com/anomalyco/opencode/pull/56960))
- Add consistent MCP sign-in and error-status links across connection, session, and Settings views. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Open multiple file tabs at once and open side-panel content in tabs. ([#57182](https://github.com/anomalyco/opencode/pull/57182), [#57094](https://github.com/anomalyco/opencode/pull/57094))
- Move running work to the background when you steer a session. ([#57142](https://github.com/anomalyco/opencode/pull/57142))
- Let the timeline scroll beneath the composer while keeping its content visible. ([#57141](https://github.com/anomalyco/opencode/pull/57141))
- Simplify Settings into a flat list with a per-server switcher. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Quote selected timeline or terminal text into the composer. ([#55664](https://github.com/anomalyco/opencode/pull/55664), [#58420](https://github.com/anomalyco/opencode/pull/58420))
- Search sessions across online servers from the title bar. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Add a Reduce motion appearance setting. ([#57103](https://github.com/anomalyco/opencode/pull/57103))
- Show projects from all servers in the new-session location picker. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Pick models from a searchable dialog with favorites and recent models. ([#55838](https://github.com/anomalyco/opencode/pull/55838))
- Attach the new-session location picker below the composer. ([#56952](https://github.com/anomalyco/opencode/pull/56952))
- Open image previews directly from message and composer thumbnails. ([#56896](https://github.com/anomalyco/opencode/pull/56896))
- Start new worktrees from the current branch in the simplified location picker. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Manage running subagents and shells from the composer activity capsule. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Sync projects from each server and prioritize projects you use on Home. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Choose between Focus and Pro interface layouts in Settings. ([#56898](https://github.com/anomalyco/opencode/pull/56898))
- Open terminals as side-panel tabs. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Choose a project and worktree from one new-session location dialog. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Show subagents as separate timeline rows by default. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Add a sidebar toggle for vertical tabs. ([#55646](https://github.com/anomalyco/opencode/pull/55646))
- Add ⌘1–9 and ⇧⌘[ / ⇧⌘] shortcuts for side-panel tabs. ([#57301](https://github.com/anomalyco/opencode/pull/57301))
- Let you choose a new directory or worktree when a session location is unavailable. ([#56087](https://github.com/anomalyco/opencode/pull/56087))
- Refresh the Manage models, MCP, and fork dialogs with compact searchable lists. ([#56029](https://github.com/anomalyco/opencode/pull/56029), [#56028](https://github.com/anomalyco/opencode/pull/56028))
- Install future Windows desktop updates in about a second. ([#55933](https://github.com/anomalyco/opencode/pull/55933))
- Show individual Code Mode tool calls in Execute rows. ([#55649](https://github.com/anomalyco/opencode/pull/55649))
- Add a Commentary timeline category and display setting. ([#55248](https://github.com/anomalyco/opencode/pull/55248))
- Support `@` links to other sessions in messages. ([#57480](https://github.com/anomalyco/opencode/pull/57480))
- Polish spacing, alignment, borders, and typography across the session header, titlebar, composer, file tree, browser pane, timeline, and Settings. ([#58195](https://github.com/anomalyco/opencode/pull/58195), [#57776](https://github.com/anomalyco/opencode/pull/57776), [#57570](https://github.com/anomalyco/opencode/pull/57570), [#57782](https://github.com/anomalyco/opencode/pull/57782), [#57336](https://github.com/anomalyco/opencode/pull/57336), [#57363](https://github.com/anomalyco/opencode/pull/57363), [#58100](https://github.com/anomalyco/opencode/pull/58100), [#58979](https://github.com/anomalyco/opencode/pull/58979))

#### Bug fixes

- Prevent duplicate tab shortcuts and remove uninstalled plugin commands from Shortcuts. ([#59499](https://github.com/anomalyco/opencode/pull/59499))
- Keep todo items from shrinking in the todo panel. ([#59430](https://github.com/anomalyco/opencode/pull/59430))
- Keep question-dock answers and controls positioned correctly when changing questions. ([#59383](https://github.com/anomalyco/opencode/pull/59383))
- Keep the @ menu open while it searches. ([#59425](https://github.com/anomalyco/opencode/pull/59425))
- Finish quitting after Cmd+Q on macOS. Thanks [@anmol0b](https://github.com/anmol0b). ([#59144](https://github.com/anomalyco/opencode/pull/59144))
- Toggle MCP servers for the current session location from Settings. ([#59132](https://github.com/anomalyco/opencode/pull/59132))
- Deliver steering messages when an earlier move was missed. ([#58984](https://github.com/anomalyco/opencode/pull/58984))
- Keep session and command-palette search results stable while searching. ([#58908](https://github.com/anomalyco/opencode/pull/58908), [#57479](https://github.com/anomalyco/opencode/pull/57479))
- Restrict Search projects to the project list. ([#58978](https://github.com/anomalyco/opencode/pull/58978))
- Let custom Close tab shortcuts close terminal and browser tabs. ([#58945](https://github.com/anomalyco/opencode/pull/58945))
- Prevent live status rows from jumping or leaving gaps above the composer. ([#58691](https://github.com/anomalyco/opencode/pull/58691), [#58697](https://github.com/anomalyco/opencode/pull/58697))
- Keep browser tabs still behind open dialogs. ([#58958](https://github.com/anomalyco/opencode/pull/58958))
- Keep side-panel content and browser pages visible while the sidebar or panel moves. ([#58202](https://github.com/anomalyco/opencode/pull/58202), [#58185](https://github.com/anomalyco/opencode/pull/58185))
- Render session diffs reliably.
- Keep keyboard focus in terminals, side panels, dialogs, and the composer when appropriate. ([#57980](https://github.com/anomalyco/opencode/pull/57980), [#57297](https://github.com/anomalyco/opencode/pull/57297), [#56273](https://github.com/anomalyco/opencode/pull/56273))
- Preserve empty browser and side-panel tabs instead of closing them automatically. ([#58440](https://github.com/anomalyco/opencode/pull/58440))
- Reduce desktop memory use by releasing closed transcripts, discarded tool-result images, retained UI batches, and aborted timeline work. ([#57025](https://github.com/anomalyco/opencode/pull/57025), [#58434](https://github.com/anomalyco/opencode/pull/58434), [#58427](https://github.com/anomalyco/opencode/pull/58427), [#58560](https://github.com/anomalyco/opencode/pull/58560), [#58447](https://github.com/anomalyco/opencode/pull/58447), [#58439](https://github.com/anomalyco/opencode/pull/58439), [#58432](https://github.com/anomalyco/opencode/pull/58432))
- Restore horizontal scrolling and sticky change badges in the file tree. ([#58117](https://github.com/anomalyco/opencode/pull/58117))
- Show live Thinking for reasoning-only turns. ([#58299](https://github.com/anomalyco/opencode/pull/58299))
- Stop loading older history after completing the initially visible turn and prioritize the first transcript page. ([#57700](https://github.com/anomalyco/opencode/pull/57700), [#57741](https://github.com/anomalyco/opencode/pull/57741))
- Keep Home project and session lists reliable during refreshes.
- Keep deleted sessions from reappearing on Home. ([#55349](https://github.com/anomalyco/opencode/pull/55349))
- Find sessions immediately in @ mentions, including multi-word titles. ([#57683](https://github.com/anomalyco/opencode/pull/57683))
- Keep queued messages editable while changes sync with the server. ([#57569](https://github.com/anomalyco/opencode/pull/57569))
- Open image and video URLs in the browser pane. ([#57562](https://github.com/anomalyco/opencode/pull/57562))
- Mark submitted generated forms as complete and send each response only once. ([#57537](https://github.com/anomalyco/opencode/pull/57537))
- Improve file-view performance with reused views, virtualized medium files, and cached diffs. ([#57551](https://github.com/anomalyco/opencode/pull/57551))
- Group untracked folders into one expandable review row. ([#57527](https://github.com/anomalyco/opencode/pull/57527))
- Let you paste into the composer from the session view. ([#57545](https://github.com/anomalyco/opencode/pull/57545))
- Recover failed beta background servers and preserve their required CLI versions. ([#57321](https://github.com/anomalyco/opencode/pull/57321))
- Restore branch selection when starting a new worktree session. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Keep the running server available while beta updates install. ([#57309](https://github.com/anomalyco/opencode/pull/57309))
- Make links in user messages, shell output, and Code Mode output clickable. ([#57211](https://github.com/anomalyco/opencode/pull/57211), [#57303](https://github.com/anomalyco/opencode/pull/57303))
- Make Check for Updates always report its result. ([#57296](https://github.com/anomalyco/opencode/pull/57296))
- Reopen the last closed side-panel tab with ⇧⌘T and open a browser tab with ⌘T. ([#57269](https://github.com/anomalyco/opencode/pull/57269), [#57156](https://github.com/anomalyco/opencode/pull/57156))
- Keep OpenCode keyboard shortcuts working in the browser pane. ([#56697](https://github.com/anomalyco/opencode/pull/56697), [#55240](https://github.com/anomalyco/opencode/pull/55240))
- Preview image attachments supplied by file path. ([#57249](https://github.com/anomalyco/opencode/pull/57249))
- Apply configured code and UI fonts consistently. ([#57242](https://github.com/anomalyco/opencode/pull/57242))
- Keep activity and busy indicators steady while switching sessions. ([#57196](https://github.com/anomalyco/opencode/pull/57196))
- Reserve ⇧⌘W for closing the window so ⌘W does not. ([#57150](https://github.com/anomalyco/opencode/pull/57150))
- Make image preview transitions resize smoothly without clipping or blocking clicks. ([#56997](https://github.com/anomalyco/opencode/pull/56997), [#57324](https://github.com/anomalyco/opencode/pull/57324))
- Keep in-session search reliable alongside titlebar session search. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Return focus to the prompt after keyboard model selection.
- Open searchable pickers at the top with search focused. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Keep tables visible beneath sticky headers. ([#57050](https://github.com/anomalyco/opencode/pull/57050))
- Fit provider connection steps without shifting a dialog's top edge. ([#57006](https://github.com/anomalyco/opencode/pull/57006))
- Give unavailable-server panels clear error styling. ([#57003](https://github.com/anomalyco/opencode/pull/57003))
- Make mouse-wheel and keyboard scrolling respond immediately on Linux. ([#57962](https://github.com/anomalyco/opencode/pull/57962))
- Keep long Execute tool code contained and show successful Code Mode output. ([#56915](https://github.com/anomalyco/opencode/pull/56915))
- Focus the most useful control when dialogs open, including Cancel in delete confirmations. ([#57453](https://github.com/anomalyco/opencode/pull/57453))
- Install Windows beta, stable, and nightly builds into separate directories. ([#56904](https://github.com/anomalyco/opencode/pull/56904))
- Keep session tabs recoverable when their server becomes unreachable. ([#56248](https://github.com/anomalyco/opencode/pull/56248))
- Keep the composer model's provider and session-model resolution consistent with the TUI. ([#56225](https://github.com/anomalyco/opencode/pull/56225))
- Reread open files without resetting their scroll position. ([#55899](https://github.com/anomalyco/opencode/pull/55899))
- Hide agent names when agents are disabled. ([#57525](https://github.com/anomalyco/opencode/pull/57525))
- Polish sidebar, panel, composer, activity, question-dock, loading, and motion behavior across light and dark themes. ([#57449](https://github.com/anomalyco/opencode/pull/57449), [#58013](https://github.com/anomalyco/opencode/pull/58013), [#58577](https://github.com/anomalyco/opencode/pull/58577), [#57944](https://github.com/anomalyco/opencode/pull/57944), [#58052](https://github.com/anomalyco/opencode/pull/58052), [#58494](https://github.com/anomalyco/opencode/pull/58494), [#58073](https://github.com/anomalyco/opencode/pull/58073), [#58114](https://github.com/anomalyco/opencode/pull/58114))
- Polish hover states, cursors, tooltips, focus rings, scrollbars, and transitions across desktop controls. ([#57653](https://github.com/anomalyco/opencode/pull/57653), [#57787](https://github.com/anomalyco/opencode/pull/57787), [#57304](https://github.com/anomalyco/opencode/pull/57304), [#58971](https://github.com/anomalyco/opencode/pull/58971), [#57221](https://github.com/anomalyco/opencode/pull/57221), [#57192](https://github.com/anomalyco/opencode/pull/57192), [#58575](https://github.com/anomalyco/opencode/pull/58575), [#58580](https://github.com/anomalyco/opencode/pull/58580))

### SDK

#### Improvements

- Add GUI plugin APIs for toasts, dialogs, notifications, tabs, composer controls, and custom UI. ([#59469](https://github.com/anomalyco/opencode/pull/59469))

#### Bug fixes

- Fix generated Promise client input types for TypeScript consumers. ([#58875](https://github.com/anomalyco/opencode/pull/58875))
- Let SDK clients discard inline tool-result file payloads to reduce memory use. ([#59101](https://github.com/anomalyco/opencode/pull/59101))
- Avoid unnecessary catalog refreshes for locations an SDK client has not loaded. ([#55237](https://github.com/anomalyco/opencode/pull/55237), [#59099](https://github.com/anomalyco/opencode/pull/59099))
- Restore running sessions created while an SDK client was disconnected. ([#53012](https://github.com/anomalyco/opencode/pull/53012))
- Release omitted tool-image payloads from memory instead of retaining their base64 data. ([#58560](https://github.com/anomalyco/opencode/pull/58560))

## v2.1.4 — 2026-10-23

### Highlights

- **MCP Input Forms Now Appear**: When an MCP server asks for input during a tool call, the form now shows up instead of the call waiting until it times out. Desktop and web can now show these forms too, including text, number, choice, multiselect, boolean, and URL requests. ([#58184](https://github.com/anomalyco/opencode/pull/58184), [#58305](https://github.com/anomalyco/opencode/pull/58305))
- **Background Compaction**: Set `experimental.background_compaction` to `true` to prepare a summary in the background as a session nears its compaction threshold, so automatic compaction does not wait for it. Summaries that are never used still cost tokens. ([#57444](https://github.com/anomalyco/opencode/pull/57444), [#58294](https://github.com/anomalyco/opencode/pull/58294))

### Core

#### Improvements

- Added experimental background compaction through `experimental.background_compaction`. ([#57444](https://github.com/anomalyco/opencode/pull/57444), [#58294](https://github.com/anomalyco/opencode/pull/58294))
- When a compaction request exceeds the provider limit, older tool output and exchanges are now shortened first, so more useful history survives. ([#58015](https://github.com/anomalyco/opencode/pull/58015))
- ChatGPT sign-in context caps are now a documented built-in plugin. Add `"-opencode.provider.openai-context-caps"` to `plugins` to turn them off. ([#58194](https://github.com/anomalyco/opencode/pull/58194))
- Added `opencode debug heap-dump [--server <url>]` to capture a running server's heap without restarting it. ([#58252](https://github.com/anomalyco/opencode/pull/58252))

#### Bug fixes

- Sessions without their own model now use the selected agent's model. ([#58355](https://github.com/anomalyco/opencode/pull/58355))
- Compaction buffers that leave the model no room are now ignored, and more provider context-overflow errors are recognized. ([#58313](https://github.com/anomalyco/opencode/pull/58313), [#57982](https://github.com/anomalyco/opencode/pull/57982))
- Agent files that use V2-only fields are now read as V2 agents. ([#58218](https://github.com/anomalyco/opencode/pull/58218))
- Codex models that ChatGPT accounts reject are now hidden. ([#58180](https://github.com/anomalyco/opencode/pull/58180))
- Imported V1 global sessions are now attributed to the correct project. ([#56322](https://github.com/anomalyco/opencode/pull/56322))

### TUI

#### Improvements

- Added an experimental **TUI tools** option in the experiments dialog, which lets agents open and type into the session terminal through `tui_open_terminal` and `tui_write_terminal` without taking keyboard focus. ([#57506](https://github.com/anomalyco/opencode/pull/57506))
- After an update restart, the TUI now tells you to start OpenCode again. ([#58139](https://github.com/anomalyco/opencode/pull/58139))

#### Bug fixes

- Rows that contain Unicode direction marks, common in Hebrew and Arabic text, no longer shift one column when part of the row redraws. ([#58380](https://github.com/anomalyco/opencode/pull/58380))

### Desktop

#### Improvements

- MCP elicitation forms now appear in desktop and web sessions, with controls for structured and URL requests. ([#58305](https://github.com/anomalyco/opencode/pull/58305))
- Added **Capture heap snapshots** to the command palette. It saves app-window, main-process, and server snapshots together in Downloads, with native-memory, GPU, and page diagnostics. ([#58259](https://github.com/anomalyco/opencode/pull/58259), [#58311](https://github.com/anomalyco/opencode/pull/58311))

#### Bug fixes

- File change counts now appear before their labels in review and file summaries. ([#58353](https://github.com/anomalyco/opencode/pull/58353))
- Linux AppImage executable names no longer end in `.desktop`. Thanks [@ImBIOS](https://github.com/ImBIOS). ([#58263](https://github.com/anomalyco/opencode/pull/58263))

### SDK

#### Improvements

- Added `connectClientMcp()` for hosting MCP tools in a client over the experimental client MCP WebSocket transport. ([#57504](https://github.com/anomalyco/opencode/pull/57504), [#57505](https://github.com/anomalyco/opencode/pull/57505))

### Extensions

#### Bug fixes

- MCP elicitation forms now appear during tool calls instead of the call waiting until it times out. Thanks [@dimitriskourg](https://github.com/dimitriskourg) and [@chrischall](https://github.com/chrischall). ([#58184](https://github.com/anomalyco/opencode/pull/58184))
- MCP OAuth login now keeps waiting after unrelated requests reach its callback. Thanks [@reynold-hu](https://github.com/reynold-hu). ([#58342](https://github.com/anomalyco/opencode/pull/58342))
- Remote MCP requests now stay open past Bun's fetch idle timeout. ([#58341](https://github.com/anomalyco/opencode/pull/58341))
- MCP servers started during initial reconciliation are no longer duplicated, and MCP servers now stop in parallel on shutdown. ([#58349](https://github.com/anomalyco/opencode/pull/58349), [#58351](https://github.com/anomalyco/opencode/pull/58351))
- MCP tools whose output schema is not a root object are now accepted. ([#58224](https://github.com/anomalyco/opencode/pull/58224))

## v2.1.3 — 2026-10-22

### Highlights

- **Bun 1.4.4 Security Fixes**: OpenCode now runs on Bun 1.4.4, which includes security fixes for Brotli, TLS, HTTP/3, WebSocket, and more, along with updated root certificates. ([#58087](https://github.com/anomalyco/opencode/pull/58087))
- **Faster Code Display**: Code blocks, file views, and review diffs in Desktop now use Pierre Highlights, reducing highlighting time and memory use for large files and diffs. ([#57937](https://github.com/anomalyco/opencode/pull/57937))
- **Discover and Start Voice Models**: SDK clients can call `client.voice.models()` to find available experimental voice models and supported transports. Connected OpenCode Console workspaces can also host GPT-Live sessions through `client.voice.session()`. ([#57194](https://github.com/anomalyco/opencode/pull/57194), [#57735](https://github.com/anomalyco/opencode/pull/57735))

### Core

#### Improvements

- Upgraded the bundled Bun runtime to 1.4.4, which includes [security fixes](https://bun.com/blog/bun-v1.4.4#security) for Brotli, TLS, HTTP/1.1, HTTP/2, HTTP/3, WebSocket, and `fetch`, and updates root certificates to NSS 3.131.1. ([#58087](https://github.com/anomalyco/opencode/pull/58087))
- Generated session titles now use the lowest suitable model variant and more focused naming instructions. ([#51939](https://github.com/anomalyco/opencode/pull/51939), [#57648](https://github.com/anomalyco/opencode/pull/57648))
- Windows managed services now use port `28894`, avoiding ranges reserved by Windows and WSL mirrored networking. ([#57428](https://github.com/anomalyco/opencode/pull/57428))

#### Bug fixes

- Custom provider `baseURL` settings now override catalog model endpoints as expected. Thanks [@Tarquinen](https://github.com/Tarquinen) and [@bercedev](https://github.com/bercedev). ([#57810](https://github.com/anomalyco/opencode/pull/57810))
- Compaction summaries can use the same model output limit as normal responses, preventing incomplete summaries. ([#57564](https://github.com/anomalyco/opencode/pull/57564))
- Legacy `apply_patch` permissions now migrate to the `edit` permission. ([#57900](https://github.com/anomalyco/opencode/pull/57900))
- V1 sessions with relative working directories now migrate using their project worktree. Thanks [@MohammadAlMasalmeh](https://github.com/MohammadAlMasalmeh). ([#57618](https://github.com/anomalyco/opencode/pull/57618))
- Unsupported legacy agent colors no longer prevent agents from loading. Thanks [@4sDriven](https://github.com/4sDriven). ([#57910](https://github.com/anomalyco/opencode/pull/57910))

### TUI

#### Bug fixes

- The TUI no longer crashes when file watchers are unavailable or system watch limits are exhausted. Thanks [@ANSHSINGH050404](https://github.com/ANSHSINGH050404). ([#51536](https://github.com/anomalyco/opencode/pull/51536))

### Desktop

#### Improvements

- Code blocks, streaming output, file views, and review diffs now use Pierre Highlights for faster highlighting and lower memory use on large inputs. ([#57937](https://github.com/anomalyco/opencode/pull/57937))

#### Bug fixes

- Renaming a session tab now pastes plain text instead of formatted content. ([#58036](https://github.com/anomalyco/opencode/pull/58036))
- Dragging the session scrollbar no longer forces the timeline back to its end. ([#57831](https://github.com/anomalyco/opencode/pull/57831))
- RPM packages no longer conflict with build-ID links installed by other Electron applications. ([#58093](https://github.com/anomalyco/opencode/pull/58093))

### SDK

#### Improvements

- Added `client.voice.models()` to list experimental voice models, availability, and supported WebRTC or WebSocket transports. ([#57194](https://github.com/anomalyco/opencode/pull/57194))
- Voice sessions can now use GPT-Live hosted by a connected OpenCode Console workspace. Hosted sessions expose an ID and support instruction updates through `client.voice.instructions()`. ([#57735](https://github.com/anomalyco/opencode/pull/57735))

### Extensions

#### Bug fixes

- MCP results now keep supported media inline, decode textual resources, and save unsupported binary resources to files instead of creating invalid model attachments. ([#57640](https://github.com/anomalyco/opencode/pull/57640))
- Updates to MCP instructions, skills, and project references now send only changed entries instead of repeating the full list. ([#57626](https://github.com/anomalyco/opencode/pull/57626))

## v2.1.2 — 2026-10-21

### Highlights

- **Clear Free-Limit Recovery**: When your free messages run out, Desktop and the TUI now show the reset time, restore your submitted prompt, and offer direct upgrade or model-switching actions instead of a generic error. ([#57466](https://github.com/anomalyco/opencode/pull/57466), [#57467](https://github.com/anomalyco/opencode/pull/57467), [#57471](https://github.com/anomalyco/opencode/pull/57471))
- **Hide Free Models**: Set `OPENCODE_DISABLE_FREE_MODELS=1` or `true` to remove zero-cost models from OpenCode and OpenCode Go catalogs, defaults, and fallbacks. ([#57478](https://github.com/anomalyco/opencode/pull/57478))
- **Configurable Location Unloading**: Set `experimental.location_idle_timeout` to a duration such as `"4 hours"`, or to `false`, to control when inactive location services unload. ([#57476](https://github.com/anomalyco/opencode/pull/57476))
- **Reliable Fresh Installs**: The installer now creates `~/.zshrc` or Fish’s `config.fish` when missing, adds OpenCode to `PATH`, and tells you to run `exec $SHELL`. ([#57348](https://github.com/anomalyco/opencode/pull/57348))

### Core

#### Improvements

- Added `OPENCODE_DISABLE_FREE_MODELS` for hiding free OpenCode and OpenCode Go models. ([#57478](https://github.com/anomalyco/opencode/pull/57478))
- Added `experimental.location_idle_timeout`, accepting a duration string or `false`. ([#57476](https://github.com/anomalyco/opencode/pull/57476))

#### Bug fixes

- Fixed fresh zsh and Fish installations not adding OpenCode to `PATH` when their configuration file did not exist. ([#57348](https://github.com/anomalyco/opencode/pull/57348))
- Kept locations loaded while sessions are waiting for input, running long tools, or owning background jobs. ([#57416](https://github.com/anomalyco/opencode/pull/57416))
- Fixed legacy `console.opencode.ai` credentials not being forwarded to `opencode.ai/console`. ([#57588](https://github.com/anomalyco/opencode/pull/57588))
- Reused recent Console configuration checks when inference is rejected, avoiding unnecessary repeated checks. ([#57465](https://github.com/anomalyco/opencode/pull/57465))

### TUI

#### Improvements

- Added an inline free-limit notice with the reset time and `/connect` and `/models` actions, while restoring the submitted prompt when the composer is empty. ([#57467](https://github.com/anomalyco/opencode/pull/57467))
- Restored the animated “Free limit reached” OpenCode Go dialog with **Subscribe**, **Dismiss**, and **Don’t show again** actions. ([#57471](https://github.com/anomalyco/opencode/pull/57471))

#### Bug fixes

- Stopped showing redundant failure notifications when the free-message limit is reached. ([#57467](https://github.com/anomalyco/opencode/pull/57467))
- Only shows “location unavailable” when the server explicitly reports the location as missing. ([#57594](https://github.com/anomalyco/opencode/pull/57594))

### Desktop

#### Bug fixes

- Restored the free-limit dialog, reset-time timeline notice, and submitted prompt after free usage is exhausted. Subscribing to OpenCode Go now updates the current session’s model instead of opening another draft. ([#57466](https://github.com/anomalyco/opencode/pull/57466))

### SDK

#### Improvements

- Added `retryAfterMs` to structured session errors so clients can display provider-supplied retry timing. ([#57146](https://github.com/anomalyco/opencode/pull/57146))

#### Bug fixes

- Fixed retry timing being dropped from quota, rate-limit, and provider-internal session errors. ([#57589](https://github.com/anomalyco/opencode/pull/57589))
- Fixed OpenAI realtime client-secret requests by supplying the required `expires_after.anchor`.

### Extensions

#### Bug fixes

- Fixed Code Mode async jobs interleaving in the middle of statements and losing writes, while preserving concurrent tool calls. Thanks [@RhysSullivan](https://github.com/RhysSullivan)! ([#54276](https://github.com/anomalyco/opencode/pull/54276))

## v2.1.0 — 2026-10-20

### Highlights

- **Persistent Terminals on Windows**: Windows users now get persistent PTYs through the same terminal workflow available on macOS and Linux. ([#56245](https://github.com/anomalyco/opencode/pull/56245))
- **Todo Lists in the TUI**: Enable `{ "experimental": { "todo": true } }` to give models the `todowrite` tool and display their task list in the session and sidebar. ([#56947](https://github.com/anomalyco/opencode/pull/56947))
- **Reliable Long-Running TUI Commands**: Plugin commands, shell calls, and other TUI requests can now run beyond Bun’s five-minute fetch deadline without losing their connection. ([#55149](https://github.com/anomalyco/opencode/pull/55149))

### Breaking changes

Version 2.1 makes intentional changes to public SDK, HTTP message/event, and plugin contracts so provider replay data and compaction use consistent names and shapes. Integrations must adopt the new fields. Existing stored sessions, credentials, and older session imports remain readable through compatibility decoders; no database migration is required. ([#57260](https://github.com/anomalyco/opencode/pull/57260))

#### Provider replay data is now `native`

Provider-owned replay data previously used different names on different surfaces. Read and write `native` instead; a tool's execution `state` and UI `metadata` are separate and are not renamed.

| Surface | Before | After |
| --- | --- | --- |
| Text and reasoning parts | `state` | `native` |
| Assistant and compaction messages | `providerState` | `native` |
| Text/reasoning lifecycle events and `session.tool.called` | `state` | `native` |
| `session.step.ended`, `session.step.failed`, and `session.compaction.ended` | `providerState` | `native` |
| `session.tool.success` and `session.tool.failed` | `resultState` | `native` |
| Exported replay-data schema | `SessionMessage.ProviderState` | `SessionMessage.Native` |
| Plugin compaction hook result | `SessionCompactionResult.providerState` | `SessionCompactionResult.native` |

#### Tool call and result data share `tool.native`

Tool parts no longer have separate `providerState` and `providerResultState` fields:

```diff
 tool
-  providerState?
-  providerResultState?
+  native?
   state
```

Success and failure events shallow-merge their `native` into the call's existing `native`. Missing result data preserves call data; result values win on duplicate keys. Provider/protocol implementations must use distinct keys when call and result values differ. There is no `state.native`, `resultNative`, or nested `{ call, result }` envelope.

Replay passes the merged blob to the protocol, which reads the fields it needs. Tool calls receive it only for the same provider and model. Provider-run results receive it for the same provider, including after a model switch. Local results receive it only for the same provider and model when the step did not fail. Legacy stored or imported `providerResultState` is merged into `tool.native` when read. Execution status and readable output remain in `tool.state`.

#### Key credential setup answers move to `metadata`

`Credential.Key.configuration` is removed. Public credential writes must put setup-form answers in the existing `metadata` field:

```diff
 { type: "key", key: "...",
-  configuration: { account: "example" }
+  metadata: { account: "example" }
 }
```

Existing stored credentials and `opencode auth import` still accept the old shape. Legacy `configuration` is merged into `metadata`; the legacy configuration value wins when both contain the same key. This compatibility is for storage/import, not a reason to keep sending `configuration` in public writes.

#### Summary compactions reference kept messages

Compaction messages and `session.compaction.started` / `session.compaction.ended` no longer expose `recent`. New summary compactions reference the first message retained verbatim through `metadata.keepID` instead of storing a second, flattened copy:

```diff
 summary compaction
-  recent: "[User]: ... [Assistant]: ..."
+  metadata: { keepID: "msg_..." }
```

History reconstructs the kept text from that message up to the compaction boundary. Forks remap the reference to their copied messages, and compaction hooks can override `keepID` through metadata. Kept text from pre-2.1 compactions and V1 imports remains available as `metadata.recent`. New compactions store the reference, not the duplicated text.

#### Provider compaction windows move to `native.messages`

Completed compactions and `session.compaction.ended` no longer have `providerContext`. The replacement message window now lives in `native.messages`:

```diff
-  providerContext: { version, provenance, messages }
+  native: { messages }
```

Native compaction replay now matches the compaction's provider ID and model ID, rather than route/protocol/endpoint provenance. If they do not match, history uses the original messages. Endpoint changes alone no longer block replay, and request hooks that rewrite the base URL no longer block native compaction or replay.

Summary compactions no longer save the summary call's unused provider data in `native`. A compaction hook's `result.native` is still stored; if it contains `messages`, that window is replayed **instead of** the summary. Old `providerContext` rows and events are converted when read, including the media format used before 2.0.15.

#### Remove the unused `session.compacted` event

The transitional `session.compacted` event is removed from the public event surface. Update event subscriptions and schema imports to use the current compaction lifecycle events, including `session.compaction.started` and `session.compaction.ended`.

### Core

#### Improvements

- Added persistent PTY support for Windows x64 and ARM64. ([#56245](https://github.com/anomalyco/opencode/pull/56245))
- Restored the `todowrite` tool behind `{ "experimental": { "todo": true } }`; it accepts the complete list as `{ todos: [{ content, status }] }`. ([#56947](https://github.com/anomalyco/opencode/pull/56947))
- Restored session archiving, including archive-state filtering and restoring archived sessions. ([#53759](https://github.com/anomalyco/opencode/pull/53759))
- Added support for editing saved permission actions and resource patterns. ([#56659](https://github.com/anomalyco/opencode/pull/56659))
- Summary compaction now covers the whole conversation while retaining recent text verbatim, and begins earlier by default to leave more response room. ([#57091](https://github.com/anomalyco/opencode/pull/57091))
- Added the `streamUsage` model compatibility option for providers that reject `stream_options`. ([#57255](https://github.com/anomalyco/opencode/pull/57255))

#### Bug fixes

- Prevented long-running TUI, `run`, and `mini` requests from hitting Bun’s default fetch deadline. Thanks @Finn763. ([#55149](https://github.com/anomalyco/opencode/pull/55149))
- Retried broken-pipe transport failures. Thanks @sdivyanshu90. ([#56307](https://github.com/anomalyco/opencode/pull/56307))
- Retried transient failures from buffered model generations instead of immediately failing. ([#56497](https://github.com/anomalyco/opencode/pull/56497))
- Ignored provider keep-alives and unknown stream events while continuing to reject malformed known events. ([#56286](https://github.com/anomalyco/opencode/pull/56286), [#56669](https://github.com/anomalyco/opencode/pull/56669))
- Limited the OpenAI-compatible `store` field to OpenAI, Azure, and providers that explicitly opt in. ([#57239](https://github.com/anomalyco/opencode/pull/57239))
- Preserved more complete context during compaction and stabilized image trimming and instruction baselines to improve prompt-cache reuse. Thanks @rrauenza for the revert fix. ([#56983](https://github.com/anomalyco/opencode/pull/56983), [#54410](https://github.com/anomalyco/opencode/pull/54410))
- Ensured shell completion is reported only after output capture finishes, and reported removed running shells as killed. ([#56321](https://github.com/anomalyco/opencode/pull/56321), [#56982](https://github.com/anomalyco/opencode/pull/56982))
- Prevented undefined permission metadata from breaking pending-request responses. ([#54090](https://github.com/anomalyco/opencode/pull/54090))
- Bounded skill discovery and file watches, and tolerated filesystem permission denials during sandboxed startup. ([#55597](https://github.com/anomalyco/opencode/pull/55597), [#55817](https://github.com/anomalyco/opencode/pull/55817))
- Included the root `script/` directory in Nix CLI builds. ([#55494](https://github.com/anomalyco/opencode/pull/55494))

### TUI

#### Improvements

- Added todo lists to session output, compact cards, and the sidebar when experimental todo support is enabled. ([#56947](https://github.com/anomalyco/opencode/pull/56947))
- `/models` now opens on the current model and preserves the server’s preferred model order. ([#57151](https://github.com/anomalyco/opencode/pull/57151))
- Added visible keyboard focus and reverse `Shift+Tab` navigation to export options. ([#57154](https://github.com/anomalyco/opencode/pull/57154))

#### Bug fixes

- Kept long-running commands connected beyond Bun’s fetch deadline and restored the composer with an error toast when an existing-session shell command fails. Thanks @Finn763. ([#55149](https://github.com/anomalyco/opencode/pull/55149))
- Retried `session.wait` after transport interruptions in `mini`. ([#57062](https://github.com/anomalyco/opencode/pull/57062))
- Highlighted the selected file in the diff tree. Thanks @Tarquinen. ([#57227](https://github.com/anomalyco/opencode/pull/57227))
- Removed per-row resize listeners from selection dialogs. Thanks @tobwen. ([#56234](https://github.com/anomalyco/opencode/pull/56234))
- Corrected spacing above simple-dialog footers. ([#56092](https://github.com/anomalyco/opencode/pull/56092))
- Fixed Mermaid flowchart rendering in the TUI when labels contain apostrophes. ([#57060](https://github.com/anomalyco/opencode/pull/57060))

### Desktop

#### Bug fixes

- Show free OpenCode models alongside their paid counterparts by default instead of hiding them when they share the same model family and release date. ([#55712](https://github.com/anomalyco/opencode/pull/55712))

### SDK

#### Improvements

- Extended the existing experimental server voice API, `client.voice.session(...)`, with Gemini Live support for `gemini-3.8-live*` models over WebSocket. The server uses a stored Google key or `GEMINI_API_KEY`, `GOOGLE_GENERATIVE_AI_API_KEY`, or `GOOGLE_API_KEY`. ([#56888](https://github.com/anomalyco/opencode/pull/56888))
- Added `client.permission.saved.update(...)` for changing a saved permission’s action or resource. ([#56659](https://github.com/anomalyco/opencode/pull/56659))
- Added archive filtering to `client.session.list(...)` and archive updates to `client.session.update(...)`. ([#53759](https://github.com/anomalyco/opencode/pull/53759))
- Added `idle` to the supported `client.message.list(...)` type filter. ([#56504](https://github.com/anomalyco/opencode/pull/56504))

### Extensions

#### Improvements

- Added paginated `ctx.session.list(...)` to both Effect and Promise plugin APIs. ([#56264](https://github.com/anomalyco/opencode/pull/56264))

## v2.0.32 — 2026-10-16

### Highlights

- **Copy the Latest Reply**: Run `/copy` in the TUI to copy the latest assistant message or completed compaction summary instead of the full transcript. ([#56053](https://github.com/anomalyco/opencode/pull/56053), [#56055](https://github.com/anomalyco/opencode/pull/56055))
- **Auth Login in Headless Environments**: `opencode auth login` no longer crashes in a container or other headless environment that cannot open a browser; use the URL already printed in the terminal to continue. ([#56082](https://github.com/anomalyco/opencode/pull/56082))

### Core

#### Bug fixes

- Prevented `opencode auth login` from crashing when no browser opener such as `xdg-open` is available. ([#56082](https://github.com/anomalyco/opencode/pull/56082))
- Gemini sessions now retry or continue after intermittent `MALFORMED_RESPONSE` finishes instead of immediately failing. ([#56232](https://github.com/anomalyco/opencode/pull/56232))
- Made snapshot capture resilient to concurrent Git object writes on Windows. ([#56190](https://github.com/anomalyco/opencode/pull/56190))

### TUI

#### Improvements

- Changed `/copy` to copy the latest assistant message; the full transcript remains available from the command palette or `/export`. ([#56053](https://github.com/anomalyco/opencode/pull/56053))

#### Bug fixes

- `/copy` now copies a completed compaction summary when it is the latest response. ([#56055](https://github.com/anomalyco/opencode/pull/56055))

### SDK

#### Improvements

- Added the experimental `client.voice.session(...)` API for server-brokered OpenAI GPT-Live and Realtime WebRTC sessions, OpenAI Realtime WebSocket sessions, and xAI Grok Voice WebSocket sessions. It uses an API key stored on the server or `OPENAI_API_KEY`/`XAI_API_KEY`; ChatGPT sign-in credentials are not used. ([#55951](https://github.com/anomalyco/opencode/pull/55951))

## v2.0.30 — 2026-10-15

### Highlights

- **Changed Files by Turn**: Enable **Settings → Preferences → Timeline → Changed files** to see each completed turn’s changed files, line counts, and expandable diffs. ([#55064](https://github.com/anomalyco/opencode/pull/55064))
- **Docked TUI Diffs**: Run `/diff` inside a session to open the diff viewer beside your work. Press `f` to switch between the side panel and full screen; the layout adapts automatically to narrower terminals. ([#47152](https://github.com/anomalyco/opencode/pull/47152), [#55574](https://github.com/anomalyco/opencode/pull/55574), [#55780](https://github.com/anomalyco/opencode/pull/55780))
- **Keyboard Tab Navigation**: Use **Option+↑/↓** to move between session tabs, or add **Shift** to jump between unread tabs. ([#54277](https://github.com/anomalyco/opencode/pull/54277))

### Core

#### Improvements

- Load local glob patterns and remote URLs configured through `instructions`, and refresh them when configuration changes. ([#55539](https://github.com/anomalyco/opencode/pull/55539))
- Honor `OPENCODE_DISABLE_CLAUDE_CODE` and `OPENCODE_DISABLE_CLAUDE_CODE_SKILLS` when discovering `.claude` skills. ([#55774](https://github.com/anomalyco/opencode/pull/55774))
- Publish a configuration schema that accepts both V1 and V2 configuration shapes during migration. ([#55524](https://github.com/anomalyco/opencode/pull/55524))
- Remove the retired session-sharing backend and unavailable `/share` command. ([#55716](https://github.com/anomalyco/opencode/pull/55716))

#### Bug fixes

- Use protocol-specific inference endpoints for OpenCode providers and accept `null` namespaces in Responses API function calls. ([#55680](https://github.com/anomalyco/opencode/pull/55680), [#55631](https://github.com/anomalyco/opencode/pull/55631))
- Fit compaction output limits to the request actually sent. ([#55613](https://github.com/anomalyco/opencode/pull/55613))
- Restore authenticated TinyFish web search by initializing its MCP session. Thanks [@terry-an-investor](https://github.com/terry-an-investor). ([#54730](https://github.com/anomalyco/opencode/pull/54730))
- Improve MCP compatibility by skipping unsupported catalog and codemode calls, advertising spec-compliant elicitation capabilities, and accepting `*.localhost` OAuth token endpoints. Thanks [@tsehla42](https://github.com/tsehla42) and [@donbowman](https://github.com/donbowman). ([#55474](https://github.com/anomalyco/opencode/pull/55474), [#55618](https://github.com/anomalyco/opencode/pull/55618), [#53196](https://github.com/anomalyco/opencode/pull/53196), [#55627](https://github.com/anomalyco/opencode/pull/55627))
- Treat empty provider and model names as omitted, and substitute an empty value for missing configuration-file references. ([#55465](https://github.com/anomalyco/opencode/pull/55465), [#55388](https://github.com/anomalyco/opencode/pull/55388))
- Default the Windows background service to port `45278`. ([#55547](https://github.com/anomalyco/opencode/pull/55547))

### TUI

#### Improvements

- Open `/diff` beside the current session by default, retain state when toggling full screen with `f`, and adapt the file tree and patch layout to terminal width. ([#47152](https://github.com/anomalyco/opencode/pull/47152), [#55574](https://github.com/anomalyco/opencode/pull/55574), [#55780](https://github.com/anomalyco/opencode/pull/55780))

#### Bug fixes

- Show `/fork`’s pending view reliably and keep it aligned with the file list. ([#55746](https://github.com/anomalyco/opencode/pull/55746), [#55751](https://github.com/anomalyco/opencode/pull/55751))
- Correct spacing and inactive key-hint styling in the docked diff panel. ([#55452](https://github.com/anomalyco/opencode/pull/55452), [#55467](https://github.com/anomalyco/opencode/pull/55467))

### Desktop

#### Improvements

- Show each completed turn’s changed files, line counts, and expandable diffs when **Settings → Preferences → Timeline → Changed files** is enabled. ([#55064](https://github.com/anomalyco/opencode/pull/55064))
- Navigate session tabs with **Option+↑/↓**, or add **Shift** to jump to the previous or next unread tab. ([#54277](https://github.com/anomalyco/opencode/pull/54277))
- Display delegations from the iOS app as **Voice** messages. ([#54426](https://github.com/anomalyco/opencode/pull/54426))

#### Bug fixes

- Open PowerShell in the selected project directory on Windows. ([#55710](https://github.com/anomalyco/opencode/pull/55710))
- Keep project settings accessible when the project folder is missing. ([#55553](https://github.com/anomalyco/opencode/pull/55553))
- Show the requested URL while `webfetch` is running. ([#55590](https://github.com/anomalyco/opencode/pull/55590))

### Extensions

#### Bug fixes

- Include MCP tool input as `metadata.input` in permission requests, allowing permission hooks to inspect the proposed call. Thanks [@lu-zero](https://github.com/lu-zero). ([#51062](https://github.com/anomalyco/opencode/pull/51062))

## v2.0.29 — 2026-10-14

### Highlights

- **Remote Device Pairing**: In **Settings → Pairing**, select **Pair device** to enable OpenTunnel remote access and get a QR code or copyable link. ([#55306](https://github.com/anomalyco/opencode/pull/55306))
- **Provider Account Management**: Use the connect dialog or **Settings → Providers** to switch, rename, remove, or add provider accounts. ([#54101](https://github.com/anomalyco/opencode/pull/54101))
- **Automatic Response Continuation**: Responses that reach their output-token limit now continue automatically, preserving partial output instead of stopping abruptly. ([#53876](https://github.com/anomalyco/opencode/pull/53876))
- **Trackpad Image Navigation**: Pinch to zoom and use two-finger scrolling to pan image and SVG previews. Select **Fit** to reset the view. ([#54590](https://github.com/anomalyco/opencode/pull/54590))

### Core

#### Improvements

- Automatically continue responses after an output-token limit, with bounded retries and clearer recovery for truncated tool calls. ([#53876](https://github.com/anomalyco/opencode/pull/53876))
- Stabilize access policies under the top-level `policies` configuration key while retaining compatibility with `experimental.policies`. ([#55297](https://github.com/anomalyco/opencode/pull/55297))

#### Bug fixes

- Give centrally managed configuration precedence over local and user configuration. ([#55267](https://github.com/anomalyco/opencode/pull/55267))
- Allow migrated V1 npm provider configuration to target built-in provider routes. ([#55254](https://github.com/anomalyco/opencode/pull/55254))

### TUI

#### Improvements

- Report working sessions and sessions awaiting permission or input through terminal program-status notifications. ([#55172](https://github.com/anomalyco/opencode/pull/55172))

### Desktop

#### Improvements

- Pair devices from **Settings → Pairing** through OpenTunnel remote access, with a QR code and copyable link. ([#55306](https://github.com/anomalyco/opencode/pull/55306))
- Manage provider accounts from the connect dialog and **Settings → Providers**, including switching, renaming, removal, and adding another account. ([#54101](https://github.com/anomalyco/opencode/pull/54101))
- Show session context tokens and accumulated family cost in the session view. ([#53785](https://github.com/anomalyco/opencode/pull/53785))
- Pinch to zoom and use two-finger scrolling to pan image and SVG previews; select **Fit** to reset. ([#54590](https://github.com/anomalyco/opencode/pull/54590))
- Cycle side-panel tabs with the configured previous-tab and next-tab shortcuts while the side panel is focused. ([#54899](https://github.com/anomalyco/opencode/pull/54899))
- Refresh the question composer and clarify timeline notices that apply only to a model variant. ([#54822](https://github.com/anomalyco/opencode/pull/54822), [#54880](https://github.com/anomalyco/opencode/pull/54880))
- Refine diff colors and move unread indicators into session tabs. ([#52551](https://github.com/anomalyco/opencode/pull/52551), [#53570](https://github.com/anomalyco/opencode/pull/53570))

#### Bug fixes

- Show steered messages as pending immediately and render inline attachments before their server echo arrives. ([#55251](https://github.com/anomalyco/opencode/pull/55251), [#54650](https://github.com/anomalyco/opencode/pull/54650))
- Preserve raw media data up to 256 MiB so artifact previews remain available. ([#55018](https://github.com/anomalyco/opencode/pull/55018))
- Retain session model selections when the model catalog refreshes. ([#54481](https://github.com/anomalyco/opencode/pull/54481))
- Close browser tabs from the address field and suppress incorrect missing-file notices for restored or already-open tabs. ([#54501](https://github.com/anomalyco/opencode/pull/54501), [#55022](https://github.com/anomalyco/opencode/pull/55022))
- Prevent a project-store eviction loop during launch and remove hover gaps between vertical tabs. ([#55078](https://github.com/anomalyco/opencode/pull/55078), [#54866](https://github.com/anomalyco/opencode/pull/54866))

### SDK

#### Improvements

- Export `lastAssistantWithUsage` from the Solid client to consistently locate the assistant step that determines current context usage. ([#53785](https://github.com/anomalyco/opencode/pull/53785))

#### Bug fixes

- Include all paginated child sessions when loading a session family for usage totals. ([#53785](https://github.com/anomalyco/opencode/pull/53785))
- Admit inline data-URL files into optimistic pending messages so attachments render immediately. ([#54650](https://github.com/anomalyco/opencode/pull/54650))

### Extensions

#### Improvements

- Add `ctx.permission.assert` for Effect and Promise plugins, allowing plugins to use configured permission rules and the native approval prompt. ([#54930](https://github.com/anomalyco/opencode/pull/54930))

#### Bug fixes

- Use Figma's public endpoint and default OAuth configuration, and support Git installations and development releases. ([#55252](https://github.com/anomalyco/opencode/pull/55252), [#55304](https://github.com/anomalyco/opencode/pull/55304))
- Resolve the Figma plugin peer dependency from its workspace. ([#55269](https://github.com/anomalyco/opencode/pull/55269))
- Associate each rejected Promise hook with its own tool call. Thanks [@1052326311](https://github.com/1052326311). ([#55263](https://github.com/anomalyco/opencode/pull/55263))

## v2.0.28 — 2026-10-13

### Highlights

- **Per-Project Auto-Accept**: Set **Settings → Projects → Auto-accept permissions** to override the default for one project. You can also press `mod+shift+a` in a session. ([#54839](https://github.com/anomalyco/opencode/pull/54839))
- **Release Highlights in the TUI**: After updating, the home screen shows the release highlights once. Run `/highlights` to reopen them, or disable automatic display with `highlights: false` in `cli.json`. ([#54969](https://github.com/anomalyco/opencode/pull/54969))
- **Native Windows ARM64 Support**: Windows ARM64 downloads, CLI installs, and desktop updates now use native ARM64 builds instead of x64 emulation. ([#54689](https://github.com/anomalyco/opencode/pull/54689), [#54971](https://github.com/anomalyco/opencode/pull/54971))
- **Continuous Gemini Responses**: Long Gemini and Vertex Gemini responses split by the provider now continue automatically as one response, including recovery from a dropped stream after a continuation checkpoint. ([#55056](https://github.com/anomalyco/opencode/pull/55056))
- **Official WinGet Packages**: Install V2 with `winget install --id Anomaly.OpenCode -e` or `winget install --id Anomaly.OpenCode.Desktop -e`. OpenCode upgrades WinGet installations through WinGet. ([#54808](https://github.com/anomalyco/opencode/pull/54808))

### Core

#### Improvements

- Continued split Gemini and Vertex Gemini responses automatically using provider continuation tokens. ([#55056](https://github.com/anomalyco/opencode/pull/55056))
- Added `settings.encoding` with `zstd`, `gzip`, and `none` values for provider, model, and variant HTTP request bodies. ChatGPT authentication defaults to Zstandard compression when no custom `baseURL` is set. Thanks [@esafak](https://github.com/esafak). ([#54932](https://github.com/anomalyco/opencode/pull/54932))
- Added provider-level compatibility defaults and `compatibility.cacheFormat` for Anthropic- and Alibaba-style prompt-cache markers. ([#54911](https://github.com/anomalyco/opencode/pull/54911), [#54945](https://github.com/anomalyco/opencode/pull/54945))
- Added official WinGet packages and WinGet-aware upgrade and uninstall support. ([#54808](https://github.com/anomalyco/opencode/pull/54808))
- Raised the default streamed-chunk timeout from 5 to 15 minutes for models that pause while reasoning. ([#55032](https://github.com/anomalyco/opencode/pull/55032))

#### Bug fixes

- Disabled Bun’s fetch idle timeout for provider requests, preventing long-running streams from ending early. ([#55007](https://github.com/anomalyco/opencode/pull/55007))
- Preserved mixed CRLF and LF line endings when the edit tool changes files. ([#53166](https://github.com/anomalyco/opencode/pull/53166))
- Preserved unknown V1 OpenAI-compatible model options in migrated request bodies. ([#54694](https://github.com/anomalyco/opencode/pull/54694))
- Stopped querying Azure resources during startup; Azure connections now ask for the resource name directly. ([#54870](https://github.com/anomalyco/opencode/pull/54870))
- Loaded the system configuration directory at the lowest precedence. Thanks [@rntdrts](https://github.com/rntdrts). ([#54921](https://github.com/anomalyco/opencode/pull/54921))
- Installed the native CLI and extracted ripgrep without PowerShell on Windows ARM64. ([#54955](https://github.com/anomalyco/opencode/pull/54955), [#54981](https://github.com/anomalyco/opencode/pull/54981))

### TUI

#### Improvements

- Added the post-update highlights dialog, `/highlights`, and the `highlights` alert setting. ([#54969](https://github.com/anomalyco/opencode/pull/54969))

#### Bug fixes

- Restricted slash-command autocomplete to the start of the prompt. Thanks [@OpeOginni](https://github.com/OpeOginni). ([#54857](https://github.com/anomalyco/opencode/pull/54857))
- Reported x64 emulation correctly when the TUI runs on Windows ARM64. ([#54984](https://github.com/anomalyco/opencode/pull/54984))
- Removed the stale `todowrite` label from tool output. ([#53966](https://github.com/anomalyco/opencode/pull/53966))

### Desktop

#### Improvements

- Added per-project auto-accept permission overrides under **Settings → Projects**, with `mod+shift+a` controlling the current project. ([#54839](https://github.com/anomalyco/opencode/pull/54839))
- Added a native **Windows (ARM64)** option to the download page. ([#54971](https://github.com/anomalyco/opencode/pull/54971))

#### Bug fixes

- Bundled native ARM64 terminal and CLI binaries in Windows ARM64 desktop builds, and moved emulated x64 installations to native ARM64 updates. Thanks [@mweinbach](https://github.com/mweinbach). ([#54689](https://github.com/anomalyco/opencode/pull/54689), [#54983](https://github.com/anomalyco/opencode/pull/54983))
- Included subagent sessions in displayed session costs. ([#55052](https://github.com/anomalyco/opencode/pull/55052))
- Loaded image and audio attachments in the review panel and opened video previews in an in-window theatre view. ([#55015](https://github.com/anomalyco/opencode/pull/55015), [#54696](https://github.com/anomalyco/opencode/pull/54696))
- Showed submitted prompts immediately and kept the **Working** marker above undelivered steers. ([#54047](https://github.com/anomalyco/opencode/pull/54047), [#55023](https://github.com/anomalyco/opencode/pull/55023))
- Fixed tab closing when collapsed side-panel tabs exist and restored focus correctly after stacked dialogs close. ([#54695](https://github.com/anomalyco/opencode/pull/54695), [#55038](https://github.com/anomalyco/opencode/pull/55038))

### SDK

#### Improvements

- Added request-body encoding and model/provider cache-format fields to generated client types. ([#54932](https://github.com/anomalyco/opencode/pull/54932), [#54945](https://github.com/anomalyco/opencode/pull/54945))
- Exported `CredentialApi` from the Promise client API. ([#52797](https://github.com/anomalyco/opencode/pull/52797))

### Extensions

#### Improvements

- Added an optional official Figma plugin with its MCP connection and six bundled Figma skills. ([#55049](https://github.com/anomalyco/opencode/pull/55049), [#55061](https://github.com/anomalyco/opencode/pull/55061))
- Exposed `credential.activate` to Effect and Promise server plugins. Thanks [@remorses](https://github.com/remorses). ([#52797](https://github.com/anomalyco/opencode/pull/52797))

#### Bug fixes

- Converted rejected Promise-based plugin tools into normal tool failures instead of crashing their execution path. ([#54913](https://github.com/anomalyco/opencode/pull/54913))
- Fixed the VS Code extension launching the V2 CLI with the removed `--port` argument. Thanks [@uyencss](https://github.com/uyencss). ([#49084](https://github.com/anomalyco/opencode/pull/49084))

## v2.0.27 — 2026-10-12

### Highlights

- **Built-In Worktree Tools**: Ask OpenCode to use `worktree_create`, `worktree_list`, and `worktree_remove` in Code Mode. You can create isolated worktrees, move sessions into them, and remove them with normal edit approval. ([#53981](https://github.com/anomalyco/opencode/pull/53981))
- **Safer Remote Pairing**: The first `opencode pair --remote` now warns that it will expose your server and asks for confirmation. For non-interactive use, pass `opencode pair --remote --yes`. ([#54561](https://github.com/anomalyco/opencode/pull/54561))
- **Installable Web App**: Use Chrome or Edge’s **Install** button to install the OpenCode web app, including when it runs behind an authenticating proxy. ([#53905](https://github.com/anomalyco/opencode/pull/53905))
- **Clear Session Failures**: Desktop and TUI timelines now show execution errors that happen before or between model steps instead of ending without an explanation. ([#53826](https://github.com/anomalyco/opencode/pull/53826))
- **Automatic Project Cleanup**: Projects whose directories no longer exist are automatically hidden from the project list. Opening the directory again restores the project. ([#54354](https://github.com/anomalyco/opencode/pull/54354))

### Core

#### Improvements

- Added the built-in Code Mode tools `opencode.worktree_create`, `opencode.worktree_list`, and `opencode.worktree_remove`. Removing a worktree requires edit approval, and `force: true` can discard modified or untracked files. ([#53981](https://github.com/anomalyco/opencode/pull/53981))
- Added confirmation before `opencode pair --remote` first enables internet access, plus `--yes`/`-y` for scripts and other non-interactive use. ([#54561](https://github.com/anomalyco/opencode/pull/54561))
- Automatically archived projects when all known directories disappear. Reopening a project restores it, while surviving clones and linked worktrees keep it active. ([#54354](https://github.com/anomalyco/opencode/pull/54354))
- Raised the ChatGPT OAuth input limit for `gpt-6.1-sol` and `gpt-6.1-sol-fast` to 500,000 tokens. ([#54668](https://github.com/anomalyco/opencode/pull/54668))
- Added Vertex AI routes for Interactions and Mistral models. ([#54175](https://github.com/anomalyco/opencode/pull/54175), [#54058](https://github.com/anomalyco/opencode/pull/54058))

#### Bug fixes

- Fixed updater detection for symlinked home directories and package-manager installations, increased probe timeouts, and now report unavailable updates clearly when the installation method cannot be detected. ([#54609](https://github.com/anomalyco/opencode/pull/54609), [#54622](https://github.com/anomalyco/opencode/pull/54622), [#54672](https://github.com/anomalyco/opencode/pull/54672))
- Fixed GitHub Copilot routing for Gemini, Anthropic, and Responses models when live model metadata is unavailable, and accepted interleaved Claude reasoning values. ([#54208](https://github.com/anomalyco/opencode/pull/54208), [#54210](https://github.com/anomalyco/opencode/pull/54210), [#54201](https://github.com/anomalyco/opencode/pull/54201))
- Fixed Google Vertex Application Default Credentials when `CLOUDSDK_CONFIG` points to a custom gcloud configuration directory. Thanks [@H-Max](https://github.com/H-Max). ([#54164](https://github.com/anomalyco/opencode/pull/54164))
- Prevented ChatGPT token-sharing sessions from sending unsupported mid-session reasoning-effort updates. ([#54085](https://github.com/anomalyco/opencode/pull/54085))
- Blocked `file://` access through Code Mode’s `fetch`, which now returns a clear filesystem-access error. Thanks [@ferdinandyb](https://github.com/ferdinandyb). ([#54510](https://github.com/anomalyco/opencode/pull/54510))
- Fixed remote workspace file operations so driver-provided filesystem overrides are used correctly.
- Preserved subagent notifications when location services are evicted, and propagated well-known configuration updates across locations with bounded HTTP timeouts. ([#54072](https://github.com/anomalyco/opencode/pull/54072), [#53821](https://github.com/anomalyco/opencode/pull/53821))

### TUI

#### Bug fixes

- Displayed session execution failures that occur before or between model steps directly in the timeline. ([#53826](https://github.com/anomalyco/opencode/pull/53826))
- Preserved a saved session’s unavailable model selection instead of silently replacing it with a fallback. ([#53822](https://github.com/anomalyco/opencode/pull/53822))
- Added syntax highlighting for C++ module interface files such as `.cppm`, `.ixx`, and `.cxxm`. ([#53853](https://github.com/anomalyco/opencode/pull/53853))
- Summarized integrations with multiple credentials as a connection count, preventing long labels from crowding the integration name. ([#54054](https://github.com/anomalyco/opencode/pull/54054))

### Desktop

#### Improvements

- Made the web app installable from Chrome and Edge, including deployments behind cookie-based authenticating proxies. ([#53905](https://github.com/anomalyco/opencode/pull/53905))
- Updated the session column layout and text wrapping for clearer long content. ([#54020](https://github.com/anomalyco/opencode/pull/54020))

#### Bug fixes

- Displayed session execution failures that occur before or between model steps directly in the timeline. ([#53826](https://github.com/anomalyco/opencode/pull/53826))
- Fixed command-palette selection so newly arriving higher-ranked results become active until you explicitly choose a result. ([#54275](https://github.com/anomalyco/opencode/pull/54275))
- Preserved bold, code, emphasis, and strike-through formatting inside Markdown link labels. ([#54451](https://github.com/anomalyco/opencode/pull/54451))
- Fixed timeline file links and complete patch rendering, including unusual filenames and patches whose original alignment can be reused. ([#53641](https://github.com/anomalyco/opencode/pull/53641), [#54017](https://github.com/anomalyco/opencode/pull/54017))
- Showed complete tool error text when an error is expanded. ([#53816](https://github.com/anomalyco/opencode/pull/53816))
- Fixed browser-panel controls, page visibility, corner masks, and closed side-region overlays. ([#53907](https://github.com/anomalyco/opencode/pull/53907), [#54038](https://github.com/anomalyco/opencode/pull/54038), [#52461](https://github.com/anomalyco/opencode/pull/52461), [#54052](https://github.com/anomalyco/opencode/pull/54052))
- Made the third-party notices dialog scrollable. ([#53911](https://github.com/anomalyco/opencode/pull/53911))

### SDK

#### Improvements

- Added startup plugin seeding to Effect embedded hosts and workerd through `OpenCode.create({ plugins })` and `OpenCodeWorkerd.create({ plugins })`.
- Re-exported `WorkspaceDriver`, `EnvironmentDriver`, and `EnvironmentFiles` from `@opencode/sdk/effect`.

#### Bug fixes

- Ensured embedded hosts activate supplied plugins before model discovery, generation, and recovery begin. ([#54219](https://github.com/anomalyco/opencode/pull/54219))

### Extensions

#### Improvements

- Extended `BridgeLayout` with viewport dimensions and optional border information so native extension surfaces can track window resizing and preserve rounded card borders.

#### Bug fixes

- Kept desktop browser-panel corner masks and borders aligned while resizing or using custom themes. ([#52461](https://github.com/anomalyco/opencode/pull/52461))
- Kept the browser site button clickable after the embedded page takes focus. ([#53907](https://github.com/anomalyco/opencode/pull/53907))

## v2.0.26 — 2026-10-08

### Highlights

- **Google Cloud Credentials for Vertex**: Run `/connect`, choose **Vertex**, then select **Google Cloud credentials (gcloud auth or environment)** to use Application Default Credentials. You can choose or enter the Google Cloud project and location. ([#53798](https://github.com/anomalyco/opencode/pull/53798))
- **Faster, Safer Session Snapshots**: Session snapshots now add less overhead, recover from interrupted or concurrent captures, restore large selections faster, and pack stored objects to reduce disk usage. ([#51996](https://github.com/anomalyco/opencode/pull/51996))
- **Working Transcript Links**: You can click links anywhere in a transcript, including any row of a wrapped URL. Hyperlinks also work in more terminals, and `FORCE_HYPERLINK=1` can enable them when automatic detection does not. ([#53903](https://github.com/anomalyco/opencode/pull/53903), [#53904](https://github.com/anomalyco/opencode/pull/53904))
- **Step 5 Preview Free**: You can now select **Step 5 Preview Free** from OpenCode’s free model lineup for a limited time.

### Core

#### Improvements

- Added **Google Cloud credentials (gcloud auth or environment)** to the Vertex connection flow, with project and location choices discovered from environment variables, gcloud configurations, and Application Default Credentials. ([#53798](https://github.com/anomalyco/opencode/pull/53798))
- Reduced session snapshot overhead, accelerated multi-file restores, made capture resilient to crashes and concurrent processes, and added lossless background packing of snapshot objects. ([#51996](https://github.com/anomalyco/opencode/pull/51996))
- Added **Step 5 Preview Free** to OpenCode’s free models for a limited time and removed the retired **Fledge Alpha Free** listing.

#### Bug fixes

- Prevented working-tree diffs from timing out or stalling the server in repositories with many untracked files by batching Git operations. ([#53449](https://github.com/anomalyco/opencode/pull/53449))
- Fixed large revert selections failing when their paths exceeded the operating system’s command-line limit. ([#53956](https://github.com/anomalyco/opencode/pull/53956))
- Fixed snapshot and undo handling for literal filenames containing Git pathspec characters, corrupted or locked snapshot indexes, concurrent captures, and project directories whose names begin with `..`. ([#51996](https://github.com/anomalyco/opencode/pull/51996))
- Changed `opencode service` remote-access URLs to use a persistent random subdomain rather than a predictable route. Disabling and re-enabling remote access generates a new address. ([#53962](https://github.com/anomalyco/opencode/pull/53962))

### TUI

#### Improvements

- Enabled OSC 8 hyperlinks in more terminals, including VS Code and other xterm.js terminals, Zed, mintty, and newer VTE terminals; `FORCE_HYPERLINK=1` now overrides terminal detection. ([#53904](https://github.com/anomalyco/opencode/pull/53904))

#### Bug fixes

- Fixed transcript links not opening when clicked, including URLs wrapped across multiple rows. ([#53903](https://github.com/anomalyco/opencode/pull/53903))
- Kept activity summaries in place when expanding or collapsing details with `session.verbosity: "low"`. ([#52357](https://github.com/anomalyco/opencode/pull/52357))
- Prevented the home-screen version footer from overlapping keyboard hints in short terminals. Thanks [@fihaaade](https://github.com/fihaaade). ([#53891](https://github.com/anomalyco/opencode/pull/53891))
