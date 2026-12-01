# OpenCode for VS Code

The official VS Code extension for [OpenCode](https://opencode.ai) — run OpenCode natively inside VS Code's sidebar or editor panel alongside a configurable background service or CLI terminal.

## Prerequisites

- [OpenCode CLI](https://opencode.ai) (`opencode` or `opencode-cli`) installed locally, **or** a running OpenCode server (for example inside a Dev Container or remote host) configured via `opencode.serverUrl`.

## Features

- **Native Sidebar & Editor Panel**: Persistent Activity Bar view (`OpenCode`) and side-by-side editor panel (`Cmd/Ctrl+Shift+Esc`) that survive layout changes, resizing, and tab switches.
- **Full OpenCode V2 Client**: Create, switch, fork, and delete sessions; share sessions seamlessly with the OpenCode TUI/CLI; stream Markdown responses, reasoning blocks, and tool calls live over SSE.
- **Model, Agent, & Slash Commands**: Switch agents and models/variants from the composer, autocomplete `/` slash commands, and search workspace files with `@`.
- **Inline Permissions & Forms**: Approve or reject permission prompts (`Allow Once`, `Always Allow`, `Reject`) and answer interactive forms directly inside VS Code.
- **Native Diff Review & File Links**: Inspect session file edits in VS Code's built-in side-by-side diff view (`Changes` tab) and jump straight to referenced `@file#line` locations.
- **Flexible Backend Modes (`opencode.serverMode`)**:
  - `auto` (default): Discovers or starts the local OpenCode background service automatically.
  - `external`: Connects directly to `opencode.serverUrl` (ideal for Docker/Dev Container or remote workflows).
  - `terminal`: Opens `opencode` in VS Code's integrated terminal.
- **Keybindings & Status Bar**:
  - `Cmd+Esc` (Mac) / `Ctrl+Esc` (Windows/Linux): Open or focus OpenCode.
  - `Cmd+Shift+Esc` / `Ctrl+Shift+Esc`: Open OpenCode in an editor tab.
  - `Cmd+Alt+K` / `Ctrl+Alt+K`: Insert the active file or line selection (`@path#start-end`).
  - Bottom Status Bar indicator showing connection, running state, or pending permissions.

## Development

1. `cd sdks/vscode && bun install`
2. `bun run compile` — runs typecheck (`tsc --noEmit`), ESLint, and esbuild for both `dist/extension.js` and `dist/webview.js`.
3. `bun test test/` — runs unit and live HTTP+SSE integration tests.
4. Press `F5` in VS Code (with `sdks/vscode` open) to launch an Extension Development Host window.
