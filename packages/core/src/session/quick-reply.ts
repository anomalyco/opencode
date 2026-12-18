export * as SessionQuickReply from "./quick-reply.js"

import { AI, Message, SystemPart } from "@opencode/ai/effect"
import { and, eq, isNotNull } from "drizzle-orm"
import { Cause, Context, Effect, FiberMap, Layer, Stream } from "effect"
import { Bus } from "../bus.js"
import { Database } from "../database/database.js"
import { aiClient } from "../effect/app-node-platform.js"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { SessionContext } from "./context.js"
import { SessionEvent } from "./event.js"
import { SessionHistory } from "./history.js"
import { SessionInbox } from "./inbox.js"
import { SessionModelRequest } from "./model-request.js"
import type { SessionMessage } from "./message.js"
import { SessionSchema } from "./schema.js"
import { SessionInboxTable } from "./sql.js"
import { SessionUsage } from "./usage.js"

/** Marks prompts expanded from a slash command, which never get a quick reply. */
export const Origin = Context.Reference<"command" | undefined>("@opencode/SessionQuickReply/Origin", {
  defaultValue: () => undefined,
})

/** Internal prompt metadata carrying the command origin through admission to the runner. */
export const COMMAND_METADATA_KEY = "$opencodeCommand"

const QUICK_REPLY_INSTRUCTION = [
  "The user sent the following message while you are still working on the current turn.",
  "Answer it immediately with a short quick reply (one or two sentences) using only what you already know from this conversation.",
  "Do not call tools, do not describe your plan, and do not repeat the question.",
  "The main turn keeps working and will read this message later with your quick reply quoted as a note.",
].join(" ")

export interface Interface {
  readonly start: (input: {
    readonly sessionID: SessionSchema.ID
    readonly inboxID: SessionMessage.ID
    readonly text: string
  }) => Effect.Effect<void>
  /** Aborts in-flight quick replies and clears their pending state when a turn ends. */
  readonly end: (sessionID: SessionSchema.ID) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionQuickReply") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const llm = yield* AI.Service
    const context = yield* SessionContext.Service
    const db = (yield* Database.Service).db
    const runs = yield* FiberMap.make<string, void, never>()
    const key = (sessionID: SessionSchema.ID, inboxID: SessionMessage.ID) => `${sessionID}\0${inboxID}`

    const publish = (input: {
      readonly sessionID: SessionSchema.ID
      readonly inboxID: SessionMessage.ID
      readonly quickReply: SessionInbox.QuickReply | null
    }) =>
      bus
        .publish(SessionEvent.InboxQuickReplyUpdated, {
          sessionID: input.sessionID,
          inboxID: input.inboxID,
          quickReply: input.quickReply,
        })
        .pipe(Effect.asVoid)

    const run = Effect.fn("SessionQuickReply.run")(function* (input: {
      readonly sessionID: SessionSchema.ID
      readonly inboxID: SessionMessage.ID
      readonly text: string
    }) {
      const pending = yield* SessionInbox.find(db, input.inboxID)
      if (!pending || pending.sessionID !== input.sessionID || pending.type !== "user") return
      yield* publish({
        ...input,
        quickReply: SessionInbox.QuickReply.make({ status: "pending" }),
      })
      const selection = yield* context.select(input.sessionID)
      const model = yield* context.resolveModel(selection.session, {
        kind: "generate",
        agent: selection.agent.id,
      })
      const history = yield* SessionHistory.preview(db, input.sessionID, selection.instructions, model)
      const transcript = SessionModelRequest.baseTranscript({
        agent: selection.agent.info,
        model,
        tools: selection.tools,
        initial: history.initial,
        messages: history.messages,
        attachmentPaths: yield* context.attachmentPaths(history.messages),
      })
      const prepared = yield* context.request.generate({
        session: selection.session,
        agent: selection.agent.id,
        model,
        system: [...transcript.system, SystemPart.make(QUICK_REPLY_INSTRUCTION)],
        messages: [
          ...transcript.messages,
          ...(history.instructionUpdate ? [Message.system(history.instructionUpdate)] : []),
          Message.user(input.text),
        ],
      })
      const response = yield* llm.generate(prepared.request, prepared.options)
      const text = Message.text(response.message).trim()
      if (text.length === 0) {
        yield* publish({ ...input, quickReply: null })
        return
      }
      const current = yield* SessionInbox.find(db, input.inboxID)
      if (current?.type !== "user" || current.quickReply?.status !== "pending") return
      const usage = SessionUsage.record(response.usage, model.cost)
      yield* bus.publish(SessionEvent.UsageRecorded, { sessionID: input.sessionID, source: "generate", ...usage })
      yield* publish({
        ...input,
        quickReply: SessionInbox.QuickReply.make({ status: "answered", text }),
      })
    })

    const execute = (input: Parameters<Interface["start"]>[0]) =>
      run(input).pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.void
            : publish({
                sessionID: input.sessionID,
                inboxID: input.inboxID,
                quickReply: null,
              }).pipe(Effect.ignore),
        ),
      )

    const cancelSession = (sessionID: SessionSchema.ID) => {
      const prefix = `${sessionID}\0`
      return Effect.forEach(
        Array.from(runs, ([key]) => key),
        (key) => (key.startsWith(prefix) ? FiberMap.remove(runs, key) : Effect.void),
        { discard: true },
      )
    }

    yield* bus
      .subscribe([SessionEvent.InboxDelivered, SessionEvent.InboxCancelled])
      .pipe(
        Stream.runForEach((event) => FiberMap.remove(runs, key(event.data.sessionID, event.data.inboxID))),
        Effect.forkScoped({ startImmediately: true }),
      )

    const start: Interface["start"] = (input) => {
      if (input.text.trim().length === 0) return Effect.void
      return FiberMap.run(runs, key(input.sessionID, input.inboxID), execute(input), {
        onlyIfMissing: true,
      }).pipe(Effect.asVoid, Effect.orDie)
    }

    const end: Interface["end"] = (sessionID) =>
      Effect.gen(function* () {
        yield* cancelSession(sessionID)
        const rows = yield* db
          .select({ id: SessionInboxTable.id })
          .from(SessionInboxTable)
          .where(and(eq(SessionInboxTable.session_id, sessionID), isNotNull(SessionInboxTable.quick_reply_status)))
          .all()
          .pipe(Effect.orDie)
        yield* Effect.forEach(
          rows,
          (row) =>
            publish({
              sessionID,
              inboxID: row.id,
              quickReply: null,
            }).pipe(Effect.ignore),
          { discard: true },
        )
      })

    return Service.of({ start, end })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Bus.node, aiClient, SessionContext.node, Database.node],
})
