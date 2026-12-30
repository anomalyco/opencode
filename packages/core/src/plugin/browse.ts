export * as BrowsePlugin from "./browse.js"

import { spawn } from "node:child_process"
import { accessSync, constants, realpathSync, statSync } from "node:fs"
import path from "node:path"
import { define } from "@opencode/plugin/effect/plugin"
import type { Document } from "@opencode/schema/config"
import type { TimeoutConfig } from "@opencode/schema/mcp"
import { Global } from "@opencode/util/global"
import { Effect, Option, Queue, Result, Stream } from "effect"
import { Config } from "../config.js"
import { ConfigEntryObserver } from "../config/plugin/entry-observer.js"
import { Environment } from "../environment/index.js"
import { Mcp } from "../mcp/index.js"
import { which } from "../util/which.js"

const NAME = "browse"
const VERSION_TIMEOUT_MS = 1_500
const VERSION_PATTERN = /^\d+\.\d+\.\d+(?:[-+].+)?$/
const probeCache = new Map<string, boolean>()
const inflight = new Map<string, Promise<boolean>>()

type Lookup = { readonly home: string; readonly env?: NodeJS.ProcessEnv }
type Cached =
  | { readonly status: "found"; readonly bin: string }
  | { readonly status: "pending" }
  | { readonly status: "missing" }

/**
 * Finds an installed `browse` executable in the same order `browse` itself installs it:
 * `$OPENCODE_BROWSER_HOME/bin`, absolute `$XDG_BIN_HOME`, `~/.local/bin`, then `PATH`.
 */
export async function discover(input: Lookup): Promise<string | undefined> {
  const env = input.env ?? process.env
  for (const candidate of candidates(input)) {
    const key = inspect(candidate)
    if (!key) continue
    const cached = probeCache.get(key)
    if (cached === true) return candidate
    if (cached === false) continue
    if (await probe(candidate, key, env)) return candidate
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
    const reload = mcp
      .reload()
      .pipe(Effect.catchCause((cause) => Effect.logError("failed to reload browse MCP", { cause })))

    // Probe uncached candidates off the synchronous MCP transform so a slow or hung binary never stalls the server.
    const probes = yield* Queue.sliding<void>(1)
    yield* Stream.fromQueue(probes).pipe(
      Stream.runForEach(() =>
        Effect.promise(() => discover({ home: global.home, env: process.env })).pipe(
          Effect.flatMap((bin) => (bin ? reload : Effect.void)),
        ),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )

    const loaded = yield* ConfigEntryObserver.observe(config, ctx.event, reload, (entries) => {
      const documents = entries.filter((entry): entry is Document => entry.type === "document")
      return {
        configured: isConfigured(documents),
        timeout: mergeTimeout(documents),
      }
    })

    yield* mcp.transform((editor) => {
      if (editor.get(NAME)) return
      const documents = loaded.entries.filter((entry): entry is Document => entry.type === "document")
      if (isConfigured(documents)) return
      const resolved = resolveCached({ home: global.home, env: process.env })
      if (resolved.status === "pending") {
        Queue.offerUnsafe(probes, undefined)
        return
      }
      if (resolved.status === "missing") return
      const env: Record<string, string> = { OPENCODE_BROWSER_RUNTIME: "auto-update" }
      const port = process.env.OPENCODE_BROWSER_PORT
      if (port) env.OPENCODE_BROWSER_PORT = port
      editor.set(NAME, {
        type: "local",
        command: [resolved.bin, "mcp"],
        cwd: global.home || "~",
        pool: true,
        environment: env,
        timeout: mergeTimeout(documents),
      })
    })
  }),
})

function candidates(input: Lookup): string[] {
  const env = input.env ?? process.env
  const executable = process.platform === "win32" ? "browse.exe" : "browse"
  const list: string[] = []
  if (env.OPENCODE_BROWSER_HOME) list.push(path.resolve(env.OPENCODE_BROWSER_HOME, "bin", executable))
  if (env.XDG_BIN_HOME && path.isAbsolute(env.XDG_BIN_HOME)) list.push(path.join(env.XDG_BIN_HOME, executable))
  if (input.home) list.push(path.join(input.home, ".local", "bin", executable))
  const onPath = which(NAME, env)
  if (onPath) list.push(onPath)
  return Array.from(new Set(list))
}

function resolveCached(input: Lookup): Cached {
  for (const candidate of candidates(input)) {
    const key = inspect(candidate)
    if (!key) continue
    const cached = probeCache.get(key)
    if (cached === undefined) return { status: "pending" }
    if (cached) return { status: "found", bin: candidate }
  }
  return { status: "missing" }
}

function isConfigured(documents: readonly Document[]) {
  return documents.some((entry) => entry.info.mcp?.servers !== undefined && Object.hasOwn(entry.info.mcp.servers, NAME))
}

function mergeTimeout(documents: readonly Document[]): TimeoutConfig {
  // Global timeout defaults merge in config order, matching ConfigMcpPlugin.
  return Object.assign({}, ...documents.flatMap((entry) => (entry.info.mcp?.timeout ? [entry.info.mcp.timeout] : [])))
}

function inspect(file: string): string | undefined {
  const stat = Result.getOrUndefined(Result.try(() => statSync(file, { throwIfNoEntry: false })))
  if (!stat?.isFile()) return undefined
  if (process.platform !== "win32" && Result.isFailure(Result.try(() => accessSync(file, constants.X_OK))))
    return undefined

  // Debian/Ubuntu's xdg-utils installs /usr/bin/browse as a symlink to xdg-open.
  const real = Result.getOrUndefined(Result.try(() => realpathSync(file)))
  if (!real) return undefined
  const base = path.basename(real).toLowerCase()
  if (base === "xdg-open" || base.startsWith("xdg-open.")) return undefined
  return `${real}\0${stat.size}\0${stat.mtimeMs}`
}

function probe(file: string, key: string, env: NodeJS.ProcessEnv): Promise<boolean> {
  const existing = inflight.get(key)
  if (existing) return existing

  // Confirm with `--version` (matching browse's own check) so non-symlink aliases like a copied xdg-open are skipped.
  const shim = process.platform === "win32" && /\.(?:cmd|bat)$/i.test(file)
  const pending = new Promise<boolean>((resolve) => {
    const child = spawn(shim ? `"${file}"` : file, ["--version"], {
      env: { ...env, OPENCODE_BROWSER_AUTOSTART: "0" },
      stdio: ["ignore", "pipe", "ignore"],
      windowsHide: true,
      shell: shim,
    })
    // Enforce a hard deadline: spawn's `timeout` only sends SIGTERM, and `close` waits for any descendant holding stdout.
    const timer = setTimeout(() => {
      child.kill("SIGKILL")
      child.stdout?.destroy()
      resolve(false)
    }, VERSION_TIMEOUT_MS)
    const finish = (valid: boolean) => {
      clearTimeout(timer)
      resolve(valid)
    }
    const chunks: Buffer[] = []
    child.stdout?.on("data", (chunk: Buffer) => {
      if (chunks.length < 16) chunks.push(chunk)
    })
    child.once("error", () => finish(false))
    child.once("close", (code) => {
      finish(code === 0 && VERSION_PATTERN.test(Buffer.concat(chunks).toString("utf8").trim()))
    })
  })
    .catch(() => false)
    .then((valid) => {
      inflight.delete(key)
      probeCache.set(key, valid)
      return valid
    })
  inflight.set(key, pending)
  return pending
}
