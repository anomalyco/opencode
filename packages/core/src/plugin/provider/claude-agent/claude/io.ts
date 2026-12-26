export * as ClaudeIO from "./io.js"

import type { Options } from "@anthropic-ai/claude-agent-sdk"
import type { Transport } from "@modelcontextprotocol/client"
import type { StdioServerParameters } from "@modelcontextprotocol/client/stdio"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { readdir, realpath, stat } from "node:fs/promises"
import path from "node:path"
import { which } from "../../../../util/which.js"
import { ClaudeFork } from "./fork.js"
import { ClaudeSDK } from "./sdk.js"

export const isBatch = (executable: string) => /\.(?:cmd|bat)$/i.test(executable)

// Node and Bun reject spawning .cmd/.bat shims (such as npm's claude.CMD) without a shell with EINVAL.
// Native binaries and other platforms stay on the SDK's own spawn so it keeps stderr capture and debug files.
export function batchSpawn(executable: string): Options["spawnClaudeCodeProcess"] {
  if (process.platform !== "win32" || !isBatch(executable)) return undefined
  return (options) => {
    const child = CrossSpawnSpawner.spawn(options.command, options.args, {
      cwd: options.cwd,
      env: options.env,
      signal: options.signal,
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    })
    // Drain stderr so a noisy launcher cannot fill the pipe and stall stdout.
    child.stderr.resume()
    return child
  }
}

// Everything that reaches outside opencode. Tests swap it for a fake `claude`.
export interface Interface {
  // Undefined uses the SDK's own spawn
  readonly spawn?: Options["spawnClaudeCodeProcess"]
  readonly which: () => string | undefined
  // Before our isolation settings
  readonly env: () => Record<string, string | undefined>
  readonly directoryExists: (directory: string) => Promise<boolean>
  readonly executableStamp: (executable: string) => Promise<string | undefined>
  readonly sessionExists: (sessionID: string, configDir?: string) => Promise<boolean>
  readonly fork: (sessionID: string, messageID: string, configDir?: string) => Promise<ClaudeFork.Result | undefined>
  readonly remove: (sessionID: string, configDir?: string) => Promise<void>
  // Runs `claude` as an MCP server
  readonly transport: (server: StdioServerParameters) => Promise<Transport>
}

export const real: Interface = {
  which: () => process.env.OPENCODE_CLAUDE_PATH || which("claude") || undefined,
  env: () => process.env,
  directoryExists: (directory) =>
    stat(directory).then(
      (info) => info.isDirectory(),
      (error: NodeJS.ErrnoException) => error.code !== "ENOENT" && error.code !== "ENOTDIR",
    ),
  executableStamp: async (executable) => {
    const real = await realpath(executable).catch(() => undefined)
    if (!real) return undefined
    const info = await stat(real).catch(() => undefined)
    if (!info) return undefined
    const base = `${real}:${info.size}:${Math.trunc(info.mtimeMs)}`
    if (!isBatch(real)) return base
    // An npm upgrade can replace the package without rewriting its .cmd shim.
    const pkg = await stat(
      path.join(path.dirname(real), "node_modules", "@anthropic-ai", "claude-code", "package.json"),
    ).catch(() => undefined)
    return pkg ? `${base}:${pkg.size}:${Math.trunc(pkg.mtimeMs)}` : base
  },
  sessionExists: async (sessionID, configDir) => {
    if (configDir) {
      // Look for the transcript the way the SDK does. Loading the SDK in a worker for this would slow every resume.
      const projects = path.join(configDir, "projects")
      const folders = await readdir(projects).catch(() => [])
      for (const folder of folders) {
        const file = await stat(path.join(projects, folder, `${sessionID}.jsonl`)).catch(() => undefined)
        if (file && file.size > 0) return true
      }
      return false
    }
    const { getSessionInfo } = await ClaudeSDK.load()
    return (await getSessionInfo(sessionID)) !== undefined
  },
  fork: async (sessionID, messageID, configDir) => {
    if (!configDir) return helpers.fork(sessionID, messageID)
    try {
      return await inFolder(configDir, "fork", [sessionID, messageID])
    } catch (error) {
      // Without the worker, a fresh Claude session replays the history instead.
      if (error instanceof WorkerUnavailableError) return undefined
      throw error
    }
  },
  remove: (sessionID, configDir) =>
    configDir ? inFolder(configDir, "remove", [sessionID]) : helpers.remove(sessionID),
  transport: async (server) => {
    const { StdioClientTransport } = await import("@modelcontextprotocol/client/stdio")
    return new StdioClientTransport(server)
  },
}

class WorkerUnavailableError extends Error {}

export const helpers = {
  fork: ClaudeFork.create,
  remove: async (sessionID: string) => {
    const { deleteSession } = await ClaudeSDK.load()
    await deleteSession(sessionID)
  },
}

type HelperResult<Name extends keyof typeof helpers> = Awaited<ReturnType<(typeof helpers)[Name]>>

// The SDK's session helpers take no folder and read CLAUDE_CONFIG_DIR from process.env. A worker has its own, so they
// see another folder without changing it for other sessions.
async function inFolder<Name extends keyof typeof helpers>(
  configDir: string,
  name: Name,
  args: Parameters<(typeof helpers)[Name]>,
): Promise<HelperResult<Name>> {
  const { Worker } = await import("node:worker_threads")
  const worker = new Worker(new URL("./claude-folder-worker.js", import.meta.url), {
    env: { ...process.env, CLAUDE_CONFIG_DIR: configDir },
    workerData: { name, args },
  })
  return new Promise<HelperResult<Name>>((resolve, reject) => {
    worker.once("message", (reply) => {
      if ("error" in reply) return reject(reply.error)
      resolve(reply.value)
    })
    // The worker reports helper failures as messages, so an error here means it could not start.
    worker.once("error", (cause) =>
      reject(new WorkerUnavailableError("Claude folder worker failed to start", { cause })),
    )
    worker.once("exit", () => reject(new Error(`Claude session helper ${name} exited without a result`)))
  }).finally(() => worker.terminate())
}
