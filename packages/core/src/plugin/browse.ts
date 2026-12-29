export * as BrowsePlugin from "./browse.js"

import { spawnSync } from "node:child_process"
import { accessSync, constants, realpathSync, statSync } from "node:fs"
import path from "node:path"
import { define } from "@opencode/plugin/effect/plugin"
import type { Document } from "@opencode/schema/config"
import type { TimeoutConfig } from "@opencode/schema/mcp"
import { Global } from "@opencode/util/global"
import { Effect, Option, Result } from "effect"
import { Config } from "../config.js"
import { ConfigEntryObserver } from "../config/plugin/entry-observer.js"
import { Environment } from "../environment/index.js"
import { Mcp } from "../mcp/index.js"
import { which } from "../util/which.js"

const NAME = "browse"
const VERSION_TIMEOUT_MS = 1_500
const VERSION_PATTERN = /^\d+\.\d+\.\d+(?:[-+].+)?$/
const probeCache = new Map<string, boolean>()

/**
 * Finds an installed `browse` executable in the same order `browse` itself installs it:
 * `$OPENCODE_BROWSER_HOME/bin`, absolute `$XDG_BIN_HOME`, `~/.local/bin`, then `PATH`.
 */
export function discover(input: { readonly home: string; readonly env?: NodeJS.ProcessEnv }): string | undefined {
  const env = input.env ?? process.env
  const executable = process.platform === "win32" ? "browse.exe" : "browse"
  const candidates: string[] = []
  if (env.OPENCODE_BROWSER_HOME) candidates.push(path.resolve(env.OPENCODE_BROWSER_HOME, "bin", executable))
  if (env.XDG_BIN_HOME && path.isAbsolute(env.XDG_BIN_HOME)) candidates.push(path.join(env.XDG_BIN_HOME, executable))
  if (input.home) candidates.push(path.join(input.home, ".local", "bin", executable))
  const onPath = which(NAME, env)
  if (onPath) candidates.push(onPath)

  const seen = new Set<string>()
  for (const candidate of candidates) {
    if (seen.has(candidate)) continue
    seen.add(candidate)
    if (isBrowse(candidate, env)) return candidate
  }
  return undefined
}

export const Plugin = define({
  id: "opencode.browse",
  effect: Effect.fn("BrowsePlugin")(function* (ctx) {
    const environment = yield* Effect.serviceOption(Environment.Service)
    if (Option.isSome(environment) && !environment.value.local) return

    const config = yield* Config.Service
    const global = yield* Global.Service
    const mcp = yield* Mcp.Service
    const loaded = yield* ConfigEntryObserver.observe(
      config,
      ctx.event,
      mcp.reload().pipe(Effect.catchCause((cause) => Effect.logError("failed to reload browse MCP", { cause }))),
      (entries) => {
        const documents = entries.filter((entry): entry is Document => entry.type === "document")
        return {
          configured: isConfigured(documents),
          timeout: mergeTimeout(documents),
        }
      },
    )

    yield* mcp.transform((editor) => {
      if (editor.get(NAME)) return
      const documents = loaded.entries.filter((entry): entry is Document => entry.type === "document")
      if (isConfigured(documents)) return
      const bin = discover({ home: global.home, env: process.env })
      if (!bin) return
      const env: Record<string, string> = { OPENCODE_BROWSER_RUNTIME: "auto-update" }
      const port = process.env.OPENCODE_BROWSER_PORT
      if (port) env.OPENCODE_BROWSER_PORT = port
      editor.set(NAME, {
        type: "local",
        command: [bin, "mcp"],
        cwd: global.home || "~",
        pool: true,
        environment: env,
        timeout: mergeTimeout(documents),
      })
    })
  }),
})

function isConfigured(documents: readonly Document[]) {
  return documents.some((entry) => entry.info.mcp?.servers !== undefined && Object.hasOwn(entry.info.mcp.servers, NAME))
}

function mergeTimeout(documents: readonly Document[]): TimeoutConfig {
  // Global timeout defaults merge in config order, matching ConfigMcpPlugin.
  return Object.assign({}, ...documents.flatMap((entry) => (entry.info.mcp?.timeout ? [entry.info.mcp.timeout] : [])))
}

function isBrowse(file: string, env: NodeJS.ProcessEnv): boolean {
  const stat = Result.getOrUndefined(Result.try(() => statSync(file, { throwIfNoEntry: false })))
  if (!stat?.isFile()) return false
  if (process.platform !== "win32" && Result.isFailure(Result.try(() => accessSync(file, constants.X_OK)))) return false

  // Debian/Ubuntu's xdg-utils installs /usr/bin/browse as a symlink to xdg-open.
  const real = Result.getOrUndefined(Result.try(() => realpathSync(file)))
  if (!real) return false
  const base = path.basename(real).toLowerCase()
  if (base === "xdg-open" || base.startsWith("xdg-open.")) return false

  const key = `${real}\0${stat.size}\0${stat.mtimeMs}`
  const cached = probeCache.get(key)
  if (cached !== undefined) return cached

  // Confirm with `--version` (matching browse's own check) so non-symlink aliases like a copied xdg-open are skipped.
  const shim = process.platform === "win32" && /\.(?:cmd|bat)$/i.test(file)
  const result = spawnSync(shim ? `"${file}"` : file, ["--version"], {
    env: { ...env, OPENCODE_BROWSER_AUTOSTART: "0" },
    stdio: ["ignore", "pipe", "ignore"],
    encoding: "utf8",
    timeout: VERSION_TIMEOUT_MS,
    windowsHide: true,
    shell: shim,
  })
  const valid = result.status === 0 && !result.error && VERSION_PATTERN.test((result.stdout ?? "").trim())
  probeCache.set(key, valid)
  return valid
}
