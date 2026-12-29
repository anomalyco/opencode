# Contributing to OpenCode

The changes most likely to be accepted are:

- Bug fixes
- Additional LSPs and formatters
- LLM performance improvements
- Environment-specific fixes
- Missing standard behavior
- Documentation improvements

UI and core product features require design review before implementation. If you are unsure whether a change fits, ask a maintainer or choose an issue labeled [`help wanted`](https://github.com/anomalyco/opencode/issues?q=is%3Aissue%20state%3Aopen%20label%3Ahelp-wanted), [`good first issue`](https://github.com/anomalyco/opencode/issues?q=is%3Aissue%20state%3Aopen%20label%3A%22good%20first%20issue%22), [`bug`](https://github.com/anomalyco/opencode/issues?q=is%3Aissue%20state%3Aopen%20label%3Abug), or [`perf`](https://github.com/anomalyco/opencode/issues?q=is%3Aopen%20is%3Aissue%20label%3A%22perf%22).

Want to take on an issue? Leave a comment and a maintainer may assign it unless it is already being worked on.

> [!NOTE]
> PRs that ignore these guardrails will likely be closed.

## Adding Providers

New providers should rarely require OpenCode changes. Add the provider to [models.dev](https://github.com/anomalyco/models.dev) first.

## Development

OpenCode requires the Bun version in the `packageManager` field of [`package.json`](./package.json) or newer. From the repository root:

```bash
bun install
bun dev [directory]
```

`bun dev` runs the V2 CLI and TUI. Pass a directory to open another project, or `.` to open this repository.

To test a development TUI against your installed OpenCode V2 background service and live sessions:

```bash
bun run dev:live [directory]
```

Use `dev:live` when you need to keep the running service on its current version.
A plain `bun dev` can replace it if the worktree and service versions differ.
The live script uses the installed `opencode` CLI to locate the service and
passes `--server` explicitly, so a version mismatch produces a warning instead.
It connects to real sessions, so use a disposable session for testing.

Other interfaces have root scripts (run the backend alongside the client in separate terminals when developing against a local server):

```bash
bun dev serve --port 4096
bun run dev:desktop
bun run dev:site
```

For **OpenCode (Rune)** in `packages/desktop`, always run Cargo and `scripts/*` commands with `packages/desktop` as the working directory — never pass `--manifest-path packages/desktop/Cargo.toml` from the monorepo root:

```bash
# Fast native desktop iteration (macOS / Linux)
cd packages/desktop && scripts/dev-fast.sh
# Fast native desktop iteration (Windows PowerShell)
cd packages/desktop && pwsh scripts/dev-fast.ps1
# WebGPU browser app (wasm32)
cd packages/desktop && pwsh scripts/web.ps1
```

When compiling `packages/cli` (`cd packages/cli && bun run build` or `bun run build:node`), the build embeds the Rune Web bundle from `packages/desktop/target/web` (`index.html`, `boot.js`, `app.js`, `app_bg.wasm`). Build it first with `cd packages/desktop && pwsh scripts/web.ps1 -NoServe` (or point `OPENCODE_WEB_DIR` at a prebuilt bundle), or pass `--skip-web-ui` (`bun run script/build.ts --single --skip-web-ui`) for a headless CLI binary without embedded web UI assets.

### Packages

- `packages/schema`: shared wire and storage contracts
- `packages/core`: domain behavior and persistence
- `packages/protocol`: public API definitions
- `packages/server`: HTTP server and runtime composition
- `packages/client`: generated TypeScript clients
- `packages/cli`: command-line entrypoint and service lifecycle
- `packages/tui`: terminal interface
- `packages/desktop`: OpenCode (Rune) native desktop and WebGPU browser workspace (Rust)
- `packages/plugin`: plugin API

### Verification

Run typechecks, and tests where defined, from the affected package rather than the repository root:

```bash
cd packages/core
bun run test
bun typecheck
```

Follow package-specific instructions in nearby `AGENTS.md` files. Note that `packages/desktop` (OpenCode Rune) has no automated tests by policy; verify changes there by running the app and `cd packages/desktop && scripts/guardrails.sh` (or `pwsh scripts/guardrails.ps1` on Windows) — see [`packages/desktop/AGENTS.md`](./packages/desktop/AGENTS.md). After changing the public Protocol or Server `HttpApi`, run `bun run generate` from `packages/client`; never edit generated client files directly.

Follow the repository [style guide](./AGENTS.md).

## Pull Requests

### Link Issues When Required

Bug fixes, chores, and tests must reference an existing issue. Documentation, refactor, and feature PRs are exempt from the automated linked-issue check. When required, use `Fixes #123` or `Closes #123` in the PR description.

Before implementing new functionality, open a feature request describing the problem, why it belongs in OpenCode, and your proposed approach if you have one. Wait for design approval before opening the implementation PR.

Base branches on `dev`.

### Keep It Focused

- Keep PRs small and focused.
- Explain the problem and why the change fixes it.
- Check whether the functionality already exists.
- For UI changes, include before-and-after screenshots or video.
- For logic changes, explain what you tested and how a reviewer can verify it.

### Keep It Brief

Long, AI-generated PR descriptions and issues may be ignored. Write a short explanation in your own words. If the change cannot be explained briefly, the PR may be too large.

### Use Conventional Titles

Use `type(scope): summary`. Supported types are `feat`, `fix`, `docs`, `chore`, `refactor`, and `test`. The scope is optional.

Examples:

- `docs: update contributing guide`
- `fix(tui): restore scroll position`
- `feat(desktop): add workspace search`

## Issues

Bug reports and feature requests must use their issue templates. Blank issues are not allowed; ask support and how-to questions in the [Discord community](https://discord.gg/opencode).

Automated checks flag missing templates, placeholder text, AI-generated walls of text, and missing meaningful content. You have two hours to correct a flagged issue before it closes automatically. Ask a maintainer if an issue was flagged incorrectly.
