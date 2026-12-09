/**
 * CLI-specific environment variable types.
 *
 * Extends base types from common with CLI-specific vars for:
 * - Terminal/IDE detection
 * - Editor preferences
 * - Binary build configuration
 */

import type { BaseEnv } from '@codebuff/common/types/contracts/env'

/**
 * CLI-specific env vars for terminal/IDE detection and editor preferences.
 */
export type CliEnv = BaseEnv & {
  // Windows system paths
  SystemRoot?: string

  // Terminal detection (for tmux/screen passthrough)
  TERM?: string
  TMUX?: string
  STY?: string
  // Per-terminal theme evidence used by terminal-color-detection.ts (BaseEnv
  // already carries TERM_PROGRAM / TERM_BACKGROUND / COLORFGBG).
  TERM_PROGRAM_VERSION?: string
  XTERM_VERSION?: string

  // SSH/remote session detection
  SSH_CLIENT?: string
  SSH_TTY?: string
  SSH_CONNECTION?: string
  CODESPACES?: string
  // Cloud IDEs (reported as `cde` in the client descriptor)
  GITPOD_WORKSPACE_ID?: string
  CLOUD_SHELL?: string
  CODER?: string
  // Windows Subsystem for Linux (reported as `wsl`)
  WSL_DISTRO_NAME?: string

  // Where Bun extracts embedded native libraries (the terminal renderer)
  BUN_TMPDIR?: string

  // Display server detection (Linux headless check)
  DISPLAY?: string
  WAYLAND_DISPLAY?: string

  // Terminal-specific
  KITTY_WINDOW_ID?: string
  SIXEL_SUPPORT?: string
  ZED_NODE_ENV?: string
  ZED_TERM?: string
  ZED_SHELL?: string
  COLORTERM?: string

  // VS Code family detection
  VSCODE_THEME_KIND?: string
  VSCODE_COLOR_THEME_KIND?: string
  VSCODE_GIT_IPC_HANDLE?: string
  VSCODE_PID?: string
  VSCODE_CWD?: string
  VSCODE_NLS_CONFIG?: string

  // Cursor editor detection
  CURSOR_PORT?: string
  CURSOR?: string

  // JetBrains IDE detection
  JETBRAINS_REMOTE_RUN?: string
  IDEA_INITIAL_DIRECTORY?: string
  IDE_CONFIG_DIR?: string
  JB_IDE_CONFIG_DIR?: string

  // Editor preferences
  VISUAL?: string
  EDITOR?: string
  CODEBUFF_CLI_EDITOR?: string
  CODEBUFF_EDITOR?: string

  // Theme preferences
  OPEN_TUI_THEME?: string
  OPENTUI_THEME?: string

  // Codebuff CLI-specific (set during binary build)
  CODEBUFF_IS_BINARY?: string
  CODEBUFF_CLI_VERSION?: string
  CODEBUFF_CLI_TARGET?: string
  CODEBUFF_LOCAL_BUILD?: string
  CODEBUFF_RG_PATH?: string
  // Comma-separated registry publishers whose agents may run executable
  // handleSteps on this machine; read by the SDK (sdk/src/agent-publisher-trust.ts)
  CODEBUFF_TRUSTED_AGENT_PUBLISHERS?: string
  CODEBUFF_SCROLL_MULTIPLIER?: string
  CODEBUFF_PERF_TEST?: string
  CODEBUFF_TRACE?: string
  CODEBUFF_LAUNCHER_PID?: string
  // npm wrapper version that spawned this binary (cli/release-core/launcher.js)
  CODEBUFF_LAUNCHER_VERSION?: string
  // Toggle for mirroring CLI logs to the server's /api/logs sink (Axiom).
  CODEBUFF_SHIP_LOGS?: string
  // Set to 1/true to suppress the terminal-reset watchdog on machines where
  // the PowerShell process shape conflicts with endpoint-security policy.
  CODEBUFF_NO_TERMINAL_WATCHDOG?: string
  // Set to 1/true to load repository `.agents` files and mcp.json without the
  // interactive trust prompt (CI opt-in; see utils/agent-dir-trust.ts).
  CODEBUFF_TRUST_AGENT_DIRS?: string
  /** Absolute per-process override for isolated CLI settings and transcripts. */
  FREEBUFF_CONFIG_DIR?: string
  /** Local agentic-ads harness only (`scripts/local-agentic-ads`). */
  TEST_AGENTIC_ADS?: string
  TEST_AGENTIC_ADS_CAMPAIGN?: string

  // Read only for presence/shape by the client environment descriptor
  // (utils/client-environment.ts); never sent raw.
  TZ?: string
  HTTPS_PROXY?: string
  https_proxy?: string
  HTTP_PROXY?: string
  http_proxy?: string
  ALL_PROXY?: string
  all_proxy?: string
  NODE_TLS_REJECT_UNAUTHORIZED?: string
  NODE_EXTRA_CA_CERTS?: string
}
