export * as SessionRevert from "./revert.js"

import { and, asc, eq, gte } from "drizzle-orm"
import { Effect } from "effect"
import { Database } from "../database/database.js"
import { Bus } from "../bus.js"
import { Instance } from "../instance/service.js"
import { RelativePath } from "../schema.js"
import { Snapshot } from "../snapshot.js"
import { SessionEvent } from "./event.js"
import { MessageNotFoundError, RevertConflictError } from "./error.js"
import { SessionMessage } from "./message.js"
import { SessionRevertPreview } from "./revert-preview.js"
import { SessionSchema } from "./schema.js"
import { SessionHistory } from "./history.js"
import { SessionMessageTable } from "./sql.js"

interface BoundaryInput {
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID
  readonly files?: boolean
}

export const stage = Effect.fn("SessionRevert.stage")(function* (input: {
  session: SessionSchema.Info
  messageID: SessionMessage.ID
  files?: boolean
  /**
   * Refuse a `files` rollback that would overwrite a change made outside the discarded steps, with
   * {@link RevertConflictError} naming the paths, instead of restoring over it. Prompt-level `/undo`
   * leaves this unset and keeps its long-standing behaviour of restoring whatever the turn touched.
   */
  safe?: boolean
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
    if (revertFiles) for (const [file, tree] of next.files) restore.set(file, tree)
    // Checked before the first write, so a refused rollback leaves the session and working copy alone.
    if (revertFiles && input.safe === true) {
      const conflicting = yield* SessionRevertPreview.conflicts({
        session: input.session,
        restore,
        settled: next.settled,
      })
      if (conflicting.length > 0)
        return yield* new RevertConflictError({
          sessionID: input.session.id,
          messageID: input.messageID,
          files: conflicting,
        })
    }
    if (restore.size) yield* snapshot.restore({ files: restore })
    const files =
      revertFiles && original
        ? yield* snapshot.diff({
            from: original,
            to: (yield* snapshot.capture()) ?? original,
            paths: Array.from(next.files.keys()),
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
  if (input.files === false) return { files: new Map<RelativePath, Snapshot.ID>(), settled: undefined }
  // Inclusive of the boundary: a commit deletes from `boundary.seq` on, so the boundary message's own
  // writes have to go back too. It makes no difference for a user message, which records no snapshot,
  // but an assistant boundary is one inference step and its writes are exactly what a step undo removes.
  const rows = yield* db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, input.sessionID),
        eq(SessionMessageTable.type, "assistant"),
        gte(SessionMessageTable.seq, boundary.seq),
      ),
    )
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  const files = new Map<RelativePath, Snapshot.ID>()
  // The newest tree the discarded steps left behind, so a safe rollback can tell their own writes
  // from a change something else made afterwards.
  let settled: Snapshot.ID | undefined
  for (const row of rows) {
    const message = SessionHistory.decodeMessageRowSync(row)
    if (message.type !== "assistant") continue
    if (message.snapshot?.end) settled = message.snapshot.end
    if (!message.snapshot?.start) continue
    for (const file of message.snapshot.files ?? []) if (!files.has(file)) files.set(file, message.snapshot.start)
  }
  return { files, settled }
})
