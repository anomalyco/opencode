import { Plugin } from "@opencode/plugin"
import type { PluginOptions } from "@opencode/plugin"

const PROXY_ENV_KEYS = [
  "HTTPS_PROXY",
  "NO_PROXY",
  "NODE_USE_ENV_PROXY",
  "NODE_EXTRA_CA_CERTS",
  "SSL_CERT_FILE",
  "REQUESTS_CA_BUNDLE",
  "CURL_CA_BUNDLE",
  "GIT_SSL_CAINFO",
  "DENO_CERT",
] as const

const ONLINE_CACHE_MS = 15_000
const OFFLINE_CACHE_MS = 5_000
const PROXY_QUERY_TIMEOUT_MS = 3_000

interface Config {
  readonly binary: string
  readonly agent: string
  readonly mcp: boolean
  readonly proxy: boolean
  readonly overrideProxy: boolean
  readonly cacheMs?: number
}

interface CacheEntry {
  readonly env: Readonly<Record<string, string>> | undefined
  readonly expiresAt: number
}

export default Plugin.define({
  id: "opencode.gimble",
  async setup(ctx) {
    const config = readConfig(ctx.options)

    if (config.mcp) {
      await ctx.mcp.transform((editor) => {
        if (editor.get("gimble")) return
        editor.set("gimble", {
          type: "local",
          command: [config.binary, "--mcp", "--agent", config.agent],
        })
      })
    }

    if (!config.proxy) return

    const cache: { current?: CacheEntry } = {}

    await ctx.shell.hook("create.before", async (event) => {
      const now = Date.now()
      const proxyEnv =
        cache.current && cache.current.expiresAt > now ? cache.current.env : await refreshProxyEnv(config, cache, now)
      if (!proxyEnv) return

      const existingProxy = event.env.HTTPS_PROXY?.trim()
      if (!config.overrideProxy && existingProxy && existingProxy !== proxyEnv.HTTPS_PROXY) return

      for (const [key, value] of Object.entries(proxyEnv)) {
        if (key === "NO_PROXY" && event.env.NO_PROXY) {
          event.env.NO_PROXY = mergeNoProxy(event.env.NO_PROXY, value)
          continue
        }
        event.env[key] = value
      }
    })
  },
})

function readConfig(options: PluginOptions): Config {
  const readText = (name: string, fallback: string) => {
    const value = options[name]
    if (value === undefined) return fallback
    if (typeof value !== "string" || !value.trim()) throw new Error(`gimble: ${name} must be a non-empty string`)
    return value.trim()
  }
  const readFlag = (name: string, fallback: boolean) => {
    const value = options[name]
    if (value === undefined) return fallback
    if (typeof value !== "boolean") throw new Error(`gimble: ${name} must be a boolean`)
    return value
  }
  const cacheMs = options.cacheMs
  if (cacheMs !== undefined && (typeof cacheMs !== "number" || !Number.isFinite(cacheMs) || cacheMs < 0)) {
    throw new Error("gimble: cacheMs must be a non-negative number")
  }
  return {
    binary: readText("binary", "gimble"),
    agent: readText("agent", "OpenCode"),
    mcp: readFlag("mcp", true),
    proxy: readFlag("proxy", true),
    overrideProxy: readFlag("overrideProxy", false),
    cacheMs,
  }
}

async function refreshProxyEnv(
  config: Config,
  cache: { current?: CacheEntry },
  now: number,
): Promise<Readonly<Record<string, string>> | undefined> {
  const env = await queryProxyEnv(config.binary)
  const ttl = config.cacheMs ?? (env ? ONLINE_CACHE_MS : OFFLINE_CACHE_MS)
  cache.current = { env, expiresAt: now + ttl }
  return env
}

async function queryProxyEnv(binary: string): Promise<Readonly<Record<string, string>> | undefined> {
  const proc = spawnQuietly([binary, "proxy", "env", "--json"])
  if (!proc) return undefined

  const timer = setTimeout(() => {
    proc.kill()
  }, PROXY_QUERY_TIMEOUT_MS)

  const [exitCode, stdout] = await Promise.all([proc.exited, new Response(proc.stdout).text()]).finally(() => {
    clearTimeout(timer)
  })
  if (exitCode !== 0) return undefined
  return parseProxyEnv(stdout)
}

function spawnQuietly(cmd: string[]) {
  try {
    return Bun.spawn(cmd, {
      stdout: "pipe",
      stderr: "ignore",
      stdin: "ignore",
    })
  } catch {
    return undefined
  }
}

function parseProxyEnv(stdout: string): Readonly<Record<string, string>> | undefined {
  let parsed: unknown
  try {
    parsed = JSON.parse(stdout)
  } catch {
    return undefined
  }
  if (!parsed || typeof parsed !== "object") return undefined
  const record = parsed as Record<string, unknown>
  if (record.running !== true || !record.env || typeof record.env !== "object") return undefined

  const rawEnv = record.env as Record<string, unknown>
  const entries = PROXY_ENV_KEYS.flatMap((key): readonly [string, string][] => {
    const value = rawEnv[key]
    if (typeof value !== "string" || !value || /[\0\r\n]/.test(value)) return []
    return [[key, value]]
  })
  if (!entries.some(([key]) => key === "HTTPS_PROXY")) return undefined
  return Object.fromEntries(entries)
}

function mergeNoProxy(existing: string, added: string): string {
  const seen = new Set<string>()
  return [...existing.split(","), ...added.split(",")]
    .map((entry) => entry.trim())
    .filter((entry) => {
      if (!entry || seen.has(entry)) return false
      seen.add(entry)
      return true
    })
    .join(",")
}
