export * as AcpSessions from "./sessions.js"

import type {
  McpServer,
  RequestPermissionRequest,
  RequestPermissionResponse,
  SessionUpdate,
  StopReason,
  Usage,
} from "@agentclientprotocol/sdk"
import { AcpConnection } from "./connection.js"
import type { AcpMcp } from "./mcp.js"
import { AcpProbe } from "./probe.js"

export const IDLE_MS = 5 * 60 * 1000

export interface Request {
  readonly target: AcpProbe.Target
  /** The opencode session. Without one the request gets a throwaway ACP session. */
  readonly sessionID: string | undefined
  readonly directory: string
  readonly model: string
  readonly system: string
  /** The newest user message: the harness keeps the rest of the history itself. */
  readonly text: string
  /** Starts the `subagent` bridge, for a hive orchestrator. Used when the ACP session is created. */
  readonly bridge?: () => AcpMcp.Bridge
  readonly decide: (request: RequestPermissionRequest) => Promise<RequestPermissionResponse>
  readonly emit: (update: SessionUpdate) => void
}

export interface Result {
  readonly stopReason: StopReason
  readonly usage?: Usage | null
}

export interface Options {
  readonly idleMs?: number
}

export interface Interface {
  readonly run: (request: Request, signal: AbortSignal) => Promise<Result>
  /** Ends the ACP session of an opencode session, if it has one. */
  readonly remove: (sessionID: string) => void
  /** Kills every harness process. */
  readonly dispose: () => void
}

interface Turn {
  readonly emit: Request["emit"]
  readonly decide: Request["decide"]
}

interface Live {
  readonly connection: AcpConnection.Interface
  readonly acpSessionID: string
  readonly modelConfigID: string
  readonly bridge: AcpMcp.Bridge | undefined
  model: string
  primed: boolean
  dead: boolean
}

interface Entry {
  readonly key: string
  readonly turn: { current: Turn | undefined }
  readonly timer: { current: ReturnType<typeof setTimeout> | undefined }
  live: Promise<Live> | undefined
  queue: Promise<unknown>
  pending: number
}

export function make(options: Options = {}): Interface {
  const idleMs = options.idleMs ?? IDLE_MS
  const entries = new Map<string, Entry>()

  const stop = (entry: Entry) => {
    clearTimeout(entry.timer.current)
    if (entries.get(entry.key) === entry) entries.delete(entry.key)
    void entry.live?.then(
      (live) => {
        live.bridge?.close()
        live.connection.close()
      },
      () => undefined,
    )
  }

  const create = async (request: Request, turn: { current: Turn | undefined }, onExit: () => void): Promise<Live> => {
    const connection = await AcpConnection.open(
      { command: request.target.command, args: request.target.args, cwd: request.directory },
      {
        sessionUpdate: (notification) => turn.current?.emit(notification.update),
        requestPermission: async (permission) =>
          turn.current ? turn.current.decide(permission) : { outcome: { outcome: "cancelled" } },
      },
    )
    void connection.exited.then(onExit)
    const claude = request.target.id === "claude"
    const http = connection.initialized.agentCapabilities?.mcpCapabilities?.http === true
    const bridge = request.bridge && http ? request.bridge() : undefined
    const mcpServers: McpServer[] = bridge ? [bridge.server] : []
    const created = await connection
      .guard(
        connection.rpc.newSession({
          cwd: request.directory,
          mcpServers,
          // Claude Code keeps its own prompt and gets opencode's as an addition.
          ...(claude
            ? {
                _meta: {
                  claudeCode: {
                    options: { systemPrompt: { type: "preset", preset: "claude_code", append: request.system } },
                  },
                },
              }
            : {}),
        }),
      )
      .catch((error: unknown) => {
        bridge?.close()
        connection.close()
        if (AcpConnection.isAuthError(error)) throw new AcpConnection.AuthRequired(signedOut(request.target))
        throw error
      })
    const option = AcpProbe.modelOption(created.configOptions)
    return {
      connection,
      acpSessionID: created.sessionId,
      modelConfigID: option?.id ?? "model",
      bridge,
      model: option?.currentValue ?? "",
      primed: claude,
      dead: false,
    }
  }

  const execute = async (entry: Entry, request: Request, signal: AbortSignal): Promise<Result> => {
    clearTimeout(entry.timer.current)
    if (entry.live === undefined) {
      const attempt = create(request, entry.turn, () => stop(entry))
      entry.live = attempt
      attempt.catch(() => stop(entry))
    }
    const live = await entry.live
    if (signal.aborted) return { stopReason: "cancelled" }
    const rpc = live.connection.rpc
    const guard = live.connection.guard
    if (request.model && request.model !== live.model) {
      await guard(
        rpc.setSessionConfigOption({ sessionId: live.acpSessionID, configId: live.modelConfigID, value: request.model }),
      )
      live.model = request.model
    }
    // The harness has no way to tell the system prompt from the user's words, so for it this is a block of its own.
    const prompt = live.primed
      ? [{ type: "text" as const, text: request.text }]
      : [
          { type: "text" as const, text: request.system },
          { type: "text" as const, text: request.text },
        ]
    live.primed = true
    entry.turn.current = { emit: request.emit, decide: request.decide }
    const cancel = () => void rpc.cancel({ sessionId: live.acpSessionID }).catch(() => undefined)
    signal.addEventListener("abort", cancel, { once: true })
    return guard(rpc.prompt({ sessionId: live.acpSessionID, prompt }))
      .then((response) => ({ stopReason: response.stopReason, usage: response.usage }))
      .catch((error: unknown) => {
        if (AcpConnection.isAuthError(error)) throw new AcpConnection.AuthRequired(signedOut(request.target))
        throw error
      })
      .finally(() => {
        signal.removeEventListener("abort", cancel)
        entry.turn.current = undefined
      })
  }

  return {
    run: (request, signal) => {
      const key = request.sessionID === undefined ? undefined : `${request.target.id}:${request.sessionID}`
      const existing = key === undefined ? undefined : entries.get(key)
      const entry: Entry = existing ?? {
        key: key ?? crypto.randomUUID(),
        turn: { current: undefined },
        timer: { current: undefined },
        live: undefined,
        queue: Promise.resolve(),
        pending: 0,
      }
      if (!existing && key !== undefined) entries.set(key, entry)
      entry.pending++
      // One prompt at a time per ACP session; a later request waits for the earlier turn.
      const turn = entry.queue.then(() => execute(entry, request, signal))
      entry.queue = turn.catch(() => undefined)
      return turn.finally(() => {
        entry.pending--
        // One-shot sessions end with their request.
        if (key === undefined) return stop(entry)
        if (entries.get(key) !== entry || entry.pending > 0) return
        entry.timer.current = setTimeout(() => stop(entry), idleMs)
        entry.timer.current.unref()
      })
    },
    remove: (sessionID) => {
      for (const entry of [...entries.values()]) if (entry.key.endsWith(`:${sessionID}`)) stop(entry)
    },
    dispose: () => {
      for (const entry of [...entries.values()]) stop(entry)
    },
  }
}

const signedOut = (target: AcpProbe.Target) => `Not signed in: run \`${AcpProbe.loginHint(target)}\` once`
