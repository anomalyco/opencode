---
name: setup-dev
description: Set up a machine to develop and contribute to OpenCode (anomalyco/opencode). Use when the user asks to set up their PC/laptop for OpenCode development, bootstrap a fresh dev environment, install OpenCode build/test prerequisites (Bun, Node, native build tools, Playwright, Desktop/Electron), or fix a broken local setup.
---

# Setup OpenCode Dev Environment

Bootstrap a developer machine to build, run, and test `anomalyco/opencode` (`dev` branch). Follow the steps in order; do not skip the probe or the final smoke verification.

## Step 1: Probe the machine

Before installing or modifying anything, detect:

1. **OS, architecture, and shell** (`uname -s`, `uname -m`, `$SHELL`; on Windows, `$PSVersionTable` / Git Bash).
2. **Repository state**: whether the current directory is already an `anomalyco/opencode` checkout (and its current branch) or needs cloning.
3. **Installed toolchain**:
   - `git --version`, `git config user.name`, `git config user.email`
   - `gh --version` and `gh auth status` (for PR workflows)
   - `node -v` (needs >= 22; 24 recommended — required by `node-gyp` and `packages/desktop`'s `electron-vite`)
   - `bun --version` (must match or exceed `packageManager` in root `package.json` — read it from the repo or `https://raw.githubusercontent.com/anomalyco/opencode/dev/package.json` rather than hardcoding a version)
   - `python3 --version` (or `python --version`) and whether `setuptools` is importable (`python3 -c "import setuptools"` — Python 3.12+ removed `distutils`, which `node-gyp` requires)
   - `opencode --version` (optional; needed only for `bun run dev:live`)

Present a short status table (Present / Missing / Outdated) and ask **once** for:
- confirmation before installing system-wide tools,
- target clone path if not already in the repo, and
- which surfaces they plan to work on: **CLI/TUI**, **Web/App/Lab**, or **Desktop** (default to CLI/TUI + Web if unspecified).

**Done when:** Every tool above is probed and the user has confirmed the install plan (or all prerequisites are already satisfied).

## Step 2: Install core toolchain

Read [`platforms.md`](platforms.md) for the user's OS (macOS, Linux, Windows, or Nix via `flake.nix`) before running install commands.

Install only what Step 1 found missing or outdated:

1. **Git** and `user.name` / `user.email` if unset. On Windows, also set `git config --global core.longpaths true`.
2. **Node.js 24** (minimum 22) on `PATH`.
3. **Bun** at or above the version in `package.json`'s `packageManager` field.
4. **Native build toolchain** (C++ compiler + Python 3 with `setuptools`) if missing, so native packages (`node-pty`, `esbuild`, `electron`) install cleanly.
5. **GitHub CLI (`gh`)** if the user wants to open PRs from the terminal (`gh auth login`).

If a tool was just installed, refresh `PATH` in the current shell and confirm the version.

**Done when:** `git --version`, `node -v` (>= 22), and `bun --version` (>= `packageManager`) all succeed, and `git config user.name` and `user.email` are non-empty.

## Step 3: Clone and install dependencies

1. If not already inside `anomalyco/opencode`, clone the `dev` branch:
   ```bash
   git clone --branch dev https://github.com/anomalyco/opencode.git
   cd opencode
   ```
2. Install workspace dependencies from the repository root:
   ```bash
   bun install
   ```
   This installs `oxlint`, `ast-grep`, `turbo`, and `husky`, and runs `postinstall` (`bun run --cwd packages/core fix-node-pty`).
3. If `bun install` fails on a native module (`node-pty`, `node-gyp`, `distutils`), apply the matching fix in [`platforms.md`](platforms.md) and re-run `bun install`.

**Done when:** `bun install` exits 0 with no native build errors.

## Step 4: Configure selected targets

Install only what matches the user's chosen surfaces:

- **Web / App / Lab Playwright tests (`packages/app`, `packages/lab`, `packages/session-ui`):**
  ```bash
  bunx playwright install chromium
  ```
  On Linux, also install OS libraries: `bunx playwright install-deps chromium` (needs `sudo`).
- **Desktop (`packages/desktop`):**
  Electron downloads automatically on first `bun run dev:desktop`. Ensure `node` is on `PATH` (desktop's dev script spawns `node` for `electron-vite`). Check OS-specific desktop notes in [`platforms.md`](platforms.md) if on Linux or Windows.
- **Live TUI against installed server (`bun run dev:live`):**
  Requires an installed `opencode` CLI/desktop background service (`opencode service status`). Skip if they only need `bun dev` (which uses the isolated `local` dev channel).

**Done when:** Every requested target's prerequisites are installed.

## Step 5: Smoke-verify and hand off

Run fast, non-destructive checks from the repository root (never run `bun test` from the repo root — it intentionally exits 1):

1. Lint tooling: `bun run lint:changed`
2. Fast package typecheck + unit tests:
   ```bash
   cd packages/util && bun typecheck && bun test
   ```
3. If Playwright was installed, verify browser discovery without running the full suite:
   ```bash
   bun --cwd packages/app test:e2e:local -- --list | head -n 5
   ```

**Done when:** Every verification command exits 0. Finish with a concise summary listing installed versions and the exact dev commands for their surfaces:

| Surface | Command |
| --- | --- |
| CLI / TUI (local dev daemon) | `bun dev [dir]` |
| TUI against installed live server | `bun run dev:live [dir]` |
| Web UI (two terminals) | `bun dev serve --port 4096` and `bun --cwd packages/app dev -- --port 4444` |
| Desktop (Electron) | `bun run dev:desktop` |
| Component Lab | `bun --cwd packages/lab dev` |
| Full lint + typecheck | `bun run check` |

Point them to `CONTRIBUTING.md`, `AGENTS.md`, and sibling skills (`opencode-dev`, `unit-tests`, `tui-tests`, `app-e2e-tests`, `component-tests`) for day-to-day workflows.
