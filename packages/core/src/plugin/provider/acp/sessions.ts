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
import { AcpPermission } from "./permission.js"
import { AcpProbe } from "./probe.js"

export const IDLE_MS = 5 * 60 * 1000
/** How long a harness gets to answer `session/cancel` before its process is killed. */
export const CANCEL_GRACE_MS = 5_000

/** The turn was aborted and the harness did not stop in time. */
export class Cancelled extends Error {
  constructor(message: string) {
    super(message)
    this.name = "AcpCancelled"
  }
}

export interface Request {
  readonly target: AcpProbe.Target
  /** The opencode session. Without one the request gets a throwaway ACP session. */
  readonly sessionID: string | undefined
  readonly directory: string
  readonly model: string
  readonly system: string
  /** The newest user message: the harness keeps the rest of the history itself. */
  readonly text: string
  /**
   * The conversation so far, for a harness session that never saw it: sent once, as a block of its own, when a new ACP
   * session is opened for an opencode session that already has history and `session/load` cannot restore it. Absent
   * for a session without history.
   */
  readonly carryover?: string
  /** The agent's permission ruleset: Claude Code is started without the tools it denies. */
  readonly permissions?: AcpPermission.Ruleset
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
  readonly cancelGraceMs?: number
}

export interface Interface {
  readonly run: (request: Request, signal: AbortSignal) => Promise<Result>
  /**
   * Keeps the ACP sessions of an opencode session alive past the idle timeout while it has running child sessions or
   * background work, because a harness that stops loses what it holds. Release when none is left.
   */
  readonly hold: (sessionID: string, held: boolean) => void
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
  /** The harness restored the conversation itself with `session/load`, so no carry-over is needed. */
  readonly resumed: boolean
  model: string
  /** Hash of the system prompt the harness has: set once it was delivered and the prompt that carried it resolved. */
  delivered: string | undefined
}

/** What a stopped ACP session leaves behind, so a replacement can try `session/load` before falling back to a carry-over. */
interface Known {
  readonly acpSessionID: string
  readonly delivered: string | undefined
}

interface Entry {
  readonly key: string
  readonly sessionID: string | undefined
  readonly turn: { current: Turn | undefined }
  readonly timer: { current: ReturnType<typeof setTimeout> | undefined }
  live: Promise<Live> | undefined
  queue: Promise<unknown>
  pending: number
}

export function make(options: Options = {}): Interface {
  const idleMs = options.idleMs ?? IDLE_MS
  const graceMs = options.cancelGraceMs ?? CANCEL_GRACE_MS
  const entries = new Map<string, Entry>()
  const known = new Map<string, Known>()
  const held = new Set<string>()

  const arm = (entry: Entry) => {
    clearTimeout(entry.timer.current)
    entry.timer.current = setTimeout(() => {
      // Child sessions or a queued prompt still need what the harness holds.
      if (entry.pending > 0 || (entry.sessionID !== undefined && held.has(entry.sessionID))) return arm(entry)
      stop(entry)
    }, idleMs)
    entry.timer.current.unref()
  }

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

  const create = async (
    request: Request,
    turn: { current: Turn | undefined },
    onExit: () => void,
    previous: Known | undefined,
  ): Promise<Live> => {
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
    const meta = claude ? claudeMeta(request) : undefined
    const base = { cwd: request.directory, mcpServers, ...(meta ? { _meta: meta } : {}) }
    // A harness that kept the conversation restores it itself; anything that goes wrong falls back to a carry-over.
    const loaded =
      previous && connection.initialized.agentCapabilities?.loadSession === true
        ? await connection
            .guard(connection.rpc.loadSession({ ...base, sessionId: previous.acpSessionID }))
            .then((response) => ({ ...response, sessionId: previous.acpSessionID }))
            .catch(() => undefined)
        : undefined
    const created =
      loaded ??
      (await connection.guard(connection.rpc.newSession(base)).catch((error: unknown) => {
        bridge?.close()
        connection.close()
        if (AcpConnection.isAuthError(error)) throw new AcpConnection.AuthRequired(signedOut(request.target))
        throw error
      }))
    const option = AcpProbe.modelOption(created.configOptions)
    return {
      connection,
      acpSessionID: created.sessionId,
      modelConfigID: option?.id ?? "model",
      bridge,
      resumed: loaded !== undefined,
      model: option?.currentValue ?? "",
      // Claude Code got the system prompt with the session itself. A restored session already has the one it was given.
      delivered: claude ? hash(request.system) : loaded ? previous?.delivered : undefined,
    }
  }

  const spawn = (entry: Entry, request: Request) => {
    const attempt: Promise<Live> = create(
      request,
      entry.turn,
      () => {
        // A replaced session's process ending must not stop its successor.
        if (entry.live === attempt) stop(entry)
      },
      known.get(entry.key),
    )
    entry.live = attempt
    attempt.then(
      (live) => known.set(entry.key, { acpSessionID: live.acpSessionID, delivered: live.delivered }),
      () => {
        if (entry.live === attempt) stop(entry)
      },
    )
    return attempt
  }

  const release = (live: Live) => {
    live.bridge?.close()
    live.connection.close()
  }

  const execute = async (entry: Entry, request: Request, signal: AbortSignal): Promise<Result> => {
    if (signal.aborted) return { stopReason: "cancelled" }
    clearTimeout(entry.timer.current)
    const system = hash(request.system)
    const current = entry.live === undefined ? undefined : await entry.live
    // Claude Code takes its system prompt when the session is created, so a changed prompt (agent switch, reroute)
    // needs a new ACP session.
    const restart = current !== undefined && request.target.id === "claude" && current.delivered !== system
    if (restart) release(current)
    const spawned = entry.live === undefined || restart
    const live = await (spawned ? spawn(entry, request) : entry.live!)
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
    // A session that was just opened without its history gets it once, between the system prompt and the message.
    const carry = spawned && !live.resumed && request.carryover !== undefined
    const prompt = [
      ...(live.delivered === system ? [] : [{ type: "text" as const, text: request.system }]),
      ...(carry ? [{ type: "text" as const, text: request.carryover! }] : []),
      { type: "text" as const, text: request.text },
    ]
    entry.turn.current = { emit: request.emit, decide: request.decide }
    const grace = { timer: undefined as ReturnType<typeof setTimeout> | undefined, stop: () => {} }
    // A harness that ignores session/cancel must not hold the turn forever: after the grace period it is killed.
    const forced = new Promise<never>((_, reject) => {
      const cancel = () => {
        void rpc.cancel({ sessionId: live.acpSessionID }).catch(() => undefined)
        grace.timer = setTimeout(() => {
          stop(entry)
          reject(new Cancelled("The harness did not stop after session/cancel and was killed"))
        }, graceMs)
      }
      if (signal.aborted) return cancel()
      signal.addEventListener("abort", cancel, { once: true })
      grace.stop = () => signal.removeEventListener("abort", cancel)
    })
    return Promise.race([
      guard(rpc.prompt({ sessionId: live.acpSessionID, prompt })).then((response) => {
        live.delivered = system
        return { stopReason: response.stopReason, usage: response.usage }
      }),
      forced,
    ])
      .catch((error: unknown) => {
        if (AcpConnection.isAuthError(error)) throw new AcpConnection.AuthRequired(signedOut(request.target))
        throw error
      })
      .finally(() => {
        known.set(entry.key, { acpSessionID: live.acpSessionID, delivered: live.delivered })
        clearTimeout(grace.timer)
        grace.stop()
        entry.turn.current = undefined
      })
  }

  return {
    run: (request, signal) => {
      const key = request.sessionID === undefined ? undefined : `${request.target.id}:${request.sessionID}`
      // A session that moved to another harness ran turns this one never saw. Forget its other harness sessions so a
      // later switch back starts fresh and receives the carry-over instead of resuming stale history.
      if (key !== undefined)
        entries.forEach((other) => {
          if (other.sessionID !== request.sessionID || other.key === key) return
          stop(other)
          entries.delete(other.key)
          known.delete(other.key)
        })
      const existing = key === undefined ? undefined : entries.get(key)
      const entry: Entry = existing ?? {
        key: key ?? crypto.randomUUID(),
        sessionID: request.sessionID,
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
        arm(entry)
      })
    },
    hold: (sessionID, value) => {
      if (value) return void held.add(sessionID)
      held.delete(sessionID)
      // Whatever sat past its timeout only because it was held stops now.
      for (const entry of entries.values()) if (entry.sessionID === sessionID && entry.pending === 0) arm(entry)
    },
    remove: (sessionID) => {
      held.delete(sessionID)
      for (const entry of [...entries.values()]) {
        if (entry.sessionID !== sessionID) continue
        stop(entry)
        known.delete(entry.key)
      }
    },
    dispose: () => {
      held.clear()
      for (const entry of [...entries.values()]) stop(entry)
    },
  }
}

const hash = (text: string) => new Bun.CryptoHasher("sha256").update(text).digest("hex")

const signedOut = (target: AcpProbe.Target) => `Not signed in: run \`${AcpProbe.loginHint(target)}\` once`

/**
 * `_meta.claudeCode.options` for `session/new` (and `session/load`) on the claude harness. opencode's rules decide what
 * the agent may do, so Claude Code's own are kept out of it: `permissionMode: "default"` makes it ask for anything
 * not allowed (the ask comes back as `session/request_permission`, answered from the ruleset), `disallowedTools`
 * removes what the agent denies outright, and `settingSources: []` stops `~/.claude/settings.json` and project
 * settings from adding allow rules or bypass modes. The adapter spreads these options over its own defaults, which is
 * how it takes `systemPrompt` too; an adapter that ignored `settingSources` would still ask opencode before any tool
 * it does not allow in settings, but could not be narrowed beyond `disallowedTools`.
 */
function claudeMeta(request: Request) {
  return {
    claudeCode: {
      options: {
        systemPrompt: { type: "preset", preset: "claude_code", append: request.system },
        permissionMode: "default",
        disallowedTools: AcpPermission.disallowedTools(request.permissions ?? []),
        settingSources: [],
      },
    },
  }
}
