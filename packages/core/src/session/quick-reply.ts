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

/** Set while a slash command, plugin, or agent admits a prompt, which never gets a quick reply. */
export const NonHuman = Context.Reference<boolean>("@opencode/SessionQuickReply/NonHuman", {
  defaultValue: () => false,
})

/** Internal prompt metadata carrying a non-human origin through admission to the runner. */
export const NON_HUMAN_METADATA_KEY = "$opencodeNonHumanPrompt"

const QUICK_REPLY_INSTRUCTION = [
  "The user sent the following message while you are still working on the current turn.",
  "Answer it immediately with a short quick reply (one or two sentences) using only what you already know from this conversation.",
  "Do not call tools, do not describe your plan, and do not repeat the question.",
  "The main turn keeps working and will read this message later with your quick reply quoted as a note.",
].join(" ")

export interface Interface {
  /** Runs a drain, answering user prompts admitted meanwhile; its end aborts and clears them. */
  readonly during: <A, E>(sessionID: SessionSchema.ID, drain: Effect.Effect<A, E>) => Effect.Effect<A, E>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionQuickReply") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const llm = yield* AI.Service
    const context = yield* SessionContext.Service
    const db = (yield* Database.Service).db
    const active = new Map<SessionSchema.ID, FiberMap.FiberMap<SessionMessage.ID>>()

    const publish = (
      sessionID: SessionSchema.ID,
      inboxID: SessionMessage.ID,
      quickReply: SessionInbox.QuickReply | null,
    ) => bus.publish(SessionEvent.InboxQuickReplyUpdated, { sessionID, inboxID, quickReply })

    const reply = Effect.fn("SessionQuickReply.reply")(function* (
      sessionID: SessionSchema.ID,
      inboxID: SessionMessage.ID,
      text: string,
    ) {
      if (!(yield* SessionInbox.find(db, inboxID))) return
      yield* publish(sessionID, inboxID, { status: "pending" })
      const selection = yield* context.select(sessionID)
      const model = yield* context.resolveModel(selection.session, { kind: "generate", agent: selection.agent.id })
      const history = yield* SessionHistory.preview(db, sessionID, selection.instructions, model)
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
          Message.user(text),
        ],
      })
      const response = yield* llm.generate(prepared.request, prepared.options)
      yield* bus.publish(SessionEvent.UsageRecorded, {
        sessionID,
        source: "generate",
        ...SessionUsage.record(response.usage, model.cost),
      })
      const answer = Message.text(response.message).trim()
      yield* publish(sessionID, inboxID, answer ? { status: "answered", text: answer } : null)
    })

    // One stream keeps a prompt's admission ordered before its delivery or cancellation.
    yield* bus.subscribe([SessionEvent.InboxEnqueued, SessionEvent.InboxDelivered, SessionEvent.InboxCancelled]).pipe(
      Stream.runForEach((event) => {
        const runs = active.get(event.data.sessionID)
        if (!runs) return Effect.void
        if (event.type !== SessionEvent.InboxEnqueued.type) return FiberMap.remove(runs, event.data.inboxID)
        const item = event.data.item
        if (item.type !== "user" || !item.payload.text.trim() || item.payload.metadata?.[NON_HUMAN_METADATA_KEY] === true)
          return Effect.void
        const sessionID = event.data.sessionID
        const inboxID = event.data.inboxID
        return FiberMap.run(
          runs,
          inboxID,
          reply(sessionID, inboxID, item.payload.text).pipe(
            Effect.catchCause((cause) =>
              Cause.hasInterruptsOnly(cause) ? Effect.void : publish(sessionID, inboxID, null).pipe(Effect.ignore),
            ),
          ),
          { onlyIfMissing: true },
        )
      }),
      Effect.forkScoped({ startImmediately: true }),
    )

    const end = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, runs: FiberMap.FiberMap<SessionMessage.ID>) {
      active.delete(sessionID)
      yield* FiberMap.clear(runs)
      const rows = yield* db
        .select({ id: SessionInboxTable.id })
        .from(SessionInboxTable)
        .where(and(eq(SessionInboxTable.session_id, sessionID), isNotNull(SessionInboxTable.quick_reply)))
        .all()
        .pipe(Effect.orDie)
      yield* Effect.forEach(rows, (row) => publish(sessionID, row.id, null).pipe(Effect.ignore), { discard: true })
    })

    return Service.of({
      during: (sessionID, drain) =>
        Effect.gen(function* () {
          const runs = yield* FiberMap.make<SessionMessage.ID>()
          active.set(sessionID, runs)
          return yield* drain.pipe(Effect.ensuring(end(sessionID, runs)))
        }).pipe(Effect.scoped),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Bus.node, aiClient, SessionContext.node, Database.node],
})
