export * as SessionDoorbell from "./doorbell.js"

import { and, eq, inArray, isNotNull, isNull, sql } from "drizzle-orm"
import { Effect } from "effect"
import type { Database } from "../database/database.js"
import type { Promotable } from "./inbox.js"
import type { SessionSchema } from "./schema.js"
import { SessionTable } from "./sql.js"

/**
 * The durable doorbell: whether a Session owes a drain, and the scope that drain needs.
 *
 * `session_inbox` holds unpromoted content; `(time_suspended, doorbell)` holds the Session's
 * operational state:
 *
 * ```text
 *   time_suspended  doorbell
 *   NULL            NULL       idle
 *   NULL            set        ringing: owes a drain nobody has claimed yet
 *   set             NULL       draining
 *   set             set        draining, with a coalesced wake for one more drain
 * ```
 *
 * Work moves between the two columns inside one SQLite transaction, so a crash at any point
 * leaves either a claim (resumed on restart) or a ringing doorbell (poked on restart). Nothing
 * here lives in memory. Every write pins `time_updated`: operational bookkeeping never reorders
 * the session list.
 *
 * These are flat statements: callers that read and write (`take`, `claimAndTake`) run them
 * inside a transaction they own.
 */

type DatabaseService = Database.Interface["db"]

const pinned = { time_updated: sql`${SessionTable.time_updated}` }

const muted = (sessionID: SessionSchema.ID) => and(eq(SessionTable.id, sessionID), isNull(SessionTable.revert))

/**
 * Records work that needs a drain. "input" subsumes "steer". A reverted Session may ring: the
 * doorbell stays muted until the revert clears (or is cleared itself when the revert commits).
 */
export const ring = (db: DatabaseService, sessionID: SessionSchema.ID, scope: Promotable) =>
  db
    .update(SessionTable)
    .set({
      doorbell: scope === "input" ? "input" : sql`coalesce(${SessionTable.doorbell}, 'steer')`,
      ...pinned,
    })
    .where(eq(SessionTable.id, sessionID))
    .run()
    .pipe(Effect.orDie, Effect.asVoid)

/** Widens a ringing `"steer"` doorbell to `"input"` without ringing a silent one. */
export const widen = (db: DatabaseService, sessionID: SessionSchema.ID) =>
  db
    .update(SessionTable)
    .set({ doorbell: "input", time_updated: sql`${SessionTable.time_updated}` })
    .where(and(eq(SessionTable.id, sessionID), eq(SessionTable.doorbell, "steer")))
    .run()
    .pipe(Effect.orDie, Effect.asVoid)

/** The doorbell's scope, without taking it. Muted while reverted. */
export const peek = (db: DatabaseService, sessionID: SessionSchema.ID) =>
  db
    .select({ doorbell: SessionTable.doorbell })
    .from(SessionTable)
    .where(muted(sessionID))
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => row?.doorbell ?? undefined),
    )

/** Clears the doorbell for a drain that already holds the claim, returning the scope it had. */
export const take = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  const scope = yield* peek(db, sessionID)
  if (scope === undefined) return undefined
  yield* silence(db, sessionID)
  return scope
})

/**
 * Moves the doorbell into a claim: sets `time_suspended` when unclaimed and takes the doorbell,
 * atomically with `Execution.Started`. Returns the scope taken. An unforced start that takes nothing
 * claims nothing: it was silenced and rolls back.
 */
export const claimAndTake = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  force: boolean,
) {
  const taken = yield* take(db, sessionID)
  if (!force && taken === undefined) return undefined
  yield* db
    .update(SessionTable)
    .set({ time_suspended: Date.now(), ...pinned })
    .where(and(eq(SessionTable.id, sessionID), isNull(SessionTable.time_suspended)))
    .run()
    .pipe(Effect.orDie)
  return taken
})

/** Silences the doorbell. */
export const silence = (db: DatabaseService, sessionID: SessionSchema.ID) =>
  db
    .update(SessionTable)
    .set({ doorbell: null, ...pinned })
    .where(eq(SessionTable.id, sessionID))
    .run()
    .pipe(Effect.orDie, Effect.asVoid)

/** Drops claim, resume accounting and doorbell for Sessions nobody will ever drain again. */
export const abandon = (db: DatabaseService, sessionIDs: ReadonlyArray<SessionSchema.ID>) =>
  sessionIDs.length === 0
    ? Effect.void
    : db
        .update(SessionTable)
        .set({ time_suspended: null, resume_attempts: 0, doorbell: null, ...pinned })
        .where(inArray(SessionTable.id, [...sessionIDs]))
        .run()
        .pipe(Effect.orDie, Effect.asVoid)

/** Unclaimed Sessions whose doorbell is set, optionally including ones muted by a staged revert. */
export const listRinging = (db: DatabaseService, options?: { readonly includeMuted?: boolean }) => {
  const ringing = and(isNotNull(SessionTable.doorbell), isNull(SessionTable.time_suspended))
  return db
    .select({ id: SessionTable.id })
    .from(SessionTable)
    .where(options?.includeMuted ? ringing : and(ringing, isNull(SessionTable.revert)))
    .all()
    .pipe(
      Effect.orDie,
      Effect.map((rows) => rows.map((row) => row.id)),
    )
}
