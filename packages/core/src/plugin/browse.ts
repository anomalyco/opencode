export * as BrowsePlugin from "./browse.js"

import { spawn } from "node:child_process"
import { accessSync, constants, realpathSync, statSync } from "node:fs"
import path from "node:path"
import { define } from "@opencode/plugin/effect/plugin"
import type { Document } from "@opencode/schema/config"
import type { TimeoutConfig } from "@opencode/schema/mcp"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { Global } from "@opencode/util/global"
import { Effect, Option, Queue, Result, Stream } from "effect"
import { Config } from "../config.js"
import { ConfigEntryObserver } from "../config/plugin/entry-observer.js"
import { Environment } from "../environment/index.js"
import { Mcp } from "../mcp/index.js"

const NAME = "browse"
const VERSION_TIMEOUT_MS = 3_000
const TIMEOUT_RETRY_MS = 30_000
const VERSION_PATTERN = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/
const probeCache = new Map<string, boolean>()
const timeoutUntil = new Map<string, number>()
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
  list.push(...pathCandidates(env))
  return Array.from(new Set(list))
}

function pathCandidates(env: NodeJS.ProcessEnv): string[] {
  const dirs = (env.PATH ?? env.Path ?? "")
    .split(path.delimiter)
    .map((dir) => dir.replace(/^"(.*)"$/, "$1"))
    .filter(Boolean)
  if (process.platform !== "win32") return dirs.map((dir) => path.join(dir, NAME))
  const exts = (env.PATHEXT ?? env.PathExt ?? process.env.PATHEXT ?? process.env.PathExt ?? ".COM;.EXE;.BAT;.CMD")
    .split(";")
    .map((ext) => ext.trim().toLowerCase())
    .filter(Boolean)
    .map((ext) => (ext.startsWith(".") ? ext : `.${ext}`))
  return dirs.flatMap((dir) => exts.map((ext) => path.join(dir, `${NAME}${ext}`)))
}

function resolveCached(input: Lookup): Cached {
  const now = Date.now()
  let pending = false
  for (const candidate of candidates(input)) {
    const key = inspect(candidate)
    if (!key) continue
    const cached = probeCache.get(key)
    if (cached === true) return { status: "found", bin: candidate }
    if (cached === false) continue
    // Keep scanning so an uncached or previously timed-out candidate cannot drop a valid binary later on PATH.
    const until = timeoutUntil.get(key)
    if (until === undefined || now >= until) pending = true
  }
  return pending ? { status: "pending" } : { status: "missing" }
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
  const pending = new Promise<"valid" | "invalid" | "timeout">((resolve) => {
    const child = spawn(shim ? `"${file}"` : file, ["--version"], {
      env: { ...CrossSpawnSpawner.stripOtelEnv(env), OPENCODE_BROWSER_AUTOSTART: "0" },
      stdio: ["ignore", "pipe", "ignore"],
      windowsHide: true,
      shell: shim,
    })
    // Enforce a hard deadline: spawn's `timeout` only sends SIGTERM, and `close` waits for any descendant holding stdout.
    const timer = setTimeout(() => {
      killProbe(child)
      child.stdout?.destroy()
      resolve("timeout")
    }, VERSION_TIMEOUT_MS)
    const finish = (result: "valid" | "invalid") => {
      clearTimeout(timer)
      resolve(result)
    }
    const chunks: Buffer[] = []
    child.stdout?.on("data", (chunk: Buffer) => {
      if (chunks.length < 16) chunks.push(chunk)
    })
    child.once("error", () => finish("invalid"))
    child.once("close", (code) => {
      const ok = code === 0 && VERSION_PATTERN.test(Buffer.concat(chunks).toString("utf8").trim())
      finish(ok ? "valid" : "invalid")
    })
  })
    .catch((): "invalid" => "invalid")
    .then((result) => {
      inflight.delete(key)
      if (result === "timeout") {
        timeoutUntil.set(key, Date.now() + TIMEOUT_RETRY_MS)
        return false
      }
      timeoutUntil.delete(key)
      const valid = result === "valid"
      probeCache.set(key, valid)
      return valid
    })
  inflight.set(key, pending)
  return pending
}

function killProbe(child: ReturnType<typeof spawn>) {
  if (process.platform !== "win32" || child.pid === undefined) {
    child.kill("SIGKILL")
    return
  }
  // Killing cmd.exe alone orphans grandchildren started by a hanging .cmd/.bat shim.
  const fallback = () => {
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL")
  }
  const killer = spawn("taskkill", ["/pid", String(child.pid), "/T", "/F"], {
    stdio: "ignore",
    windowsHide: true,
  })
  killer.once("error", fallback)
  killer.once("exit", (code) => {
    if (code !== 0) fallback()
  })
  killer.unref()
}
