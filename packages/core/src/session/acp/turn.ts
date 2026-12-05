export * as SessionAcpTurn from "./turn.js"

import type { Client } from "@agentclientprotocol/sdk"
import type { Agent } from "@opencode/schema/agent"
import { Money } from "@opencode/schema/money"
import type { Model } from "@opencode/schema/model"
import { Tool } from "@opencode/schema/tool"
import { Cause, Clock, Effect, Exit, Option, Schema, Stream } from "effect"
import { createHash } from "node:crypto"
import { TextBoundary } from "@opencode/util/text-boundary"
import { Bus } from "../../bus.js"
import { Snapshot } from "../../snapshot.js"
import { buildPrompt } from "../compaction.js"
import { SessionEvent } from "../event.js"
import { StepFailedError } from "../error.js"
import { SessionMessage } from "../message.js"
import { SessionTitle } from "../title.js"
import { createStreamEventPublisher } from "../runner/publish-stream-event.js"
import type { SessionSchema } from "../schema.js"
import { KV } from "../../kv.js"
import { SessionStore } from "../store.js"
import type { AcpBackend, Peer } from "./backend.js"
import { orderedWrites } from "./writes.js"
import { checkpoint, content, fingerprint } from "./history.js"
import { Mapping, mappingKey } from "./mapping.js"
import { cancelled, output } from "./output.js"
import { SessionAcpPermission } from "./permission.js"

type Input = {
  readonly backend: AcpBackend.Descriptor
  readonly cwd: string
  readonly sessionID: SessionSchema.ID
  readonly agent: Agent.ID
  readonly model: Model.Ref
  readonly modelID?: string
  readonly prior: readonly SessionMessage.Info[]
  readonly current: readonly SessionMessage.Info[]
  readonly unavailable?: string
  readonly onContextLimit?: (size: number) => Effect.Effect<void>
}

type CompactInput = {
  readonly backend: AcpBackend.Descriptor
  readonly cwd: string
  readonly sessionID: SessionSchema.ID
  readonly model: Model.Ref
  readonly modelID?: string
  readonly history: readonly SessionMessage.Info[]
  readonly reason: "manual" | "auto"
  readonly inputID?: SessionMessage.ID
  readonly unavailable?: string
}

type UsageSnapshot = { readonly used: number; readonly size: number }

function contextTokens(usage: Awaited<ReturnType<Peer["prompt"]>>["usage"], snapshot: UsageSnapshot | undefined) {
  const output = Math.max(0, usage?.outputTokens ?? 0)
  const reasoning = Math.max(0, usage?.thoughtTokens ?? 0)
  const rawInput = Math.max(0, usage?.inputTokens ?? 0)
  const rawRead = Math.max(0, usage?.cachedReadTokens ?? 0)
  const rawWrite = Math.max(0, usage?.cachedWriteTokens ?? 0)
  const prompt = rawInput + rawRead + rawWrite
  if (!usage && snapshot) {
    return {
      input: Math.max(0, Math.floor(snapshot.used)),
      output: 0,
      reasoning: 0,
      cache: { read: 0, write: 0 },
    }
  }
  if (snapshot && Number.isFinite(snapshot.used) && snapshot.used >= 0 && prompt > 0) {
    // ACP PromptResponse.usage can sum tokens across every internal tool-loop step in a turn,
    // while usage_update.used reports the current context window occupancy.
    const target = Math.max(0, Math.floor(snapshot.used) - output)
    if (target < prompt) {
      const ratio = target / prompt
      const read = Math.round(rawRead * ratio)
      const write = Math.min(target - read, Math.round(rawWrite * ratio))
      return {
        input: Math.max(0, target - read - write),
        output,
        reasoning,
        cache: { read, write },
      }
    }
  }
  return {
    input: rawInput,
    output,
    reasoning,
    cache: { read: rawRead, write: rawWrite },
  }
}

type TitleInput = {
  readonly backend: AcpBackend.Descriptor
  readonly cwd: string
  readonly sessionID: SessionSchema.ID
  readonly modelID?: string
  readonly text: string
}

const TITLE_MS = 30_000
const TITLE_MAX_LENGTH = 100
const TITLE_MAX_INPUT = 2_000
const SETUP_MS = 60_000
const IDLE_MS = 10 * 60_000
const COMPACT_MS = 15 * 60_000
const causeMessage = (cause: Cause.Cause<string>) =>
  Option.getOrElse(Cause.findErrorOption(cause), () => Cause.pretty(cause))

const stopReasons = new Set(["end_turn", "max_tokens", "max_turn_requests", "refusal", "cancelled"])

// Only a turn in progress produces these. Setup also sends config, command and mode updates,
// so those are not evidence that the agent has started the prompt.
const turnOutput = new Set(["agent_message_chunk", "agent_thought_chunk", "tool_call", "tool_call_update", "plan"])

function cancelOnAbort(peer: Peer, signal: AbortSignal) {
  let kill: ReturnType<typeof setTimeout> | undefined
  const abort = () => {
    void peer.cancel().catch(() => {})
    kill = setTimeout(() => void peer.close().catch(() => {}), 1_000)
  }
  signal.addEventListener("abort", abort, { once: true })
  return () => {
    signal.removeEventListener("abort", abort)
    clearTimeout(kill)
  }
}

// API callers can supply arbitrary Session and Message IDs. Keep the usual IDs readable
// without letting an unconstrained ID become a payload in the trace.
const traceID = (id: string) =>
  /^(?:ses|msg)_[a-f0-9]{12}[A-Za-z0-9]{14}$/.test(id) ? id : `sha256:${createHash("sha256").update(id).digest("hex")}`

const invalidSession = (error: unknown) =>
  error instanceof Error &&
  /session.*(?:not found|expired|invalid|unknown|closed|does not exist)|(?:unknown|invalid|no such) session|acp agent exited|connection closed/i.test(
    error.message,
  )

export const make = Effect.gen(function* () {
  const bus = yield* Bus.Service
  const snapshots = yield* Snapshot.Service
  const authorize = yield* SessionAcpPermission.make
  const store = yield* SessionStore.Service
  const kv = yield* KV.Service
  const sessions = new Map<
    string,
    {
      cwd: string
      backendID: string
      peer: Peer
      client: Client
      closed: boolean
      idle?: ReturnType<typeof setTimeout>
    }
  >()
  const remove = async (id: string, owner = sessions.get(id)) => {
    if (!owner) return
    owner.closed = true
    clearTimeout(owner.idle)
    await owner.peer.close()
    if (sessions.get(id) === owner) sessions.delete(id)
  }
  yield* Effect.addFinalizer(() => Effect.promise(() => Promise.all([...sessions.keys()].map((id) => remove(id)))))
  yield* bus.subscribe(SessionEvent.Deleted).pipe(
    Stream.runForEach((event) => Effect.promise(() => remove(event.data.sessionID))),
    Effect.forkScoped({ startImmediately: true }),
  )
  const run = Effect.fn("SessionAcpTurn.run")(function* (input: Input) {
    const assistantMessageID = SessionMessage.ID.create()
    const started = yield* Clock.currentTimeMillis
    const start = yield* snapshots.capture()
    const publisher = createStreamEventPublisher(bus, {
      ...input,
      assistantMessageID,
      started,
      providerMetadataKey: input.backend.providerID,
      assistantMetadata: { acpBackend: input.backend.id },
      pendingSnapshot: Effect.succeed(start),
      fragmentScope: yield* Effect.scope,
    })
    const key = mappingKey(input.sessionID, input.backend.id)
    const mapping = Schema.decodeUnknownOption(Mapping)(yield* kv.get(key))
    const saved = checkpoint(input.prior, input.backend.id, input.cwd, input.sessionID, Option.getOrUndefined(mapping))
    const context = yield* Effect.context<never>()
    const runEffect = Effect.runPromiseWith(context)
    const trace =
      process.env.OPENCODE_ACP_TRACE === "1"
        ? (stage: string, metadata?: Record<string, unknown>) =>
            Effect.runSyncWith(context)(
              Effect.logInfo("ACP prompt trace", {
                sessionID: traceID(input.sessionID),
                assistantMessageID,
                stage,
                ...metadata,
              }),
            )
        : undefined
    const writes = orderedWrites()
    const enqueue = (effect: Effect.Effect<unknown>) => writes.enqueue(() => runEffect(effect))
    let task:
      | Promise<{ peer: Peer; response: Awaited<ReturnType<Peer["prompt"]>>; usageUpdate?: UsageSnapshot }>
      | undefined

    return yield* Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        // Write before dispatch: a crash after this point never triggers an automatic ACP prompt.
        yield* publisher.startAssistant()
        // A crash after sending the prompt may leave the peer ahead of OpenCode. Retire the
        // previous cursor before dispatch and replace it only when this response is recorded.
        yield* kv.set(key, { sessionId: "", cursor: "" })
        const result = yield* restore(
          Effect.tryPromise({
            try: (interrupt) => {
              // Interactive ACP turns run multi-step tool loops and wait on user permissions, so they have
              // no wall-clock cap; user cancellation and child-process exit remain the terminal bounds.
              const signal = AbortSignal.any([interrupt, writes.signal])
              task = (async () => {
                if (input.unavailable) throw new Error(input.unavailable)
                const modelID = input.modelID
                const tools = await input.backend.loadTools()
                signal.throwIfAborted()
                let owner = sessions.get(input.sessionID)
                if (owner && (owner.closed || owner.backendID !== input.backend.id)) {
                  await remove(input.sessionID, owner)
                  owner = undefined
                }
                if (owner && (!saved || owner.cwd !== input.cwd || owner.peer.sessionId !== saved.value.sessionId)) {
                  await remove(input.sessionID, owner)
                  owner = undefined
                }
                const client: Client = { requestPermission: cancelled, sessionUpdate: () => {} }
                const open = async (resume?: { sessionId: string; legacy: boolean }) => {
                  const peer = await input.backend.connect(
                    input.backend.command,
                    input.cwd,
                    {
                      requestPermission: (request) => client.requestPermission(request),
                      sessionUpdate: (event) => client.sessionUpdate(event),
                    },
                    AbortSignal.any([signal, AbortSignal.timeout(SETUP_MS)]),
                    resume,
                  )
                  const entry = { cwd: input.cwd, backendID: input.backend.id, peer, client, closed: false }
                  sessions.set(input.sessionID, entry)
                  void peer.closed
                    .then(() => {
                      entry.closed = true
                      return remove(input.sessionID, entry)
                    })
                    .catch(() => {})
                  return entry
                }
                let offset = saved?.offset ?? 0
                const restorePeer = async () => {
                  try {
                    return await open(saved?.value)
                  } catch {
                    signal.throwIfAborted()
                    // Restoration has not sent a prompt or enabled tools, so rebuilding is safe.
                    offset = 0
                    return open()
                  }
                }
                if (!owner) owner = saved ? await restorePeer() : await open()
                clearTimeout(owner.idle)
                const selected = async (peer: Peer) => {
                  signal.throwIfAborted()
                  if (modelID === undefined) return
                  if (!peer.select) throw new Error("ACP agent does not provide model selection")
                  const limit = AbortSignal.any([signal, AbortSignal.timeout(SETUP_MS)])
                  let onAbort: (() => void) | undefined
                  try {
                    await Promise.race([
                      peer.select(modelID),
                      new Promise<never>((_, reject) => {
                        onAbort = () => {
                          if (signal.aborted) {
                            void peer.close().catch(() => {})
                            reject(signal.reason)
                            return
                          }
                          reject(new Error(`Timed out selecting ACP model ${modelID}`))
                        }
                        limit.addEventListener("abort", onAbort, { once: true })
                      }),
                    ])
                  } finally {
                    if (onAbort) limit.removeEventListener("abort", onAbort)
                  }
                }
                try {
                  await selected(owner.peer)
                } catch (error) {
                  if (!offset || !invalidSession(error) || signal.aborted) throw error
                  // The saved ACP session may have outlived this process. Reconnect first, and only
                  // rebuild from OpenCode history when the peer no longer knows the session.
                  await remove(input.sessionID, owner)
                  owner = await restorePeer()
                  try {
                    await selected(owner.peer)
                  } catch (again) {
                    if (!offset || !invalidSession(again) || signal.aborted) throw again
                    await remove(input.sessionID, owner)
                    owner = await open()
                    offset = 0
                    await selected(owner.peer)
                  }
                }
                const selectedOwner = owner
                const peer = owner.peer
                const reported = new Set<string>()
                let usageUpdate: UsageSnapshot | undefined
                let dispatched = false
                let produced = false
                const permissionLifetime = new AbortController()
                const permissionSignal = AbortSignal.any([signal, permissionLifetime.signal])
                const pendingPermissions = new Set<ReturnType<Client["requestPermission"]>>()
                const turn = output(
                  tools,
                  (event) => enqueue(publisher.publish(event)),
                  async (request, tool, id, signal) => {
                    await writes.drain()
                    return runEffect(
                      authorize(
                        request,
                        tool,
                        input.backend.id,
                        {
                          sessionID: input.sessionID,
                          agent: input.agent,
                          messageID: assistantMessageID,
                          id: Tool.CallID.make(id),
                        },
                        input.cwd,
                      ),
                      { signal },
                    ).catch(() => false)
                  },
                  (id, update) =>
                    enqueue(publisher.progress(id, { title: update.title ?? null, acpStatus: update.status ?? null })),
                  permissionSignal,
                  {
                    cwd: input.cwd,
                    fail: (id, _name, result) =>
                      enqueue(
                        publisher.failTool(id, { type: "tool.execution", message: result.text }, result.metadata),
                      ),
                    complete: (id, name, result) =>
                      enqueue(
                        publisher.toolExecution(id, name, {
                          content: [{ type: "text", text: result.text }],
                          ...(result.metadata ? { metadata: result.metadata } : {}),
                        }),
                      ),
                  },
                )
                owner.client.sessionUpdate = ({ sessionId, update }) => {
                  if (sessionId !== peer.sessionId) return
                  const kind = update.sessionUpdate
                  if (kind === "usage_update") {
                    // ACP attaches no model or request to usage_update, so a setup or resume
                    // notification that trails the prompt write cannot be told apart from this
                    // turn's own occupancy. Accept one only once the agent produced this turn.
                    if (!dispatched || !produced) return
                    usageUpdate = { used: update.used, size: update.size }
                    return
                  }
                  if (turnOutput.has(kind)) produced = true
                  if (
                    trace &&
                    !reported.has(kind) &&
                    (kind === "agent_message_chunk" ||
                      kind === "agent_thought_chunk" ||
                      kind === "tool_call" ||
                      kind === "tool_call_update")
                  ) {
                    reported.add(kind)
                    trace("peer.update", { kind })
                  }
                  turn.update(update)
                }
                owner.client.requestPermission = (request) => {
                  if (request.sessionId !== peer.sessionId) return cancelled()
                  if (trace && !reported.has("permission")) {
                    reported.add("permission")
                    trace("peer.permission")
                  }
                  const pending = turn.permission(request)
                  pendingPermissions.add(pending)
                  return pending.finally(() => pendingPermissions.delete(pending))
                }
                const stopListening = cancelOnAbort(peer, signal)
                try {
                  signal.throwIfAborted()
                  const prompt = content(input.prior.slice(offset), input.current, input.model, peer.image, {
                    backendID: input.backend.id,
                  })
                  if (trace) {
                    const current = prompt.blocks.slice(prompt.currentOffset)
                    trace("prompt.assembled", {
                      messageIDs: prompt.userMessageIDs.map(traceID),
                      historyMessages: input.prior.length - offset,
                      currentTextBlocks: current.filter((part) => part.type === "text").length,
                      imageBlocks: current.filter((part) => part.type === "image").length,
                    })
                  }
                  const response = await peer.prompt(prompt.blocks, () => {
                    dispatched = true
                    trace?.("prompt.written")
                  })
                  trace?.("peer.response", {
                    stopReason: stopReasons.has(response.stopReason) ? response.stopReason : "unknown",
                    usageReported: response.usage != null,
                  })
                  signal.throwIfAborted()
                  if (response.stopReason === "cancelled") throw new Error("ACP agent cancelled the turn")
                  turn.end()
                  await writes.drain()
                  return { peer, response, usageUpdate }
                } finally {
                  stopListening()
                  selectedOwner.client.requestPermission = cancelled
                  selectedOwner.client.sessionUpdate = () => {}
                  permissionLifetime.abort()
                  await Promise.allSettled(pendingPermissions)
                  selectedOwner.idle = setTimeout(
                    () => void remove(input.sessionID, selectedOwner).catch(() => {}),
                    IDLE_MS,
                  ).unref()
                }
              })()
              return task.catch((cause) => {
                writes.signal.throwIfAborted()
                throw cause
              })
            },
            catch: (cause) => (cause instanceof Error ? cause.message : String(cause)),
          }),
        ).pipe(Effect.exit)
        if (Exit.isFailure(result)) {
          trace?.(Exit.hasInterrupts(result) ? "interrupted" : "failed")
          yield* Effect.promise(async () => {
            await task?.catch(() => {})
            await remove(input.sessionID)
            await writes.drain().catch(() => {})
          })
        }
        yield* publisher.flush()
        yield* publisher.streamed()
        const end = yield* snapshots.capture()
        const files =
          start && end
            ? start === end
              ? []
              : yield* snapshots.files({ from: start, to: end }).pipe(Effect.orElseSucceed(() => undefined))
            : undefined
        if (Exit.isFailure(result)) {
          const aborted = Exit.hasInterrupts(result)
          const error = aborted
            ? ({ type: "aborted", message: "ACP turn interrupted" } as const)
            : ({ type: "unknown", message: `${input.backend.name}: ${causeMessage(result.cause)}` } as const)
          yield* publisher.failUnsettledTools(error)
          yield* publisher.failAssistant(error)
          yield* publisher.publishStepFailure({ native: { acpBackend: input.backend.id }, snapshot: end, files })
          if (aborted) return yield* Effect.interrupt
          return yield* new StepFailedError({ error })
        }
        const { peer, response, usageUpdate } = result.value
        yield* publisher.failUnsettledTools({
          type: "tool.result-missing",
          message: "ACP tool returned no terminal update",
        })
        if (usageUpdate && usageUpdate.size > 0 && input.onContextLimit) yield* input.onContextLimit(usageUpdate.size)
        const usage = response.usage
        yield* kv.set(key, { sessionId: peer.sessionId, cursor: assistantMessageID })
        const recorded = (yield* store.message(assistantMessageID))?.message
        yield* bus.publish(SessionEvent.Step.Ended, {
          sessionID: input.sessionID,
          assistantMessageID,
          finish:
            response.stopReason === "refusal"
              ? "content-filter"
              : response.stopReason === "end_turn"
                ? "stop"
                : "length",
          rawFinish: response.stopReason,
          native: {
            acpBackend: input.backend.id,
            acp:
              recorded?.type === "assistant"
                ? {
                    sessionId: peer.sessionId,
                    openCodeSessionID: input.sessionID,
                    legacy: peer.legacy ?? false,
                    cwd: input.cwd,
                    cursor: assistantMessageID,
                    prefix: fingerprint([...input.prior, ...input.current]),
                    reply: fingerprint(recorded.content),
                    ...(usageUpdate ? { contextSize: usageUpdate.size, contextUsed: usageUpdate.used } : {}),
                  }
                : undefined,
            // The existing terminal schema requires accounting counters. A peer that reports no
            // usage contributes nothing to accounting; the native marker distinguishes unknown.
            usageReported: usage != null || usageUpdate != null,
          },
          cost: Money.USD.zero,
          tokens: contextTokens(usage, usageUpdate),
          snapshot: end,
          files,
        })
      }),
    )
  }, Effect.scoped)

  const compact = Effect.fn("SessionAcpTurn.compact")(function* (input: CompactInput) {
    const key = mappingKey(input.sessionID, input.backend.id)
    const hasHistory = input.history.some(
      (message) => message.type === "user" || message.type === "assistant" || message.type === "compaction",
    )
    if (!hasHistory) {
      const error = { type: "compaction.unavailable" as const, message: "Nothing to compact yet" }
      if (input.reason === "manual") {
        yield* bus.publish(SessionEvent.Compaction.Failed, {
          sessionID: input.sessionID,
          reason: "manual",
          inputID: input.inputID,
          error,
        })
      }
      return { status: "failed" as const, error, recoverable: false as const }
    }
    if (input.reason === "auto") {
      yield* bus.publish(SessionEvent.Compaction.Started, {
        sessionID: input.sessionID,
        reason: "auto",
      })
    }
    const mapping = Schema.decodeUnknownOption(Mapping)(yield* kv.get(key))
    const saved = checkpoint(
      input.history,
      input.backend.id,
      input.cwd,
      input.sessionID,
      Option.getOrUndefined(mapping),
    )
    const context = yield* Effect.context<never>()
    const runEffect = Effect.runPromiseWith(context)
    const writes = orderedWrites()
    const enqueue = (effect: Effect.Effect<unknown>) => writes.enqueue(() => runEffect(effect))
    const hasPrevious = input.history.some((message) => message.type === "compaction" && message.status === "completed")
    const instruction = `${buildPrompt(hasPrevious, false, false)}\n\nDo not invoke any tools or modify any files. Output only the summary.`
    let task: Promise<{ text: string; response: Awaited<ReturnType<Peer["prompt"]>> }> | undefined

    return yield* Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        yield* kv.set(key, { sessionId: "", cursor: "" })
        const result = yield* restore(
          Effect.tryPromise({
            try: (interrupt) => {
              const signal = AbortSignal.any([interrupt, writes.signal])
              task = (async () => {
                if (input.unavailable) throw new Error(input.unavailable)
                const modelID = input.modelID
                let owner = sessions.get(input.sessionID)
                if (owner && (owner.closed || owner.backendID !== input.backend.id)) {
                  await remove(input.sessionID, owner)
                  owner = undefined
                }
                if (owner && (!saved || owner.cwd !== input.cwd || owner.peer.sessionId !== saved.value.sessionId)) {
                  await remove(input.sessionID, owner)
                  owner = undefined
                }
                const client: Client = { requestPermission: cancelled, sessionUpdate: () => {} }
                const open = async (resume?: { sessionId: string; legacy: boolean }) => {
                  const peer = await input.backend.connect(
                    input.backend.command,
                    input.cwd,
                    {
                      requestPermission: (request) => client.requestPermission(request),
                      sessionUpdate: (event) => client.sessionUpdate(event),
                    },
                    AbortSignal.any([signal, AbortSignal.timeout(SETUP_MS)]),
                    resume,
                  )
                  const entry = { cwd: input.cwd, backendID: input.backend.id, peer, client, closed: false }
                  sessions.set(input.sessionID, entry)
                  void peer.closed
                    .then(() => {
                      entry.closed = true
                      return remove(input.sessionID, entry)
                    })
                    .catch(() => {})
                  return entry
                }
                const selectModel = async (peer: Peer) => {
                  signal.throwIfAborted()
                  if (modelID === undefined) return
                  if (!peer.select) throw new Error("ACP agent does not provide model selection")
                  const limit = AbortSignal.any([signal, AbortSignal.timeout(SETUP_MS)])
                  let onAbort: (() => void) | undefined
                  try {
                    await Promise.race([
                      peer.select(modelID),
                      new Promise<never>((_, reject) => {
                        onAbort = () => {
                          if (signal.aborted) {
                            void peer.close().catch(() => {})
                            reject(signal.reason)
                            return
                          }
                          reject(new Error(`Timed out selecting ACP model ${modelID}`))
                        }
                        limit.addEventListener("abort", onAbort, { once: true })
                      }),
                    ])
                  } finally {
                    if (onAbort) limit.removeEventListener("abort", onAbort)
                  }
                }
                let offset = saved?.offset ?? 0
                if (!owner && saved) {
                  try {
                    owner = await open(saved.value)
                  } catch {
                    signal.throwIfAborted()
                    offset = 0
                  }
                }
                if (!owner) owner = await open()
                clearTimeout(owner.idle)
                try {
                  await selectModel(owner.peer)
                } catch (error) {
                  if (!offset || !invalidSession(error) || signal.aborted) throw error
                  await remove(input.sessionID, owner)
                  owner = await open()
                  offset = 0
                  await selectModel(owner.peer)
                }
                const peer = owner.peer
                let summary = ""
                owner.client.requestPermission = cancelled
                owner.client.sessionUpdate = ({ sessionId, update }) => {
                  if (signal.aborted || sessionId !== peer.sessionId) return
                  if (update.sessionUpdate !== "agent_message_chunk") return
                  if (update.content.type !== "text" || !update.content.text) return
                  summary += update.content.text
                  enqueue(
                    bus.publish(SessionEvent.Compaction.Delta, {
                      sessionID: input.sessionID,
                      text: update.content.text,
                    }),
                  )
                }
                const stopListening = cancelOnAbort(peer, signal)
                try {
                  signal.throwIfAborted()
                  const priorBlocks = content(input.history.slice(offset), [], input.model, false, {
                    backendID: input.backend.id,
                  }).blocks
                  // A failed request may already have run tools, even if the agent never streamed text.
                  const response = await peer.prompt([...priorBlocks, { type: "text", text: instruction }])
                  signal.throwIfAborted()
                  if (response.stopReason !== "end_turn")
                    throw new Error(`ACP compaction did not complete (${response.stopReason})`)
                  await writes.drain()
                  signal.throwIfAborted()
                  if (!summary.trim()) throw new Error("ACP compaction returned an empty summary")
                  return { text: summary.trim(), response }
                } finally {
                  stopListening()
                  owner.client.sessionUpdate = () => {}
                }
              })()
              return task.catch((cause) => {
                writes.signal.throwIfAborted()
                throw cause
              })
            },
            catch: (cause) => (cause instanceof Error ? cause.message : String(cause)),
          }).pipe(
            Effect.timeoutOrElse({ duration: COMPACT_MS, orElse: () => Effect.fail("ACP compaction timed out") }),
          ),
        ).pipe(Effect.exit)
        yield* Effect.promise(async () => {
          await task?.catch(() => {})
          await remove(input.sessionID)
          await writes.drain().catch(() => {})
        })
        if (Exit.isFailure(result)) {
          if (Exit.hasInterrupts(result)) {
            if (input.reason === "auto") {
              yield* bus.publish(SessionEvent.Compaction.Failed, {
                sessionID: input.sessionID,
                reason: "auto",
                error: { type: "aborted", message: "Compaction cancelled" },
              })
            }
            return yield* Effect.interrupt
          }
          const recoverable = !writes.signal.aborted && !Cause.hasDies(result.cause)
          const error = {
            type: "compaction.failed" as const,
            message: `${input.backend.name}: ${causeMessage(result.cause)}`,
          }
          yield* bus.publish(SessionEvent.Compaction.Failed, {
            sessionID: input.sessionID,
            reason: input.reason,
            inputID: input.inputID,
            error,
          })
          return { status: "failed" as const, error, recoverable }
        }
        yield* bus.publish(SessionEvent.Compaction.Ended, {
          sessionID: input.sessionID,
          reason: input.reason,
          model: input.model,
          text: result.value.text,
          cost: Money.USD.zero,
          tokens: contextTokens(result.value.response.usage, undefined),
        })
        return { status: "completed" as const }
      }),
    )
  }, Effect.scoped)

  const title = Effect.fn("SessionAcpTurn.title")(function* (input: TitleInput) {
    const generated = yield* generateTitle(input)
    if (!generated) return
    const current = yield* store.get(input.sessionID)
    if (!current || !SessionTitle.isUntitled(current)) return
    const next =
      generated.length <= TITLE_MAX_LENGTH ? generated : `${TextBoundary.head(generated, TITLE_MAX_LENGTH - 3)}...`
    yield* bus.publish(SessionEvent.Renamed, { sessionID: input.sessionID, title: next }).pipe(Effect.ignore)
  })

  return { run, compact, title }
})

export const generateTitle = Effect.fn("SessionAcpTurn.generateTitle")(function* (
  input: Omit<TitleInput, "sessionID">,
) {
  const trimmed = input.text.trim()
  if (!trimmed) return
  const prompt = `Here is the first message of the conversation:\n\n<message>\n${TextBoundary.head(trimmed, TITLE_MAX_INPUT)}\n</message>\n\nDo not invoke any tools. Reply with only a short title.`
  let task: Promise<string | undefined> | undefined
  return yield* Effect.tryPromise({
    try: (signal) => (task = generate(signal)),
    catch: () => undefined,
  }).pipe(
    Effect.onInterrupt(() =>
      Effect.promise(async () => {
        await task?.catch(() => undefined)
      }),
    ),
    Effect.timeoutOption(TITLE_MS),
    Effect.map(Option.getOrUndefined),
    Effect.orElseSucceed(() => undefined),
  )

  async function generate(signal: AbortSignal) {
    let outputText = ""
    const client: Client = { requestPermission: cancelled, sessionUpdate: () => {} }
    const peer = await input.backend.connect(
      input.backend.command,
      input.cwd,
      {
        requestPermission: (request) => client.requestPermission(request),
        sessionUpdate: (event) => client.sessionUpdate(event),
      },
      AbortSignal.any([signal, AbortSignal.timeout(SETUP_MS)]),
    )
    client.sessionUpdate = ({ sessionId, update }) => {
      if (signal.aborted || sessionId !== peer.sessionId) return
      if (update.sessionUpdate !== "agent_message_chunk") return
      if (update.content.type === "text" && update.content.text) outputText += update.content.text
    }
    const abort = () => void peer.close().catch(() => {})
    signal.addEventListener("abort", abort, { once: true })
    try {
      signal.throwIfAborted()
      if (input.modelID !== undefined) {
        if (!peer.select) throw new Error("ACP agent does not provide model selection")
        await peer.select(input.modelID)
      }
      signal.throwIfAborted()
      await peer.prompt([{ type: "text", text: prompt }])
      signal.throwIfAborted()
      return outputText
        .split("\n")
        .map((line) => line.trim())
        .find((line) => line.length > 0)
    } finally {
      signal.removeEventListener("abort", abort)
      client.sessionUpdate = () => {}
      await peer.close()
    }
  }
})
