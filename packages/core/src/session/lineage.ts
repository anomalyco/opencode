export * as SessionLineage from "./lineage.js"

import { and, desc, eq, lte, notInArray, or, sql, type SQL } from "drizzle-orm"
import type { AnySQLiteColumn } from "drizzle-orm/sqlite-core"
import { Cause, Context, Effect } from "effect"
import type { Database } from "../database/database.js"
import { Flag } from "../flag.js"
import type { Instance } from "../instance/service.js"
import type { SessionMessage } from "./message.js"
import type { SessionSchema } from "./schema.js"
import { SessionHistoryBaseTable, SessionMessageTable } from "./sql.js"

type DatabaseService = Database.Interface["db"]

/**
 * Whether a fork's projection records a `session_history_base` edge instead of copying parent rows.
 * `Session.fork` sets it from the parent's location; a replayed fork without it copies rows.
 */
export const ForkReferenced = Context.Reference<boolean>("@opencode/SessionLineage/ForkReferenced", {
  defaultValue: () => false,
})

/** Resolves `experimental.referenced_forks` in `session`'s location, falling back to copying on lookup failure. */
export const enabledFor = (instances: Instance.Interface, session: SessionSchema.Info): Effect.Effect<boolean> =>
  Flag.enabled("referenced_forks").pipe(
    instances.provide(session),
    Effect.catchCause((cause) =>
      Cause.hasInterrupts(cause)
        ? Effect.failCause(Cause.fromReasons<never>(cause.reasons.filter(Cause.isInterruptReason)))
        : Effect.logWarning("could not resolve experimental.referenced_forks; copying fork history", { cause }).pipe(
            Effect.as(false),
          ),
    ),
  )

/** One contiguous, non-overlapping sequence range owned by a single session. */
export interface Segment {
  readonly sessionID: SessionSchema.ID
  /** Inclusive upper bound for ancestor segments; undefined on the leaf session. */
  readonly maxSeq: number | undefined
}

/** Resolved physical history of a session, ordered oldest segment to newest (leaf last). */
export interface Info {
  readonly sessionID: SessionSchema.ID
  readonly segments: ReadonlyArray<Segment>
  /** Message IDs in ancestor segments that were still unsettled when a fork was taken. */
  readonly excluded: ReadonlyArray<SessionMessage.ID>
}

export interface Columns {
  readonly sessionID: AnySQLiteColumn
  readonly seq: AnySQLiteColumn
  readonly id: AnySQLiteColumn
}

const messageColumns: Columns = {
  sessionID: SessionMessageTable.session_id,
  seq: SessionMessageTable.seq,
  id: SessionMessageTable.id,
}

/** Matches `session_message` rows whose projection has reached a terminal state. */
export const settledFilter: SQL = and(
  sql`${SessionMessageTable.type} != 'assistant' or json_extract(${SessionMessageTable.data}, '$.time.completed') is not null`,
  sql`${SessionMessageTable.type} != 'shell' or json_extract(${SessionMessageTable.data}, '$.status') != 'running'`,
  sql`${SessionMessageTable.type} != 'compaction' or json_extract(${SessionMessageTable.data}, '$.status') != 'running'`,
)!

/** Matches `session_message` rows that are still in flight and may mutate in place on the parent. */
export const unsettledFilter: SQL = or(
  and(eq(SessionMessageTable.type, "assistant"), sql`json_extract(${SessionMessageTable.data}, '$.time.completed') is null`),
  and(eq(SessionMessageTable.type, "shell"), sql`json_extract(${SessionMessageTable.data}, '$.status') = 'running'`),
  and(eq(SessionMessageTable.type, "compaction"), sql`json_extract(${SessionMessageTable.data}, '$.status') = 'running'`),
)!

// Installed on demand before writing the first `session_history_base` row so a downgraded binary
// cannot silently wipe a fork's inherited rows via `RevertEvent.Committed` (SQLite 3.36-safe).
// Parent session deletion is separately guarded by `session_history_base`'s `ON DELETE RESTRICT` FK.
const GUARD_TRIGGER = `CREATE TRIGGER IF NOT EXISTS session_history_base_message_guard
BEFORE DELETE ON session_message
WHEN EXISTS (
  SELECT 1 FROM session_history_base
  WHERE base_session_id = OLD.session_id AND base_seq >= OLD.seq
)
BEGIN
  SELECT RAISE(ABORT, 'cannot delete session_message referenced by a fork');
END`

export const ensureGuard = (db: DatabaseService) => db.run(sql.raw(GUARD_TRIGGER)).pipe(Effect.asVoid, Effect.orDie)

/** Stable cache-invalidation key; empty for standalone sessions. */
export function key(lineage: Info): string {
  if (lineage.segments.length === 1 && lineage.excluded.length === 0) return ""
  const ranges = lineage.segments.map((segment) => `${segment.sessionID}:${segment.maxSeq ?? ""}`).join("|")
  return lineage.excluded.length === 0 ? ranges : `${ranges}#${lineage.excluded.join(",")}`
}

/** Resolves `sessionID`'s ancestor chain from `session_history_base`, oldest segment first. */
export const resolve = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  const segments: Segment[] = []
  const excluded = new Set<SessionMessage.ID>()
  const seen = new Set<SessionSchema.ID>()
  let current: SessionSchema.ID | undefined = sessionID
  let cap: number | undefined
  while (current !== undefined && !seen.has(current)) {
    seen.add(current)
    segments.push({ sessionID: current, maxSeq: cap })
    const base: typeof SessionHistoryBaseTable.$inferSelect | undefined = yield* db
      .select()
      .from(SessionHistoryBaseTable)
      .where(eq(SessionHistoryBaseTable.session_id, current))
      .get()
      .pipe(Effect.orDie)
    if (!base) break
    for (const id of base.excluded_ids) excluded.add(id)
    cap = cap === undefined ? base.base_seq : Math.min(cap, base.base_seq)
    current = base.base_session_id
  }
  segments.reverse()
  return { sessionID, segments, excluded: [...excluded] } satisfies Info
})

/** Predicate matching rows in one segment of `lineage`, keeping single-`session_id` index access. */
export function segmentWhere(lineage: Info, segment: Segment, cols: Columns = messageColumns): SQL {
  return and(
    eq(cols.sessionID, segment.sessionID),
    segment.maxSeq === undefined ? undefined : lte(cols.seq, segment.maxSeq),
    segment.maxSeq !== undefined && lineage.excluded.length > 0 ? notInArray(cols.id, [...lineage.excluded]) : undefined,
  )!
}

/** Predicate matching every row visible in `lineage`. Reduces to `session_id = ?` for standalone sessions. */
export function where(lineage: Info, cols: Columns = messageColumns): SQL {
  if (lineage.segments.length === 1 && lineage.excluded.length === 0) return eq(cols.sessionID, lineage.sessionID)
  return or(...lineage.segments.map((segment) => segmentWhere(lineage, segment, cols)))!
}

/** Walks `lineage` segments in `order`, stopping as soon as `limit` rows are collected. */
export const scan = Effect.fnUntraced(function* <A>(
  lineage: Info,
  order: "asc" | "desc",
  limit: number | undefined,
  read: (segment: Segment, remaining: number | undefined) => Effect.Effect<ReadonlyArray<A>>,
) {
  if (limit !== undefined && limit <= 0) return [] as A[]
  const ordered = order === "asc" ? lineage.segments : lineage.segments.toReversed()
  const out: A[] = []
  for (const segment of ordered) {
    const remaining = limit === undefined ? undefined : limit - out.length
    const rows = yield* read(segment, remaining)
    for (const row of rows) out.push(row)
    if (limit !== undefined && out.length >= limit) break
  }
  return out
})

export function contains(
  lineage: Info,
  row: { readonly sessionID: SessionSchema.ID; readonly seq: number; readonly id: SessionMessage.ID },
): boolean {
  if (row.sessionID !== lineage.sessionID && lineage.excluded.includes(row.id)) return false
  return lineage.segments.some(
    (segment) => segment.sessionID === row.sessionID && (segment.maxSeq === undefined || row.seq <= segment.maxSeq),
  )
}

/** Returns `messageID`'s sequence if it is visible in `sessionID`'s lineage (one PK lookup for own messages). */
export const findSeq = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  messageID: SessionMessage.ID,
) {
  const row = yield* db
    .select({ sessionID: SessionMessageTable.session_id, seq: SessionMessageTable.seq })
    .from(SessionMessageTable)
    .where(eq(SessionMessageTable.id, messageID))
    .get()
    .pipe(Effect.orDie)
  if (!row) return undefined
  if (row.sessionID === sessionID) return row.seq
  const lineage = yield* resolve(db, sessionID)
  return contains(lineage, { sessionID: row.sessionID, seq: row.seq, id: messageID }) ? row.seq : undefined
})

export const hasMessage = (db: DatabaseService, sessionID: SessionSchema.ID, messageID: SessionMessage.ID) =>
  findSeq(db, sessionID, messageID).pipe(Effect.map((seq) => seq !== undefined))

/**
 * Strips transient `retry` state from inherited assistant rows. A parent's failed-then-retrying step can
 * update `retry` on an already-completed assistant row, which must not leak into referencing forks.
 */
export function stripInherited<T extends SessionMessage.Info | SessionMessage.MediaInfo>(
  message: T,
  ownerID: SessionSchema.ID,
  viewerID: SessionSchema.ID,
): T {
  if (ownerID === viewerID || message.type !== "assistant" || message.retry === undefined) return message
  const { retry: _, ...rest } = message
  return rest as T
}

/**
 * Computes the collapsed physical base for inheriting `lineage` through `throughSeq` (inclusive).
 * Points directly at the newest segment holding a settled row at or below `throughSeq`, skipping empty
 * intermediate forks, and records any still-unsettled rows in that segment at or below the cutoff.
 */
export const baseAt = Effect.fnUntraced(function* (db: DatabaseService, lineage: Info, throughSeq: number) {
  if (throughSeq < 0) return undefined
  const excluded = new Set(lineage.excluded)
  for (let index = lineage.segments.length - 1; index >= 0; index--) {
    const segment = lineage.segments[index]!
    const cap = segment.maxSeq === undefined ? throughSeq : Math.min(segment.maxSeq, throughSeq)
    if (cap < 0) continue
    const latest = yield* db
      .select({ seq: SessionMessageTable.seq })
      .from(SessionMessageTable)
      .where(
        and(
          eq(SessionMessageTable.session_id, segment.sessionID),
          lte(SessionMessageTable.seq, cap),
          settledFilter,
          lineage.excluded.length > 0 ? notInArray(SessionMessageTable.id, [...lineage.excluded]) : undefined,
        ),
      )
      .orderBy(desc(SessionMessageTable.seq))
      .limit(1)
      .get()
      .pipe(Effect.orDie)
    if (!latest) continue
    if (segment.maxSeq === undefined) {
      const inflight = yield* db
        .select({ id: SessionMessageTable.id })
        .from(SessionMessageTable)
        .where(
          and(
            eq(SessionMessageTable.session_id, segment.sessionID),
            lte(SessionMessageTable.seq, latest.seq),
            unsettledFilter,
          ),
        )
        .all()
        .pipe(Effect.orDie)
      for (const row of inflight) excluded.add(row.id)
    }
    return { baseSessionID: segment.sessionID, baseSeq: latest.seq, excluded: [...excluded] }
  }
  return undefined
})

/** Shrinks or removes `sessionID`'s `session_history_base` edge when a revert cuts into inherited history. */
export const truncate = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  maxSeq: number,
) {
  const current = yield* db
    .select()
    .from(SessionHistoryBaseTable)
    .where(eq(SessionHistoryBaseTable.session_id, sessionID))
    .get()
    .pipe(Effect.orDie)
  if (!current || current.base_seq <= maxSeq) return
  if (maxSeq < 0) {
    yield* db
      .delete(SessionHistoryBaseTable)
      .where(eq(SessionHistoryBaseTable.session_id, sessionID))
      .run()
      .pipe(Effect.orDie)
    return
  }
  const lineage = yield* resolve(db, sessionID)
  const ancestors: Info = {
    sessionID: current.base_session_id,
    segments: lineage.segments.slice(0, -1),
    excluded: lineage.excluded,
  }
  const next = yield* baseAt(db, ancestors, maxSeq)
  if (!next) {
    yield* db
      .delete(SessionHistoryBaseTable)
      .where(eq(SessionHistoryBaseTable.session_id, sessionID))
      .run()
      .pipe(Effect.orDie)
    return
  }
  yield* db
    .update(SessionHistoryBaseTable)
    .set({ base_session_id: next.baseSessionID, base_seq: next.baseSeq, excluded_ids: next.excluded })
    .where(eq(SessionHistoryBaseTable.session_id, sessionID))
    .run()
    .pipe(Effect.orDie)
})

/** Returns `rootID` and every session that transitively references it via `session_history_base`. */
export const descendants = Effect.fnUntraced(function* (db: DatabaseService, rootID: SessionSchema.ID) {
  const visited = new Set<SessionSchema.ID>([rootID])
  const queue: SessionSchema.ID[] = [rootID]
  for (let index = 0; index < queue.length; index++) {
    const rows = yield* db
      .select({ sessionID: SessionHistoryBaseTable.session_id })
      .from(SessionHistoryBaseTable)
      .where(eq(SessionHistoryBaseTable.base_session_id, queue[index]!))
      .all()
      .pipe(Effect.orDie)
    for (const row of rows) {
      if (visited.has(row.sessionID)) continue
      visited.add(row.sessionID)
      queue.push(row.sessionID)
    }
  }
  return queue
})
