export * as SessionRevert from "./revert.js"

import { and, asc, desc, eq, gt, inArray } from "drizzle-orm"
import { Effect } from "effect"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import { Database } from "../database/database.js"
import { Bus } from "../bus.js"
import { Instance } from "../instance/service.js"
import { RelativePath } from "../schema.js"
import { Snapshot } from "../snapshot.js"
import { SessionEvent } from "./event.js"
import { MessageNotFoundError } from "./error.js"
import { SessionMessage } from "./message.js"
import { SessionSchema } from "./schema.js"
import { SessionHistory } from "./history.js"
import { SessionMessageTable, SessionTable } from "./sql.js"

interface BoundaryInput {
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID
  readonly files?: boolean
}

export const stage = Effect.fn("SessionRevert.stage")(function* (input: {
  session: SessionSchema.Info
  messageID: SessionMessage.ID
  files?: boolean
  /** Runs after validating `messageID` and before capturing or restoring files. */
  beforeRestore?: Effect.Effect<void>
}) {
  const instances = yield* Instance.Service
  const database = yield* Database.Service
  const bus = yield* Bus.Service

  return yield* Effect.gen(function* () {
    const revertFiles = input.files !== false
    const next = yield* plan(database.db, {
      sessionID: input.session.id,
      messageID: input.messageID,
      files: revertFiles,
    })
    if (input.beforeRestore !== undefined) yield* input.beforeRestore
    const snapshot = yield* Snapshot.Service
    const original = revertFiles
      ? (input.session.revert?.snapshot ?? (yield* snapshot.capture()))
      : input.session.revert?.snapshot
    const restore = new Map<RelativePath, Snapshot.ID>()
    if (original) {
      for (const file of input.session.revert?.files ?? []) restore.set(RelativePath.make(file.file), original)
    }
    if (revertFiles) for (const [file, tree] of next) restore.set(file, tree)
    if (restore.size) yield* snapshot.restore({ files: restore })
    const files =
      revertFiles && original
        ? yield* snapshot.diff({
            from: original,
            to: (yield* snapshot.capture()) ?? original,
            paths: Array.from(next.keys()),
          })
        : []
    const revert = {
      messageID: input.messageID,
      snapshot: revertFiles ? original : undefined,
      files,
    } satisfies SessionSchema.Info["revert"]
    yield* bus.publish(SessionEvent.RevertEvent.Staged, {
      sessionID: input.session.id,
      revert,
    })
    return revert
  }).pipe(instances.provide(input.session))
})

export const clear = Effect.fn("SessionRevert.clear")(function* (session: SessionSchema.Info) {
  const instances = yield* Instance.Service
  const bus = yield* Bus.Service
  yield* Effect.gen(function* () {
    const snapshot = yield* Snapshot.Service
    if (!session.revert) return
    const original = session.revert.snapshot
    if (original)
      yield* snapshot.restore({
        files: new Map((session.revert.files ?? []).map((file) => [RelativePath.make(file.file), original])),
      })
    yield* bus.publish(SessionEvent.RevertEvent.Cleared, {
      sessionID: session.id,
    })
  }).pipe(instances.provide(session))
})

export const commit = Effect.fn("SessionRevert.commit")(function* (
  bus: Bus.Interface,
  db: Database.Interface["db"],
  session: SessionSchema.Info,
) {
  if (!session.revert) return
  yield* bus.publish(SessionEvent.RevertEvent.Committed, {
    sessionID: session.id,
    to: session.revert.messageID,
  })
  // Committing removes rows at or after the boundary, including model/agent switches made while staged.
  // Re-record active selections when the surviving transcript ends on a different model or agent.
  const current = yield* db
    .select({ model: SessionTable.model, agent: SessionTable.agent })
    .from(SessionTable)
    .where(eq(SessionTable.id, session.id))
    .get()
    .pipe(Effect.orDie)
  if (!current) return
  const model = decodeStoredModel(current.model)
  if (model) {
    const surviving = yield* latestModel(db, session.id)
    if (surviving && !sameModel(surviving, model)) {
      yield* bus.publish(SessionEvent.ModelSelected, {
        sessionID: session.id,
        model,
        previous: surviving,
      })
    }
  }
  if (current.agent) {
    const surviving = yield* latestAgent(db, session.id)
    if (surviving && surviving !== current.agent) {
      yield* bus.publish(SessionEvent.AgentSelected, {
        sessionID: session.id,
        agent: current.agent,
        previous: surviving,
      })
    }
  }
})

function decodeStoredModel(model: typeof SessionTable.$inferSelect.model) {
  if (!model) return undefined
  return Model.Ref.make({
    id: Model.ID.make(model.id),
    providerID: Provider.ID.make(model.providerID),
    ...(model.variant === undefined ? {} : { variant: Model.VariantID.make(model.variant) }),
  })
}

function sameModel(a: Model.Ref, b: Model.Ref) {
  return a.providerID === b.providerID && a.id === b.id && (a.variant ?? "default") === (b.variant ?? "default")
}

function latestModel(db: Database.Interface["db"], sessionID: SessionSchema.ID) {
  return db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        inArray(SessionMessageTable.type, ["model-switched", "assistant"]),
      ),
    )
    .orderBy(desc(SessionMessageTable.seq))
    .limit(1)
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => {
        if (!row) return undefined
        const message = SessionHistory.decodeMessageRowSync(row)
        if (message.type === "model-switched" || message.type === "assistant") return message.model
        return undefined
      }),
    )
}

function latestAgent(db: Database.Interface["db"], sessionID: SessionSchema.ID) {
  return db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        inArray(SessionMessageTable.type, ["agent-switched", "assistant"]),
      ),
    )
    .orderBy(desc(SessionMessageTable.seq))
    .limit(1)
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => {
        if (!row) return undefined
        const message = SessionHistory.decodeMessageRowSync(row)
        if (message.type === "agent-switched" || message.type === "assistant") return message.agent
        return undefined
      }),
    )
}

const plan = Effect.fn("SessionRevert.plan")(function* (db: Database.Interface["db"], input: BoundaryInput) {
  const boundary = yield* db
    .select({ seq: SessionMessageTable.seq })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, input.sessionID), eq(SessionMessageTable.id, input.messageID)))
    .get()
    .pipe(Effect.orDie)
  if (!boundary) return yield* new MessageNotFoundError(input)
  if (input.files === false) return new Map<RelativePath, Snapshot.ID>()
  const rows = yield* db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, input.sessionID),
        eq(SessionMessageTable.type, "assistant"),
        gt(SessionMessageTable.seq, boundary.seq),
      ),
    )
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  const files = new Map<RelativePath, Snapshot.ID>()
  for (const row of rows) {
    const message = SessionHistory.decodeMessageRowSync(row)
    if (message.type !== "assistant" || !message.snapshot?.start) continue
    for (const file of message.snapshot.files ?? []) if (!files.has(file)) files.set(file, message.snapshot.start)
  }
  return files
})
