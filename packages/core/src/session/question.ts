export * as SessionQuestion from "./question.js"

import type { Form } from "@opencode/schema/form"
import type { Location } from "@opencode/schema/location"
import { AbsolutePath } from "@opencode/schema/schema"
import { and, asc, desc, eq, gte, inArray, isNotNull, isNull, or, sql, type SQL } from "drizzle-orm"
import { Clock, Effect } from "effect"
import { Database } from "../database/database.js"
import { LocationServiceMap } from "../location-service-map.js"
import { SessionQuestionTable, SessionTable } from "./sql.js"

type DB = Database.Interface["db"]
type Terminal = Exclude<Form.State, { status: "pending" }>

export const owner = Database.connectionID
const retention = 10 * 60 * 1000
const table = SessionQuestionTable

// A remote form needs a live tool to consume its answer. A permissions error
// is not evidence that a process exited.
export function running(row: { pid: number; owner: string }) {
  if (row.pid === process.pid) return !Database.closed(row.owner)
  try {
    process.kill(row.pid, 0)
    return true
  } catch (error) {
    return !(error instanceof Error && "code" in error && error.code === "ESRCH")
  }
}

// An older server can finish the tool during restart recovery without knowing about
// session_question. Only a terminal projection for this direct call proves it is gone.
const ended = sql<number | null>`case when session_question.time_settled is null then (
  select case when json_extract(p.data, '$.name') = 'question'
    and coalesce(json_extract(p.data, '$.executed'), 0) = 0
    and json_extract(p.data, '$.state.status') in ('completed', 'error') then p.time_updated end
  from session_part p
  where p.session_id = session_question.session_id and p.message_id = session_question.message_id
    and p.call_id = session_question.tool_id and p.type = 'tool'
  order by p.ordinal desc limit 1
) end`

const columns = {
  ended,
  form: table.form,
  state: table.state,
  messageID: table.message_id,
  toolID: table.tool_id,
  created: table.time_created,
  settled: table.time_settled,
  createdBy: table.created_by,
  settledBy: table.settled_by,
  owner: table.owner,
  pid: table.pid,
}

// The owner may have exited without settling its tools. Retire the pending
// form conditionally so we cannot overwrite a concurrent answer.
function reconcile(db: DB) {
  return <T extends { form: Form.Info; pid: number; owner: string; settled: number | null; ended: number | null }>(
    read: Effect.Effect<T[]>,
  ) =>
    Effect.gen(function* () {
      const rows = yield* read
      const stale = rows.filter((row) => row.settled === null && (row.ended !== null || !running(row)))
      const now = yield* Clock.currentTimeMillis
      for (const row of stale)
        yield* db
          .update(table)
          .set({ state: { status: "cancelled" }, time_settled: row.ended ?? now })
          .where(
            and(
              eq(table.id, row.form.id),
              eq(table.owner, row.owner),
              isNull(table.time_settled),
              row.ended === null ? undefined : isNotNull(ended),
            ),
          )
          .run()
          .pipe(Effect.orDie)
      const current = stale.length ? yield* read : rows
      return current.map(({ ended: _, ...row }) => row)
    })
}

function prune(db: DB, now: number, id?: Form.ID) {
  const before = now - retention
  return db
    .delete(table)
    .where(
      and(
        id ? eq(table.id, id) : undefined,
        sql`time_settled <= ${before} and exists (
          select 1 from session_part p join session_v2 s on s.id = p.session_id
          where p.session_id = session_question.session_id and p.message_id = session_question.message_id
            and (s.time_suspended is null or session_question.time_created < s.time_suspended)
            and p.call_id = session_question.tool_id and p.type = 'tool' and p.time_updated <= ${before}
            and json_extract(p.data, '$.state.status') in ('completed', 'error')
        )`,
      ),
    )
    .returning({ id: table.id })
    .all()
    .pipe(Effect.orDie)
}

// Imported sessions can retain a trailing separator or dot segment. Match the
// Location cache's identity before exposing a question or reconciling its state.
function atLocation(db: DB, location: Location.Ref, filter: SQL | undefined) {
  return db
    .select({ question: columns, directory: SessionTable.directory, workspace: SessionTable.workspace_id })
    .from(table)
    .innerJoin(SessionTable, eq(SessionTable.id, table.session_id))
    .where(filter)
    .orderBy(asc(table.time_created), asc(table.id))
    .all()
    .pipe(
      Effect.map((rows) =>
        rows
          .filter((row) =>
            LocationServiceMap.equal(location, {
              directory: AbsolutePath.make(row.directory),
              workspaceID: row.workspace ?? undefined,
            }),
          )
          .map((row) => row.question),
      ),
    )
}

const read = Effect.fnUntraced(function* (db: DB, filter: SQL | undefined, location?: Location.Ref) {
  const query = location ? atLocation(db, location, filter) : db.select(columns).from(table).where(filter).all()
  const rows = yield* query.pipe(Effect.orDie, reconcile(db))
  const row = rows[0]
  if (!row || row.settled === null) return row
  const now = yield* Clock.currentTimeMillis
  if (row.settled <= now - retention && (yield* prune(db, now, row.form.id)).length) return
  return row
})

export type Entry = NonNullable<Effect.Success<ReturnType<typeof read>>>

export function get(db: DB, id: Form.ID, location?: Location.Ref) {
  return read(db, eq(table.id, id), location)
}

export function find(db: DB, sessionID: string, messageID: string, toolID: string) {
  return read(db, and(eq(table.session_id, sessionID), eq(table.message_id, messageID), eq(table.tool_id, toolID)))
}

export function list(db: DB, scope?: string | Form.ID[], location?: Location.Ref) {
  const filter = Array.isArray(scope)
    ? inArray(table.id, scope)
    : scope === undefined
      ? undefined
      : eq(table.session_id, scope)
  const pending = and(isNull(table.time_settled), filter)
  const query = location
    ? atLocation(db, location, pending)
    : db
        .select({ form: table.form, owner: table.owner, pid: table.pid, settled: table.time_settled, ended })
        .from(table)
        .where(pending)
        .orderBy(asc(table.time_created), asc(table.id))
        .all()
  return query.pipe(
    Effect.orDie,
    reconcile(db),
    Effect.map((rows) => rows.map((row) => row.form)),
  )
}

export const create = Effect.fnUntraced(function* (db: DB, form: Form.Info, messageID: string, toolID: string) {
  const now = yield* Clock.currentTimeMillis
  yield* prune(db, now)
  const inserted = yield* db
    .insert(table)
    .values({
      id: form.id,
      session_id: form.sessionID,
      message_id: messageID,
      tool_id: toolID,
      form,
      state: { status: "pending" },
      time_created: now,
      created_by: owner(db),
      owner: owner(db),
      pid: process.pid,
    })
    .onConflictDoNothing()
    .returning({ id: table.id })
    .get()
    .pipe(Effect.orDie)
  return inserted !== undefined
})

export const settle = Effect.fnUntraced(function* (db: DB, id: Form.ID, state: Terminal) {
  const now = yield* Clock.currentTimeMillis
  // Form replies run this inside BEGIN IMMEDIATE. A peer can exit or finish
  // the tool while the requester is waiting to acquire the write lock.
  if ((yield* get(db, id))?.state.status !== "pending") return false
  const updated = yield* db
    .update(table)
    .set({ state, time_settled: now, settled_by: owner(db) })
    .where(and(eq(table.id, id), isNull(table.time_settled), isNull(ended)))
    .returning({ id: table.id })
    .get()
    .pipe(Effect.orDie)
  return updated !== undefined
})

// An answered question still belongs to the waiting execution until its claim is released.
export function active(db: DB, sessionID: string) {
  return db
    .select({ owner: table.owner, pid: table.pid })
    .from(table)
    .innerJoin(SessionTable, eq(SessionTable.id, table.session_id))
    .where(
      and(
        eq(table.session_id, sessionID),
        isNotNull(SessionTable.time_suspended),
        gte(table.time_created, SessionTable.time_suspended),
      ),
    )
    .orderBy(desc(table.time_created), desc(table.id))
    .limit(1)
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => (row && running(row) ? row : undefined)),
    )
}

export const wait = Effect.fnUntraced(function* (db: DB, id: Form.ID): Effect.fn.Return<Terminal | undefined> {
  while (true) {
    const row = yield* get(db, id)
    if (!row) return
    if (row.state.status !== "pending") return row.state
    yield* Effect.sleep("150 millis")
  }
})

export function recent(db: DB, since: number) {
  return db
    .select({
      ...columns,
      directory: SessionTable.directory,
      workspace: SessionTable.workspace_id,
      idle: SessionTable.time_idle,
      busy: SessionTable.time_busy,
      outcome: SessionTable.idle_outcome,
    })
    .from(table)
    .innerJoin(SessionTable, eq(SessionTable.id, table.session_id))
    .where(or(isNull(table.time_settled), gte(table.time_settled, since)))
    .orderBy(asc(table.time_created), asc(table.id))
    .all()
    .pipe(
      Effect.orDie,
      reconcile(db),
      Effect.map((rows) =>
        rows.map(({ directory, workspace, ...row }) => ({
          ...row,
          location: { directory: AbsolutePath.make(directory), workspaceID: workspace ?? undefined },
        })),
      ),
    )
}

export type Recent = Effect.Success<ReturnType<typeof recent>>[number]
