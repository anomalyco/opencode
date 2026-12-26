export * as ClaudeIO from "./io.js"

import type { Options } from "@anthropic-ai/claude-agent-sdk"
import type { Transport } from "@modelcontextprotocol/client"
import type { StdioServerParameters } from "@modelcontextprotocol/client/stdio"
import { createHash } from "node:crypto"
import { readdir, readFile, realpath, stat } from "node:fs/promises"
import path from "node:path"
import { which } from "../../../../util/which.js"
import { ClaudeFork } from "./fork.js"
import { ClaudeSDK } from "./sdk.js"

// Everything that reaches outside opencode. Tests swap it for a fake `claude`.
export interface Interface {
  // Undefined uses the SDK's own spawn
  readonly spawn?: Options["spawnClaudeCodeProcess"]
  readonly which: () => string | undefined
  // Identifies the installed binary without running it, so upgrades refresh the saved model list
  readonly stamp: (executable: string) => Promise<string | undefined>
  // Before our isolation settings
  readonly env: () => Record<string, string | undefined>
  readonly directoryExists: (directory: string) => Promise<boolean>
  readonly sessionExists: (sessionID: string, configDir?: string) => Promise<boolean>
  readonly fork: (sessionID: string, messageID: string, configDir?: string) => Promise<ClaudeFork.Result | undefined>
  readonly remove: (sessionID: string, configDir?: string) => Promise<void>
  // Runs `claude` as an MCP server
  readonly transport: (server: StdioServerParameters) => Promise<Transport>
}

export const real: Interface = {
  which: () => process.env.OPENCODE_CLAUDE_PATH || which("claude") || undefined,
  stamp: async (executable) => {
    const target = await realpath(executable).catch(() => undefined)
    if (!target) return undefined
    const info = await stat(target).catch(() => undefined)
    if (!info) return undefined
    const base = `${target}:${info.size}:${info.mtimeMs}:${info.ino}`
    // npm can upgrade the package behind a Windows shim without rewriting the shim itself.
    if (!/\.(cmd|bat)$/i.test(target)) return base
    const dir = path.dirname(target)
    const manifest =
      (await readFile(path.join(dir, "node_modules", "@anthropic-ai", "claude-code", "package.json")).catch(
        () => undefined,
      )) ??
      (await readFile(path.join(dir, "..", "@anthropic-ai", "claude-code", "package.json")).catch(() => undefined))
    if (!manifest) return base
    return `${base}:${createHash("sha256").update(manifest).digest("hex")}`
  },
  env: () => process.env,
  directoryExists: (directory) =>
    stat(directory).then(
      (info) => info.isDirectory(),
      (error: unknown) => {
        const code = error !== null && typeof error === "object" && "code" in error ? error.code : undefined
        if (code === "ENOENT" || code === "ENOTDIR") return false
        throw error
      },
    ),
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
