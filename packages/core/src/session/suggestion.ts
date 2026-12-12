export * as SessionSuggestion from "./suggestion.js"

import { AI, Message } from "@opencode/ai/effect"
import { Form } from "@opencode/schema/form"
import { Permission } from "@opencode/schema/permission"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, FiberMap, Layer, Stream } from "effect"
import { Bus } from "../bus.js"
import { Database } from "../database/database.js"
import { aiClient } from "../effect/app-node-platform.js"
import { Flag } from "../flag.js"
import { SessionContext } from "./context.js"
import { SessionEvent } from "./event.js"
import { SessionInbox } from "./inbox.js"
import type { SessionMessage } from "./message.js"
import { SessionModelRequest } from "./model-request.js"
import { SessionSchema } from "./schema.js"
import { SessionStore } from "./store.js"
import { SessionUsage } from "./usage.js"

export const SENTINEL = "NO_SUGGESTION"
export const MAX_LENGTH = 160
const MAX_STREAM_CHARS = 600

export const PROMPT = [
  "You are predicting the user's next message in the conversation above — NOT replying as the assistant.",
  "Predict the single most likely, concise next prompt the user would type into their input box right now.",
  "",
  "Guidelines:",
  '- Write from the user\'s perspective (e.g. "Run the tests", "Implement it", "Fix the failing case", "Yes, update the docs too").',
  "- Match the user's language and style from earlier messages.",
  "- Keep it short (typically 2-12 words), actionable, and specific to what just happened.",
  "- Most turns in an active coding workflow have a natural next step (implementing a plan, running or adding tests, fixing an issue just found, accepting a concrete follow-up the assistant offered, reviewing or cleaning up). Suggest it when it genuinely fits.",
  `- Reply with literally ${SENTINEL} (nothing else) when no prediction is helpful: the task is completely wrapped up with no natural follow-up (e.g. pure factual Q&A, simple greeting, or changes already finished and shipped), the assistant asked for information only the user knows or presented genuinely ambiguous choices with no clear default, or any suggestion would be generic filler like "Thanks" or "Looks good".`,
  `- Output ONLY the suggested prompt text (or ${SENTINEL}) on a single line. No quotes, no prefix, no explanation, and do not call any tools.`,
].join("\n")

const REFUSAL_RE = /^(?:no[_ -]?suggestion|none|nothing|n\/a)[.!?]*$/i
const SENTINEL_RE = /\bno[_ -]?suggestion\b/i
const LABEL_PREFIX_RE = /^(?:user|assistant|suggestion|next prompt)\s*:/i
const ASSISTANT_VOICE_RE =
  /^(?:i['’]d be happy to|i can help|i will |i['’]ll |sure,?\s+(?:i can|here)|here['’]?s |here is |would you like me to|let me know if|as an ai\b|certainly[,!.]|of course[,!.])/i
const FILLER_RE =
  /^(?:thanks?(?:\s+(?:you|a lot|so much))?|thank you|thx|ty|great|awesome|cool|nice|ok(?:ay)?|got it|sounds good|looks good|perfect|lgtm)[.!?]*$/i

const CONVERSATION_TYPES = new Set<SessionMessage.Info["type"]>(["user", "assistant", "shell", "compaction", "synthetic"])

export interface Interface {
  /** Runs suggestion generation in the background for an idle root session, replacing any prior attempt. */
  readonly schedule: (loaded: SessionContext.Loaded) => Effect.Effect<void>
  /** Generates and publishes an ephemeral prompt suggestion when eligible and still fresh. */
  readonly generate: (loaded: SessionContext.Loaded) => Effect.Effect<void>
  /** Marks any in-flight suggestion stale and interrupts its background fiber. */
  readonly cancel: (sessionID: SessionSchema.ID) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionSuggestion") {}

export function parse(raw: string): string | undefined {
  const lines = raw
    .replace(/\r\n?/g, "\n")
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
  if (lines.length !== 1) return undefined

  const stripped = stripWrappingQuotes(lines[0]).replace(/\s+/g, " ").trim()
  if (stripped.length < 2 || stripped.length > MAX_LENGTH) return undefined
  if (REFUSAL_RE.test(stripped) || SENTINEL_RE.test(stripped)) return undefined
  if (stripped.startsWith("```") || stripped.startsWith("<")) return undefined
  if (LABEL_PREFIX_RE.test(stripped)) return undefined
  if (ASSISTANT_VOICE_RE.test(stripped)) return undefined
  if (FILLER_RE.test(stripped)) return undefined
  return stripped
}

export function eligible(messages: ReadonlyArray<SessionMessage.Info>): boolean {
  if (!messages.some((message) => message.type === "user")) return false
  const last = messages.findLast((message) => CONVERSATION_TYPES.has(message.type))
  if (!last || last.type !== "assistant") return false
  if (last.error !== undefined || last.time.completed === undefined || last.finish === "error") return false
  return last.content.some((part) => part.type === "text" && part.text.trim().length > 0)
}

function stripWrappingQuotes(value: string) {
  const pairs: readonly [string, string][] = [
    ['"', '"'],
    ["'", "'"],
    ["`", "`"],
    ["“", "”"],
  ]
  for (const [open, close] of pairs) {
    if (value.length >= 2 && value.startsWith(open) && value.endsWith(close)) {
      return value.slice(open.length, value.length - close.length).trim()
    }
  }
  return value
}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const llm = yield* AI.Service
    const flags = yield* Flag.Service
    const context = yield* SessionContext.Service
    const store = yield* SessionStore.Service
    const db = (yield* Database.Service).db
    const scope = yield* Effect.scope
    const fibers = yield* FiberMap.make<SessionSchema.ID, void, never>()
    // Generations in flight per session; any session mutation marks them stale so late output is never published.
    const inFlight = new Map<SessionSchema.ID, Set<{ stale: boolean }>>()

    const invalidate = (sessionID: SessionSchema.ID) =>
      Effect.gen(function* () {
        inFlight.get(sessionID)?.forEach((watch) => {
          watch.stale = true
        })
        yield* FiberMap.remove(fibers, sessionID).pipe(Effect.forkIn(scope), Effect.asVoid)
      })

    const unprojects = yield* Effect.all([
      bus.project(SessionEvent.Execution.Started, (event) => invalidate(event.data.sessionID)),
      bus.project(SessionEvent.InboxEnqueued, (event) => invalidate(event.data.sessionID)),
      bus.project(SessionEvent.RevertEvent.Staged, (event) => invalidate(event.data.sessionID)),
      bus.project(SessionEvent.RevertEvent.Committed, (event) => invalidate(event.data.sessionID)),
      bus.project(SessionEvent.Deleted, (event) => invalidate(event.data.sessionID)),
      bus.project(SessionEvent.Moved, (event) => invalidate(event.data.sessionID)),
    ])
    yield* Effect.addFinalizer(() => Effect.all(unprojects, { discard: true }))
    // Permission and form requests are ephemeral events, so watch them on the live stream rather than durable projectors.
    yield* bus.subscribe([Permission.Event.Asked, Form.Event.Created]).pipe(
      Stream.runForEach((event) => {
        if (event.type === "permission.asked") return invalidate(event.data.sessionID)
        return event.data.form.sessionID === "global"
          ? Effect.void
          : invalidate(SessionSchema.ID.make(event.data.form.sessionID))
      }),
      Effect.forkScoped({ startImmediately: true }),
    )

    const generate = Effect.fn("SessionSuggestion.generate")(function* (loaded: SessionContext.Loaded) {
      const sessionID = loaded.session.id
      if (loaded.session.parentID !== undefined) return
      if (!(yield* flags.enabled("prompt_suggestions"))) return
      if (yield* SessionInbox.has(db, sessionID, "input")) return

      const watch = yield* Effect.acquireRelease(
        Effect.sync(() => {
          const entry = { stale: false }
          inFlight.set(sessionID, (inFlight.get(sessionID) ?? new Set()).add(entry))
          return entry
        }),
        (entry) =>
          Effect.sync(() => {
            const watches = inFlight.get(sessionID)
            watches?.delete(entry)
            if (watches?.size === 0) inFlight.delete(sessionID)
          }),
      )

      const messages = yield* store.context(sessionID).pipe(Effect.orElseSucceed(() => undefined))
      if (!messages || !eligible(messages) || watch.stale) return

      // Keep the primary step's exact system, tools, model and history prefix so providers hit their prompt cache.
      const transcript = SessionModelRequest.baseTranscript({
        agent: loaded.agent.info,
        model: loaded.model,
        tools: loaded.tools,
        initial: loaded.initial,
        messages,
        attachmentPaths: yield* context.attachmentPaths(messages),
      })
      const prepared = yield* context.request.generate({
        session: loaded.session,
        agent: loaded.agent.id,
        model: loaded.model,
        tools: loaded.tools,
        system: transcript.system,
        messages: [...transcript.messages, Message.user(PROMPT)],
      })

      const chunks: Array<{ id: string; text: string }> = []
      const commentary = new Set<string>()
      let failed = false
      let aborted = false
      let streamedChars = 0
      let usage: SessionUsage.Recorded | undefined
      const recordUsage = Effect.suspend(() =>
        usage
          ? bus.publish(SessionEvent.UsageRecorded, {
              sessionID,
              source: "generate",
              ...usage,
            })
          : Effect.void,
      )
      const metadataKey = prepared.request.model.api.metadataKey ?? prepared.request.model.provider

      yield* llm.stream(prepared.request, prepared.options).pipe(
        Stream.takeUntil((event) => {
          if (event.type === "tool-input-start" || event.type === "tool-call") {
            aborted = true
            return true
          }
          if (event.type === "text-start" || event.type === "text-delta" || event.type === "text-end") {
            const phase = event.native?.[metadataKey]?.phase
            if (phase === "commentary") commentary.add(event.id)
            if (phase === "final_answer" || phase === null) commentary.delete(event.id)
          }
          if (event.type === "text-delta") {
            chunks.push({ id: event.id, text: event.text })
            if (!commentary.has(event.id)) {
              streamedChars += event.text.length
              if (streamedChars > MAX_STREAM_CHARS) {
                aborted = true
                return true
              }
            }
          }
          if (event.type === "finish") {
            const step = SessionUsage.record(event.usage, loaded.model.cost)
            usage = usage ? SessionUsage.add(usage, step) : step
          }
          return false
        }),
        Stream.runDrain,
        Effect.catchTag("AI.Error", () =>
          Effect.sync(() => {
            failed = true
          }),
        ),
        Effect.onInterrupt(() => recordUsage.pipe(Effect.asVoid)),
      )
      yield* recordUsage
      if (failed || aborted || watch.stale) return

      const raw = chunks
        .filter((chunk) => !commentary.has(chunk.id))
        .map((chunk) => chunk.text)
        .join("")
      const text = parse(raw)
      if (!text) return
      if (watch.stale) return
      if (yield* SessionInbox.has(db, sessionID, "input")) return
      const current = yield* store.get(sessionID)
      if (!current || current.revert) return

      yield* bus.publish(SessionEvent.PromptSuggested, { sessionID, text })
    }, Effect.scoped)

    const schedule = Effect.fn("SessionSuggestion.schedule")(function* (loaded: SessionContext.Loaded) {
      if (loaded.session.parentID !== undefined) return
      if (!(yield* flags.enabled("prompt_suggestions"))) return
      yield* FiberMap.run(fibers, loaded.session.id, generate(loaded))
    })

    return Service.of({
      schedule,
      generate,
      cancel: invalidate,
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Bus.node, aiClient, Flag.node, SessionContext.node, SessionStore.node, Database.node],
})
