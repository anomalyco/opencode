export * as ClaudeSessions from "./sessions.js"

import type { Options, SDKMessage } from "@anthropic-ai/claude-agent-sdk"
import type {
  LanguageModelV3FunctionTool,
  LanguageModelV3Prompt,
  LanguageModelV3TextPart,
  LanguageModelV3ToolCallPart,
} from "@ai-sdk/provider"
import { Effect, Fiber, Semaphore } from "effect"
import { ClaudeIO } from "./io.js"
import { ClaudeProbe } from "./probe.js"
import type { ClaudeStatus } from "./status.js"
import { ClaudeQueryOptions } from "./query-options.js"
import { ClaudeSession } from "./session.js"
import { SessionRecord } from "../sync/record.js"
import { Checkpoints } from "../sync/checkpoints.js"
import { SyncDecision } from "../sync/decide.js"
import { CatchUp } from "../sync/catch-up.js"
import { ConvertClaudeStream } from "../language-model/convert-claude-stream.js"
import { ConvertToClaudeMessage } from "../language-model/convert-to-claude-message.js"
import { PendingTools } from "../tools/pending.js"
import { ToolNames } from "../tools/names.js"
import { ToolResult } from "../tools/result.js"

export const HANDOVER_MS = 10_000
export const IDLE_MS = 5 * 60_000

export interface Request {
  // Only primary calls have one. Side calls run in a throwaway process.
  readonly sessionID?: string
  // Native OpenCode fork lineage, or the session supplying a compaction/generate snapshot.
  readonly sourceID?: string
  readonly model: string
  readonly effort?: Options["effort"]
  readonly maxOutputTokens?: number
  readonly connection?: Readonly<Record<string, string>>
  readonly system: NonNullable<Options["systemPrompt"]>
  readonly prompt: LanguageModelV3Prompt
  readonly tools: readonly LanguageModelV3FunctionTool[]
  readonly emit: (message: SDKMessage) => void
}

interface LiveProcess {
  readonly session: ClaudeSession.Interface
  readonly pending: PendingTools.Interface
  model: string
  effort?: Options["effort"]
  // Settings that need a new process to change. Model and effort change on the running one.
  readonly launch: string
  waiting?: string[]
}

interface ToolContinuation {
  readonly end: number
  readonly results: Array<{ id: string; result: ToolResult.Result }>
}

interface Entry {
  readonly lock: Semaphore.Semaphore
  // Requests running or waiting for the lock.
  requests: number
  process?: LiveProcess
  record?: SessionRecord.Record
  resumeAt?: string
  configDir?: string
  idle?: Fiber.Fiber<void, never>
  active?: Fiber.Fiber<unknown, unknown>
}

export interface Interface {
  readonly run: (request: Request) => Effect.Effect<void, Error>
  // OpenCode stopped running the session, so a turn still waiting for tool results will not get them.
  readonly idle: (sessionID: string) => Effect.Effect<void>
  // Stops the session's process in the background. Its saved Claude session stays, so the next request resumes it.
  readonly retire: (sessionID: string) => Effect.Effect<void>
  // OpenCode deleted the session, so nothing can resume it.
  readonly remove: (sessionID: string) => Effect.Effect<void>
}

const launch = (request: Request) =>
  JSON.stringify([request.maxOutputTokens, request.connection, request.system, request.tools])

const toError = (error: unknown) => (error instanceof Error ? error : new Error(String(error)))
const attempt = <A>(run: () => Promise<A>) => Effect.tryPromise({ try: run, catch: toError })
const attemptSync = <A>(run: () => A) => Effect.try({ try: run, catch: toError })

export function registry() {
  const entries = new Map<string, Entry>()
  // Side calls share startup/draining with chat, but are tracked only until their request ends.
  const temporary = new Set<Entry>()
  let owners = 0
  let handover: Fiber.Fiber<void, never> | undefined

  const interrupt = Effect.fn("ClaudeSessions.interrupt")(function* (entry: Entry) {
    const process = entry.process
    if (!process) return
    yield* attempt(() => process.session.interrupt())
    process.pending.clear()
    process.waiting = undefined
  }, Effect.uninterruptible)

  const stop = Effect.fn("ClaudeSessions.stop")(function* (entry: Entry) {
    const process = entry.process
    if (!process) return
    yield* attempt(() => process.session.stop()).pipe(
      Effect.ensuring(
        Effect.sync(() => {
          process.pending.clear()
          entry.process = undefined
        }),
      ),
    )
  }, Effect.uninterruptible)

  // The registry outlives locations and an entry keeps the one that ran it in memory, so drop it once its process has
  // stopped. Its record is saved, so the next request resumes it. A waiting request keeps it, or the session could
  // get a second entry and process.
  const evict = (sessionID: string, entry: Entry) => {
    if (entry.process || entry.requests > 0 || entries.get(sessionID) !== entry) return
    entries.delete(sessionID)
  }

  const armIdle = Effect.fn("ClaudeSessions.armIdle")(function* (
    sessionID: string,
    entry: Entry,
    delay: number = IDLE_MS,
  ) {
    if (entry.idle) yield* Fiber.interrupt(entry.idle)
    entry.idle = yield* Effect.sleep(delay).pipe(
      Effect.andThen(
        entry.lock.withPermit(stop(entry).pipe(Effect.ensuring(Effect.sync(() => evict(sessionID, entry))))),
      ),
      Effect.catch((error) => Effect.logWarning(error)),
      Effect.forkDetach,
    )
  })

  const closeEntry = Effect.fn("ClaudeSessions.closeEntry")(function* (entry: Entry) {
    if (entry.active) yield* Fiber.interrupt(entry.active)
    // The active turn's finalizer can install a new idle timer.
    if (entry.idle) yield* Fiber.interrupt(entry.idle)
    yield* entry.lock.withPermit(stop(entry)).pipe(Effect.catch((error) => Effect.logWarning(error)))
  })

  const closeEntries = Effect.fn("ClaudeSessions.closeEntries")(function* () {
    for (const entry of [...entries.values(), ...temporary]) yield* closeEntry(entry)
    entries.clear()
  })

  const cancelHandover = Effect.fn("ClaudeSessions.cancelHandover")(function* () {
    if (!handover) return
    yield* Fiber.interrupt(handover)
    handover = undefined
  })

  const close = Effect.fn("ClaudeSessions.close")(function* () {
    yield* cancelHandover()
    yield* closeEntries()
  })

  const attach = Effect.fn("ClaudeSessions.attach")(function* (input: {
    readonly io: ClaudeIO.Interface
    readonly status: ClaudeStatus.Interface
    readonly storage: SessionRecord.Storage
    readonly directory: string
  }) {
    const scope = yield* Effect.scope
    const records = SessionRecord.make(input.storage)
    owners++
    yield* cancelHandover()
    yield* Effect.addFinalizer(() =>
      Effect.gen(function* () {
        owners--
        if (owners !== 0) return
        if (entries.size === 0 && temporary.size === 0) return
        handover = yield* Effect.sleep(HANDOVER_MS).pipe(Effect.andThen(closeEntries()), Effect.forkDetach)
      }),
    )

    const open = Effect.fn("ClaudeSessions.open")(function* (entry: Entry, request: Request) {
      const starting = !entry.process
      // A cancel can only land while waiting for ready, so a started process is always recorded and stopped.
      const opened = yield* Effect.uninterruptibleMask((restore) =>
        Effect.gen(function* () {
          if (!entry.process) {
            const executable = input.io.which()
            if (!executable) {
              yield* input.status.report({ type: "missing" })
              return yield* Effect.fail(new Error("Install Claude Code and run `claude auth login` first"))
            }
            // The SDK turns a spawn ENOENT/ENOTDIR from a missing cwd into a libc mismatch on the binary.
            const exists = yield* attempt(() => input.io.directoryExists(input.directory))
            if (!exists) {
              return yield* Effect.fail(
                new Error(`Session directory "${input.directory}" no longer exists. Use /cd to move the session.`),
              )
            }
            const pending = PendingTools.make()
            const session = yield* attempt(async () =>
              ClaudeSession.start(
                await ClaudeQueryOptions.session({
                  executable,
                  io: input.io,
                  connection: request.connection,
                  directory: input.directory,
                  model: request.model,
                  effort: request.effort,
                  maxOutputTokens: request.maxOutputTokens,
                  system: request.system,
                  tools: request.tools,
                  pending,
                  persist: request.sessionID !== undefined,
                  resume: entry.record?.claudeSessionID,
                  resumeAt: entry.resumeAt,
                }),
              ),
            )
            entry.process = { session, pending, model: request.model, effort: request.effort, launch: launch(request) }
          }
          const process = entry.process
          const probe = yield* restore(
            attempt(() => process.session.ready).pipe(
              Effect.timeoutOrElse({
                duration: "60 seconds",
                orElse: () => Effect.fail(new Error("claude did not start within 60 seconds")),
              }),
            ),
          ).pipe(Effect.onError(() => stop(entry).pipe(Effect.ignore)))
          return { process, probe }
        }),
      )
      const process = opened.process
      // Apply controls before sending input or releasing parked tool results.
      const switching = process.model !== request.model
      if (switching) {
        yield* attempt(() => process.session.setModel(request.model))
        process.model = request.model
      }
      if (starting || switching) {
        const configDir = request.connection?.CLAUDE_CONFIG_DIR
        const loggedIn = ClaudeProbe.isLoggedIn(opened.probe.account)
        const report = (window?: number) => {
          const context = window ? { id: request.model, window } : undefined
          if (starting)
            return input.status.report({ type: "ready", probe: opened.probe, configDir, fromChat: true, context })
          if (context) return input.status.report({ type: "context", configDir, context })
          return Effect.void
        }
        if (request.sessionID && loggedIn && ClaudeProbe.supportsContext(opened.probe.version)) {
          // Start the control on the selected model, but don't hold the prompt for its reply.
          yield* attempt(process.session.contextWindow).pipe(
            Effect.timeout("1 second"),
            Effect.orElseSucceed(() => undefined),
            Effect.flatMap(report),
            Effect.forkIn(scope, { startImmediately: true }),
          )
        } else {
          yield* report()
        }
        // Fail before sending the prompt, because Claude Code's own error does not say which folder needs a login.
        if (!loggedIn) {
          yield* stop(entry)
          return yield* Effect.fail(new Error(ClaudeProbe.loginMessage(configDir)))
        }
      }
      if (process.effort !== request.effort) {
        yield* attempt(() => process.session.setEffort(request.effort))
        process.effort = request.effort
      }
      return process
    })

    const turn = Effect.fn("ClaudeSessions.turn")(function* (
      entry: Entry,
      request: Request,
      start: number,
      continuation?: ToolContinuation,
    ) {
      // Validate before opening a process: a rejected rebuild must not pair an empty process with the old record.
      const content = yield* attemptSync(() => {
        if (request.sessionID || entry.record) return CatchUp.content(request.prompt, continuation?.end ?? start)
        return ConvertToClaudeMessage.content(request.prompt)
      })
      const live = yield* open(entry, request)
      const session = live.session

      const addsUserMessage = !continuation || content.length > 0
      const userID = addsUserMessage ? crypto.randomUUID() : undefined

      const reply: Array<LanguageModelV3TextPart | LanguageModelV3ToolCallPart> = []
      const toolMessages = new Map<string, string>()
      const seen = new Set<string>()
      let messageID: string | undefined
      const waiting: string[] = []

      const emit = (message: SDKMessage) => {
        if (message.type === "system" && message.subtype === "init" && request.tools.length > 0) {
          const connected = message.mcp_servers.some(
            (server) => server.name === "opencode" && server.status === "connected",
          )
          if (!connected) throw new Error("The OpenCode tool server did not connect to Claude Code")
        }
        if (
          message.type === "assistant" &&
          message.parent_tool_use_id === null &&
          !ConvertClaudeStream.isSyntheticAssistant(message) &&
          !seen.has(message.uuid)
        ) {
          seen.add(message.uuid)
          messageID = message.uuid
          for (const part of message.message.content) {
            if (part.type === "text") {
              reply.push({ type: "text", text: part.text })
              continue
            }
            if (part.type !== "tool_use") continue
            const name = ToolNames.original(part.name, request.tools)
            if (!name && part.name.startsWith(ToolNames.PREFIX)) {
              // A tool removed after this process started is still on its tool server; answer here so the turn goes on.
              live.pending.expect(part.id, part.name)
              live.pending.resolve(part.id, {
                mcp: { isError: true, content: [{ type: "text", text: "This tool is no longer available." }] },
                replacement: undefined,
              })
            }
            if (!name) continue
            live.pending.expect(part.id, part.name)
            waiting.push(part.id)
            reply.push({ type: "tool-call", toolCallId: part.id, toolName: name, input: part.input })
          }
        }
        if (message.type === "user" && message.uuid && Array.isArray(message.message.content)) {
          for (const part of message.message.content) {
            if (part.type === "tool_result") toolMessages.set(part.tool_use_id, message.uuid)
          }
        }
        request.emit(message)
      }

      let completed = false
      let interrupted = false
      let started = false
      let parked = false
      const step = Effect.gen(function* () {
        if (!continuation) session.begin(content, userID)
        if (continuation) {
          if (userID !== undefined) session.addUser(content, userID)
          for (const item of continuation.results) {
            live.pending.resolve(item.id, item.result)
          }
        }
        started = true
        const outcome = yield* attempt(() => session.readStep(emit, request.tools))
        parked = outcome === "tools"
        completed = true
        live.waiting = parked ? waiting : undefined
      })

      // A tool boundary ends only the OpenCode step; the Claude turn waits for the results. Anything else interrupts and drains it.
      const interruptUnlessParked = Effect.gen(function* () {
        if (parked) return
        yield* interrupt(entry).pipe(Effect.orDie)
      })

      const saveRecord = Effect.gen(function* () {
        if (!request.sessionID || !session.persisted || !started) return
        const history =
          completed || interrupted
            ? Checkpoints.build({
                prompt: request.prompt,
                previous: entry.record,
                userID,
                reply: completed ? reply : [],
                messageID: completed ? messageID : undefined,
                toolMessages,
              })
            : undefined
        entry.record = { claudeSessionID: session.id, history, interrupted: interrupted && !completed }
        entry.resumeAt = undefined
        yield* records.set(request.sessionID, entry.record, request.connection?.CLAUDE_CONFIG_DIR)
      })

      yield* step.pipe(
        Effect.onInterrupt(() =>
          Effect.sync(() => {
            interrupted = true
          }),
        ),
        Effect.ensuring(interruptUnlessParked),
        Effect.ensuring(saveRecord),
      )
    })

    const release = Effect.fn("ClaudeSessions.release")(function* (entry: Entry, request: Request) {
      entry.active = undefined
      if (!request.sessionID) {
        yield* stop(entry).pipe(Effect.catch((error) => Effect.logWarning(error)))
        const sessionID = entry.record?.claudeSessionID
        if (sessionID)
          yield* attempt(() => input.io.remove(sessionID, request.connection?.CLAUDE_CONFIG_DIR)).pipe(
            Effect.catch((error) => Effect.logWarning(error)),
          )
        temporary.delete(entry)
        return
      }
      // A turn waiting for tool results is still busy. Subagents, permission prompts and questions can take longer
      // than IDLE_MS, so idle() starts the timer once OpenCode stops running the session.
      if (entry.process?.waiting) return
      yield* armIdle(request.sessionID, entry)
    })

    const branch = Effect.fn("ClaudeSessions.branch")(function* (
      entry: Entry,
      request: Request,
      source?: SessionRecord.Record,
    ) {
      const boundary = SyncDecision.boundary(request.prompt, source)
      if (!source || !boundary) return 0
      const fork = yield* attempt(() =>
        input.io.fork(source.claudeSessionID, boundary.messageID, request.connection?.CLAUDE_CONFIG_DIR),
      )
      if (!fork) return 0
      const history = boundary.history.map((checkpoint) => {
        const claudeMessageID = checkpoint.claudeMessageID ? fork.messages.get(checkpoint.claudeMessageID) : undefined
        // A prompt Claude Code absorbed mid-turn is saved as an attachment. It keeps its uuid in a fork, and Claude Code
        // refuses to resume at it.
        return {
          hash: checkpoint.hash,
          claudeMessageID: claudeMessageID === checkpoint.claudeMessageID ? undefined : claudeMessageID,
        }
      })
      const target = SyncDecision.boundary(request.prompt, { claudeSessionID: fork.sessionID, history })
      if (!target) {
        yield* attempt(() => input.io.remove(fork.sessionID, request.connection?.CLAUDE_CONFIG_DIR))
        return 0
      }
      entry.record = { claudeSessionID: fork.sessionID, history: target.history }
      // Resuming a fork that ends on a user or tool_result entry makes Claude Code append a synthetic
      // "No response requested." assistant message and send it to the model; slicing at the boundary drops it.
      entry.resumeAt = target.role === "assistant" && target.start === boundary.start ? undefined : target.messageID
      return target.start
    }, Effect.uninterruptible)

    const snapshot = Effect.fn("ClaudeSessions.snapshot")(function* (entry: Entry, request: Request) {
      const sourceID = request.sourceID
      if (!sourceID) return 0
      const source = entries.get(sourceID)
      const copy = Effect.gen(function* () {
        const configDir = request.connection?.CLAUDE_CONFIG_DIR
        const record =
          source?.record && source.configDir === configDir ? source.record : yield* records.get(sourceID, configDir)
        return yield* branch(entry, request, record)
      })
      // Hold the source only while copying its settled prefix, never during side-call inference.
      if (!source) return yield* copy
      return yield* source.lock.withPermit(copy)
    })

    const prepare = Effect.fn("ClaudeSessions.prepare")(function* (entry: Entry, request: Request) {
      // Retire an exited or incompatible process first: once we continue its parked turn, open() must not replace it.
      // A launch change waits for a parked turn to end: stopping it makes Claude Code record the waiting tool calls as
      // refused by the user. A step without tools (the step limit) still stops it, since the old process offers them.
      if (entry.process) {
        const parked = entry.process.waiting && entry.process.session.running && request.tools.length > 0
        const needsRestart = entry.process.session.ended || (entry.process.launch !== launch(request) && !parked)
        if (needsRestart) yield* stop(entry)
      }

      if (!request.sessionID) {
        const start = yield* snapshot(entry, request)
        return { start, continuation: undefined }
      }

      const configDir = request.connection?.CLAUDE_CONFIG_DIR
      if (entry.configDir !== configDir) {
        entry.record = undefined
        entry.resumeAt = undefined
      }
      entry.configDir = configDir
      if (!entry.record) entry.record = yield* records.get(request.sessionID, configDir)
      const decision = SyncDecision.decide(request.prompt, entry.record)
      const start = yield* Effect.gen(function* () {
        if (decision.kind === "fresh" || decision.kind === "changed") {
          yield* stop(entry)
          const previous = entry.record
          entry.record = undefined
          entry.resumeAt = undefined
          if (decision.kind === "changed") return yield* branch(entry, request, previous)
          if (!previous) return yield* snapshot(entry, request)
          return decision.start
        }
        if (entry.process || !entry.record) return decision.start
        const sessionID = entry.record.claudeSessionID
        const exists = yield* attempt(() => input.io.sessionExists(sessionID, configDir))
        if (exists) return decision.start
        entry.record = undefined
        entry.resumeAt = undefined
        return 0
      })

      const live = entry.process
      if (!live || !live.session.running || !live.waiting) return { start, continuation: undefined }
      const collected = yield* attemptSync(() => ToolResult.collect(request.prompt, start))
      const continuation: ToolContinuation = { end: collected.end, results: [] }
      for (const id of live.waiting) {
        const result = collected.results.get(id)
        if (!result) {
          yield* stop(entry)
          entry.record = undefined
          entry.resumeAt = undefined
          return { start: 0, continuation: undefined }
        }
        continuation.results.push({ id, result })
      }
      if (collected.aborted) {
        // A stopped OpenCode turn needs a fresh Claude turn; addUser would only steer the old one.
        // After a launch change it also needs a new process.
        yield* live.launch === launch(request) ? interrupt(entry) : stop(entry)
        return { start, continuation: undefined }
      }
      return { start, continuation }
    })

    const entryFor = (request: Request) => {
      if (request.sessionID) {
        const existing = entries.get(request.sessionID)
        if (existing) return existing
        const entry: Entry = { lock: Semaphore.makeUnsafe(1), requests: 0 }
        entries.set(request.sessionID, entry)
        return entry
      }
      const entry: Entry = { lock: Semaphore.makeUnsafe(1), requests: 0 }
      temporary.add(entry)
      return entry
    }

    const run = Effect.fn("ClaudeSessions.run")(function* (asked: Request) {
      const connection = asked.connection && ClaudeQueryOptions.withoutDefaultFolder(asked.connection, input.io)
      const request = { ...asked, connection }
      yield* Effect.acquireUseRelease(
        Effect.sync(() => {
          const entry = entryFor(request)
          entry.requests++
          return entry
        }),
        (entry) =>
          entry.lock.withPermit(
            Effect.gen(function* () {
              if (entry.idle) {
                yield* Fiber.interrupt(entry.idle)
                entry.idle = undefined
              }
              entry.active = yield* Effect.withFiber(Effect.succeed)
              const prepared = yield* prepare(entry, request)
              yield* turn(entry, request, prepared.start, prepared.continuation)
            }).pipe(Effect.ensuring(release(entry, request))),
          ),
        (entry) =>
          Effect.sync(() => {
            entry.requests--
            if (request.sessionID) evict(request.sessionID, entry)
          }),
      )
    })

    const idle = Effect.fn("ClaudeSessions.idle")(function* (sessionID: string) {
      const entry = entries.get(sessionID)
      // Other processes already have a timer, and a running request starts one when it ends.
      if (!entry?.process?.waiting || entry.active) return
      yield* armIdle(sessionID, entry)
    })

    const retire = Effect.fn("ClaudeSessions.retire")(function* (sessionID: string) {
      const entry = entries.get(sessionID)
      if (!entry || entry.active) return
      // Runs as the idle timer, so the caller does not wait for the process to exit and a new request cancels it.
      yield* armIdle(sessionID, entry, 0)
    })

    const remove = Effect.fn("ClaudeSessions.remove")(function* (sessionID: string) {
      const entry = entries.get(sessionID)
      entries.delete(sessionID)
      if (entry) yield* closeEntry(entry)
      yield* records.remove(sessionID)
    })

    return { run, idle, retire, remove } satisfies Interface
  })

  return { attach, close }
}
