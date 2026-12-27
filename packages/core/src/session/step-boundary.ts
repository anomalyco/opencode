export * as SessionStep from "./step-boundary.js"

import { and, asc, eq } from "drizzle-orm"
import { Effect } from "effect"
import { SessionTurn } from "@opencode/util/session-turn"
import type { Database } from "../database/database.js"
import { SessionMessage } from "./message.js"
import { SessionSchema } from "./schema.js"
import { SessionMessageTable } from "./sql.js"

export type Position = SessionTurn.StepPosition

/**
 * Where each of a session's inference steps sits: one entry per assistant message, since the runner
 * mints exactly one of those per provider request (`SessionRunner.runStep`). Reads only `id`, `type`
 * and `seq`, so it never loads message bodies.
 *
 * Shares {@link SessionTurn.steps} with the TUI, so a step the user picks on screen and the step the
 * server reverts are the same unit by construction rather than by convention.
 */
export const ordinals = Effect.fn("SessionStep.ordinals")(function* (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
) {
  const rows = yield* db
    .select({ id: SessionMessageTable.id, type: SessionMessageTable.type })
    .from(SessionMessageTable)
    .where(eq(SessionMessageTable.session_id, sessionID))
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  return SessionTurn.steps(rows) satisfies ReadonlyMap<SessionMessage.ID, Position>
})

/** The newest inference step in a session, or undefined when it has run none. */
export const latest = Effect.fn("SessionStep.latest")(function* (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
) {
  const rows = yield* db
    .select({ id: SessionMessageTable.id })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "assistant")))
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  return rows.at(-1)?.id
})

/** See {@link SessionTurn.summarize}: a deterministic line, never a generated one. */
export const summarize = (message: SessionMessage.Assistant) => SessionTurn.summarize(message)
