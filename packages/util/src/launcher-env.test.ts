import { expect, test } from "bun:test"
import { stripLauncherEnv } from "./launcher-env.js"

test("strips OPENCODE_LAUNCHER_ENV and its listed variables", () => {
  expect(
    stripLauncherEnv(
      {
        OPENCODE_LAUNCHER_ENV: "OPENCODE_PTY_BIN,,OPENCODE_RIPGREP_PATH,",
        OPENCODE_PTY_BIN: "/launcher/pty",
        OPENCODE_RIPGREP_PATH: "/launcher/rg",
        opencode_pty_bin: "/posix/lower",
        PATH: "/bin",
        UNSET: undefined,
      },
      "linux",
    ),
  ).toEqual({ opencode_pty_bin: "/posix/lower", PATH: "/bin" })
})

test("matches launcher variable names case-insensitively on Windows", () => {
  expect(
    stripLauncherEnv(
      {
        opencode_launcher_env: "OPENCODE_PTY_BIN,opencode_ripgrep_path",
        opencode_pty_bin: "C:\\launcher\\pty.exe",
        OPENCODE_RIPGREP_PATH: "C:\\launcher\\rg.exe",
        Path: "C:\\Windows",
      },
      "win32",
    ),
  ).toEqual({ Path: "C:\\Windows" })
})
