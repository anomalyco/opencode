export * as SessionRevert from "./revert.js"

import { and, asc, desc, eq, gt, sql } from "drizzle-orm"
import { Effect } from "effect"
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
import { SessionMessageTable } from "./sql.js"

interface BoundaryInput {
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID
  readonly files?: boolean
}

// Taking back the last interrupted prompt before an answer or tool call cannot undo an
// earlier execute cell. Check the stored tail rather than comparing client-supplied IDs.
export const unanswered = Effect.fnUntraced(function* (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
  messageID: SessionMessage.ID,
) {
  const [last, previous, prompt] = yield* db
    .select({
      id: SessionMessageTable.id,
      type: SessionMessageTable.type,
      outcome: sql<string | null>`json_extract(${SessionMessageTable.data}, '$.outcome')`,
    })
    .from(SessionMessageTable)
    .where(eq(SessionMessageTable.session_id, sessionID))
    .orderBy(desc(SessionMessageTable.seq))
    .limit(3)
    .all()
    .pipe(Effect.orDie)
  if (last?.type !== "idle" || last.outcome !== "interrupted") return false
  if (previous?.type === "user") return previous.id === messageID
  if (previous?.type !== "assistant" || prompt?.type !== "user" || prompt.id !== messageID) return false
  const row = yield* db
    .select()
    .from(SessionMessageTable)
    .where(eq(SessionMessageTable.id, previous.id))
    .get()
    .pipe(Effect.orDie)
  if (!row) return false
  const [stored] = yield* SessionHistory.withParts(db, [row])
  const step = yield* SessionHistory.decodeMessageRow(stored ?? row).pipe(Effect.orElseSucceed(() => undefined))
  return (
    step?.type === "assistant" &&
    step.content.every((part) => part.type === "reasoning" || (part.type === "text" && !part.text.trim()))
  )
})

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

export const commit = Effect.fn("SessionRevert.commit")(function* (bus: Bus.Interface, session: SessionSchema.Info) {
  if (!session.revert) return
  yield* bus.publish(SessionEvent.RevertEvent.Committed, {
    sessionID: session.id,
    to: session.revert.messageID,
  })
})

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
