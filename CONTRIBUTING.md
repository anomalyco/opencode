# Contributing to OpenCode

Pull requests on this repository are restricted to collaborators. We could not keep up with the volume of incoming PRs, and leaving them open without review was unfair to the people who wrote them. We move faster by working from issues.

## How to Contribute

- **File an issue:** Report bugs and request features using the [issue templates](https://github.com/anomalyco/opencode/issues/new/choose). Search open and closed issues first to avoid duplicates. If you found the root cause or tested a fix, include a short diff in the issue body.
- **Build a plugin:** Add custom tools, hooks, and integrations using the [plugin API](https://opencode.ai/docs/plugins).
- **Add a provider or model:** New providers and models rarely require changes to OpenCode. Submit them to [models.dev](https://github.com/anomalyco/models.dev) instead.
- **Report a security issue:** Follow [`SECURITY.md`](./SECURITY.md) for private disclosure.

When a merged PR closes an issue you opened, we add a `Co-authored-by` trailer with your GitHub noreply email to credit you on the commit.

## Issues

Bug reports and feature requests must use their issue templates. Blank issues are not allowed. Ask support and how-to questions in the [Discord community](https://discord.gg/opencode).

Keep issues brief and in your own words, with your OpenCode version, OS, and minimal reproduction steps.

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

## Pull Requests (Collaborators)

Base branches on `dev`. Follow [`AGENTS.md`](./AGENTS.md) for branch names, conventional commit and PR titles (`type(scope): summary`), linked-issue rules, and `Co-authored-by` trailers.
