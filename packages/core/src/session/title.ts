export * as SessionTitle from "./title.js"

import { isDeepStrictEqual } from "node:util"
import { AI, Message, SystemPart } from "@opencode/ai/effect"
import type { Agent } from "@opencode/schema/agent"
import { Context, Data, DateTime, Effect, Fiber, Layer, Ref, Stream } from "effect"
import { and, desc, eq } from "drizzle-orm"
import { Database } from "../database/database.js"
import { EventTable } from "../event/sql.js"
import { Bus } from "../bus.js"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { isExactRootFallback } from "@opencode/util/session-title-fallback"
import { TextBoundary } from "@opencode/util/text-boundary"
import { aiClient } from "../effect/app-node-platform.js"
import { SessionContext } from "./context.js"
import { SessionEvent } from "./event.js"
import { SessionHistory } from "./history.js"
import type { SessionRunnerModel } from "./runner/model.js"
import { SessionSchema } from "./schema.js"
import { SessionUsage } from "./usage.js"
import { SessionStore } from "./store.js"

const MAX_LENGTH = 100
const MAX_CONTEXT_LENGTH = 8_000
const MAX_FIRST_MESSAGE_LENGTH = 2_000
// The title moved on while the model was naming it; the newer title wins.
class TitleChanged extends Data.TaggedError("SessionTitle.TitleChanged") {}

export interface Interface {
  /** Generates an initial title or regenerates one from bounded conversation history. */
  readonly generate: (sessionID: SessionSchema.ID) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionTitle") {}

const truncate = (value: string) =>
  value.length <= MAX_LENGTH ? value : `${TextBoundary.head(value, MAX_LENGTH - 3)}...`
// Framing the input as text to name keeps models from answering or carrying out the request instead.
const messagePrompt = (text: string, currentTitle?: string) =>
  `Here is the first message of the conversation:\n\n<message>\n${text}\n</message>\n\n${
    currentTitle
      ? `Current title: ${truncate(currentTitle)}\nReply with only a different title.`
      : "Reply with only the title."
  }`
const conversationPrompt = (text: string, currentTitle: string) =>
  `Here is the conversation so far:\n\n<conversation>\n${text}\n</conversation>\n\nCurrent title: ${truncate(currentTitle)}\nReply with only a different title.`
export const isUntitled = (session: SessionSchema.Info) =>
  isExactRootFallback({
    title: session.title,
    time: { created: DateTime.toEpochMillis(session.time.created) },
  })

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const llm = yield* AI.Service
    const context = yield* SessionContext.Service
    const store = yield* SessionStore.Service
    const db = (yield* Database.Service).db

    // Renames are tracked by event sequence because a rename to the current text leaves the title value unchanged.
    const latestRenameSequence = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
      const row = yield* db
        .select({ seq: EventTable.seq })
        .from(EventTable)
        .where(
          and(
            eq(EventTable.aggregate_id, sessionID),
            eq(EventTable.type, Bus.versionedType(SessionEvent.Renamed.type, SessionEvent.Renamed.durable.version)),
          ),
        )
        .orderBy(desc(EventTable.seq))
        .limit(1)
        .get()
        .pipe(Effect.orDie)
      return row?.seq ?? -1
    })

    const attempt = Effect.fn("SessionTitle.attempt")(function* (input: {
      readonly session: SessionSchema.Info
      readonly agent: Agent.Info
      readonly text: string
      readonly model: SessionRunnerModel.Resolved
    }) {
      const chunks: Array<{ id: string; text: string }> = []
      const commentary = new Set<string>()
      let failed = false
      let usage: SessionUsage.Recorded | undefined
      const recordUsage = Effect.suspend(() =>
        usage
          ? bus.publish(SessionEvent.UsageRecorded, {
              sessionID: input.session.id,
              source: "title",
              ...usage,
            })
          : Effect.void,
      )
      const prepared = yield* context.request.title({
        session: input.session,
        agent: input.agent.id,
        model: input.model,
        system: input.agent.system ? [SystemPart.make(input.agent.system)] : [],
        messages: [Message.user(input.text)],
      })
      if (prepared.event.result !== undefined) return prepared.event.result
      const metadataKey = prepared.request.model.route.providerMetadataKey ?? prepared.request.model.provider
      yield* llm.stream(prepared.request, prepared.options).pipe(
        Stream.runForEach((event) => {
          // Responses can classify a text block only when it ends; filter after the stream completes.
          if (event.type === "text-start" || event.type === "text-delta" || event.type === "text-end") {
            const phase = event.providerMetadata?.[metadataKey]?.phase
            if (phase === "commentary") commentary.add(event.id)
            if (phase === "final_answer" || phase === null) commentary.delete(event.id)
          }
          if (event.type === "text-delta") chunks.push({ id: event.id, text: event.text })
          if (event.type === "finish") {
            const step = SessionUsage.record(event.usage, input.model.cost)
            usage = usage ? SessionUsage.add(usage, step) : step
          }
          return Effect.void
        }),
        Effect.catchTag("AI.Error", () =>
          Effect.sync(() => {
            failed = true
          }),
        ),
        Effect.onInterrupt(() => recordUsage.pipe(Effect.asVoid)),
      )
      yield* recordUsage
      if (failed) return
      return chunks
        .filter((chunk) => !commentary.has(chunk.id))
        .map((chunk) => chunk.text)
        .join("")
        .split("\n")
        .map((line) => line.trim())
        .find((line) => line.length > 0)
    })

    const generate = Effect.fn("SessionTitle.generate")(function* (sessionID: SessionSchema.ID) {
      const session = yield* store.get(sessionID)
      if (!session) return
      const firstUser = yield* SessionHistory.firstUserMessage(db, session.id)
      if (!firstUser) return
      const currentTitle = session.title && !isUntitled(session) ? session.title : undefined
      const text = currentTitle
        ? yield* store.context(session.id).pipe(
            Effect.map((messages) => {
              const original = `Original request:\n${TextBoundary.head(firstUser.text, MAX_FIRST_MESSAGE_LENGTH)}`
              const recent = messages
                .flatMap((message) => {
                  if (message.type === "user" && message.id !== firstUser.id) return [`User: ${message.text.trim()}`]
                  if (message.type !== "assistant") return []
                  const text = message.content
                    .flatMap((part) => (part.type === "text" ? [part.text.trim()] : []))
                    .filter(Boolean)
                    .join("\n")
                  return text ? [`Assistant: ${text}`] : []
                })
                .join("\n\n")
              if (!recent) return conversationPrompt(original, currentTitle)
              const prefix = `${original}\n\nRecent conversation:\n`
              const budget = MAX_CONTEXT_LENGTH - conversationPrompt("", currentTitle).length - prefix.length
              return conversationPrompt(`${prefix}${TextBoundary.tail(recent, budget)}`, currentTitle)
            }),
            Effect.orElseSucceed(() => messagePrompt(firstUser.text, currentTitle)),
          )
        : messagePrompt(firstUser.text)
      const renameBasis = yield* latestRenameSequence(sessionID)
      // A Bus that persists events records renames in the event table; one that does not only exposes them live, so watch both.
      const renamedWhileGenerating = yield* Ref.make(false)
      const watchingRenames = yield* bus.subscribe(SessionEvent.Renamed).pipe(
        Stream.filter((event) => event.data.sessionID === sessionID),
        Stream.runForEach(() => Ref.set(renamedWhileGenerating, true)),
        Effect.forkChild({ startImmediately: true }),
      )
      yield* Effect.gen(function* () {
        const selection = yield* context.selectTitle(session)
        if (!selection) return
        const title =
          (yield* attempt({ session, agent: selection.agent, text, model: selection.selected })) ??
          (selection.primary && !isDeepStrictEqual(selection.selected.ref, selection.primary.ref)
            ? yield* attempt({ session, agent: selection.agent, text, model: selection.primary })
            : undefined)
        if (!title) return
        const renamed =
          (yield* Ref.get(renamedWhileGenerating)) || (yield* latestRenameSequence(sessionID)) !== renameBasis
        if (renamed) return
        const expectedSequence = (yield* Bus.latestSequence(db, sessionID)) + 1
        const current = yield* store.get(sessionID)
        if (!current || current.title !== session.title || current.title === truncate(title)) return
        yield* bus
          .publish(
            SessionEvent.Renamed,
            {
              sessionID: session.id,
              title: truncate(title),
            },
            {
              commit: (sequence) =>
                Effect.gen(function* () {
                  const latestRename = yield* latestRenameSequence(sessionID)
                  if (
                    (yield* Ref.get(renamedWhileGenerating)) ||
                    (renameBasis < latestRename && latestRename < sequence)
                  )
                    return yield* Effect.fail(new TitleChanged())
                  if (sequence !== expectedSequence) return yield* Effect.fail(new TitleChanged())
                }),
            },
          )
          .pipe(Effect.catchTag("SessionTitle.TitleChanged", () => Effect.void))
      }).pipe(Effect.ensuring(Fiber.interrupt(watchingRenames)))
    })
    return Service.of({ generate })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Bus.node, aiClient, SessionContext.node, SessionStore.node, Database.node],
})
