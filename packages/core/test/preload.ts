import fs from "fs"
import os from "os"
import path from "path"
import { leaksCredentials } from "./fixture/credentials"

process.env.OPENCODE_DB = ":memory:"
// Production settles file-triggered reloads for 5 s; tests that save a file and wait for the reload keep a 100 ms window.
process.env.OPENCODE_PLUGIN_RELOAD_DEBOUNCE_MS ??= "100"
// Git Bash exports SHELL=/usr/bin/bash. Windows tests expect the platform default shell, PowerShell.
if (process.platform === "win32") delete process.env.SHELL

// Direct `bun test` invocations bypass `packages/core/script/test.ts`.
// Isolate home and XDG roots before any module reads them.
if (!process.env.OPENCODE_TEST_HOME) {
  const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "oc-")))
  const temporary = path.join(home, "tmp")
  fs.mkdirSync(temporary)

  process.env.HOME = home
  process.env.OPENCODE_TEST_HOME = home
  process.env.XDG_CONFIG_HOME = path.join(home, ".config")
  process.env.XDG_DATA_HOME = path.join(home, ".local", "share")
  process.env.XDG_CACHE_HOME = path.join(home, ".cache")
  process.env.XDG_STATE_HOME = path.join(home, ".local", "state")
  process.env.OPENCODE_CONFIG_DIR = path.join(home, ".config", "opencode")
  for (const name of Object.keys(process.env).filter(leaksCredentials)) delete process.env[name]
  delete process.env.OPENCODE_CONFIG
  delete process.env.OPENCODE_CONFIG_CONTENT
  delete process.env.OPENCODE_FLAGS
  process.env.TMPDIR = temporary
  // Bun reads HOME once at startup, so os.homedir() would still return the real home.
  os.homedir = () => home
  if (process.platform === "win32") {
    process.env.USERPROFILE = home
    process.env.TMP = temporary
    process.env.TEMP = temporary
  }

  process.once("exit", () => {
    try {
      fs.rmSync(home, { recursive: true, force: true, maxRetries: 3, retryDelay: 25 })
    } catch {}
  })
}

process.env.NPM_CONFIG_AUDIT = "false"
