export * as SessionDoorbell from "./doorbell.js"

import { and, eq, isNull, sql } from "drizzle-orm"
import { Effect } from "effect"
import type { Database } from "../database/database.js"
import type { SessionSchema } from "./schema.js"
import { SessionTable } from "./sql.js"

/**
 * The durable doorbell: whether a Session owes a drain.
 *
 * `session_inbox` holds unpromoted content; `(time_suspended, doorbell)` holds the Session's
 * operational state:
 *
 * ```text
 *   time_suspended  doorbell
 *   NULL            false      idle
 *   NULL            true       ringing: owes a drain nobody has claimed yet
 *   set             false      draining
 *   set             true       draining, with a coalesced wake for one more drain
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

const ringing = (sessionID: SessionSchema.ID) =>
  and(eq(SessionTable.id, sessionID), sql`${SessionTable.doorbell} = 1`, isNull(SessionTable.revert))

/**
 * 1 when a drain is claimed or ringing, so the Session's pending inbox rows will be processed; else 0.
 * A doorbell muted by a staged revert does not count: nothing drains the Session until the user acts.
 */
export const owed = sql<number>`(${SessionTable.time_suspended} IS NOT NULL OR (${SessionTable.doorbell} = 1 AND ${SessionTable.revert} IS NULL))`

/**
 * Records work that needs a drain. A reverted Session may ring: the doorbell stays muted until
 * the revert clears (or is cleared itself when the revert commits).
 */
export const ring = (db: DatabaseService, sessionID: SessionSchema.ID) =>
  db
    .update(SessionTable)
    .set({ doorbell: true, ...pinned })
    .where(eq(SessionTable.id, sessionID))
    .run()
    .pipe(Effect.orDie, Effect.asVoid)

/** Whether the doorbell rings, without taking it. Muted while reverted. */
export const peek = (db: DatabaseService, sessionID: SessionSchema.ID) =>
  db
    .select({ id: SessionTable.id })
    .from(SessionTable)
    .where(ringing(sessionID))
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => row !== undefined),
    )

/** Clears the doorbell for a drain that already holds the claim. */
export const take = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  const taken = yield* db
    .update(SessionTable)
    .set({ doorbell: false, ...pinned })
    .where(ringing(sessionID))
    .returning({ id: SessionTable.id })
    .get()
    .pipe(Effect.orDie)
  return taken !== undefined
})

/**
 * Moves the doorbell into a claim: sets `time_suspended` when unclaimed and takes the doorbell,
 * atomically with `Execution.Started`. An unforced start that takes nothing claims nothing: it
 * was silenced and rolls back.
 */
export const claimAndTake = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  time: number,
) {
  const taken = yield* db
    .update(SessionTable)
    .set({ time_suspended: sql`coalesce(${SessionTable.time_suspended}, ${time})`, doorbell: false, ...pinned })
    .where(ringing(sessionID))
    .returning({ id: SessionTable.id })
    .get()
    .pipe(Effect.orDie)
  return taken !== undefined
})

/** Silences the doorbell. */
export const silence = (db: DatabaseService, sessionID: SessionSchema.ID) =>
  db
    .update(SessionTable)
    .set({ doorbell: false, ...pinned })
    .where(eq(SessionTable.id, sessionID))
    .run()
    .pipe(Effect.orDie, Effect.asVoid)

/** Drops claim, resume accounting and doorbell for a Session nobody will ever drain again. */
export const abandon = (db: DatabaseService, sessionID: SessionSchema.ID) =>
  db
    .update(SessionTable)
    .set({
      time_suspended: null,
      resume_attempts: 0,
      doorbell: false,
      execution_owner: null,
      execution_owner_generation: null,
      execution_heartbeat_expires_at: null,
      ...pinned,
    })
    .where(eq(SessionTable.id, sessionID))
    .run()
    .pipe(Effect.orDie, Effect.asVoid)

/** Unclaimed Sessions whose doorbell is set, optionally including ones muted by a staged revert. */
export const listRinging = (db: DatabaseService, options?: { readonly includeMuted?: boolean }) => {
  const active = and(sql`${SessionTable.doorbell} = 1`, isNull(SessionTable.time_suspended))
  return db
    .select({ id: SessionTable.id })
    .from(SessionTable)
    .where(options?.includeMuted ? active : and(active, isNull(SessionTable.revert)))
    .all()
    .pipe(
      Effect.orDie,
      Effect.map((rows) => rows.map((row) => row.id)),
    )
}
