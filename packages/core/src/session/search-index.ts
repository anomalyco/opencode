export * as SessionSearchIndex from "./search-index.js"

import { resultCode } from "#sqlite"
import { eq, sql } from "drizzle-orm"
import { Cause, Clock, Effect, Option, Predicate, Schema } from "effect"
import { isSqlError } from "effect/sql/SqlError"
import { DatabaseBatch } from "../database/batch.js"
import type { Database } from "../database/database.js"
import { KVTable } from "../kv/sql.js"
import { SessionMessage } from "./message.js"

/**
 * A full-text index of session titles and message text. Tiny triggers on the source tables record changed IDs in
 * `session_search_dirty` without touching FTS5, so writes stay fast and isolated from index failures; {@link buildChunk}
 * and {@link drainChunk} extract and batch-write entries in JS. The `compact` layout is a contentless FTS5 table that
 * removes entries by rowid (contentless_delete, SQLite 3.43+). Older SQLite (e.g. macOS 13's) needs the indexed text to
 * remove an entry, so the `text` layout keeps it in `session_search_document`, at about three times the size. Nothing
 * here uses SQLite 3.38+ JSON arrow operators: older SQLite could not even open a schema containing them.
 */

type DatabaseService = Database.Interface["db"]

/** Bump when the columns, tokenizer, triggers or extracted text change, so {@link ensure} rebuilds. */
export const Version = 2

export type Layout = "compact" | "text"

/** Whether each message type's text is indexed. A new type fails typecheck here until it is decided. */
export const MessageTypes = {
  user: true,
  assistant: true,
  compaction: true,
  "agent-switched": false,
  "model-switched": false,
  "location-switched": false,
  synthetic: false,
  system: false,
  skill: false,
  shell: false,
  idle: false,
} satisfies Record<SessionMessage.Type, boolean>

/** Characters indexed per column. Longer text is nearly always a pasted log or file; its start is enough to find it. */
export const MaxText = 64 * 1024
/** Stored bytes a build chunk reads at most, beyond its first message. */
export const MaxChunkBytes = 1024 * 1024
/** Stored bytes a drain chunk reads at most, beyond its first message. */
export const MaxDrainBytes = 256 * 1024
export const ChunkLimit = 50
const PurgeLimit = 500

export const State = Schema.Struct({
  version: Schema.Number,
  layout: Schema.Literals(["compact", "text"]),
  status: Schema.Literals(["building", "done", "failed"]),
  /** Titles go first, ascending ID (newest first); then messages, descending ID (newest first). */
  phase: Schema.Literals(["titles", "messages"]),
  after: Schema.optional(Schema.String),
  /** Sessions and messages visited, of `total` counted when the build started. */
  processed: Schema.Number,
  total: Schema.Number,
  skipped: Schema.Number,
  error: Schema.optional(Schema.String),
})
export type State = typeof State.Type

type Ensured =
  | { readonly status: "newer" }
  | { readonly status: "unsupported"; readonly reason: string }
  | { readonly status: "ready"; readonly state: State }

/**
 * Creates the index and its triggers, or recreates them when the version is older or an object is gone, and starts a
 * build. Legacy triggers and views are detached before probing `session_search` so a failed probe never leaves broken
 * synchronous triggers on chat writes. An index from a newer version is left alone so two versions sharing a database
 * don't keep rebuilding it.
 */
export const ensure = Effect.fn("SessionSearchIndex.ensure")(function* (
  db: DatabaseService,
): Effect.fn.Return<Ensured> {
  const before = yield* readState(db).pipe(Effect.orDie)
  if (before && before.version > Version) return { status: "newer" }
  const objects = yield* db
    .all<{
      name: string
      type: string
      sql: string | null
    }>(
      sql`SELECT name, type, sql FROM sqlite_master WHERE name GLOB 'session_search*' AND type IN ('table', 'view', 'trigger', 'index')`,
    )
    .pipe(Effect.orDie)
  const names = new Set(objects.map((object) => object.name))
  const hasLegacy = objects.some((object) => LegacyObjects.has(object.name))
  const hasStaleHooks =
    before !== undefined &&
    before.version < Version &&
    objects.some((object) => object.type === "trigger" || object.type === "view")
  const detached =
    hasLegacy || hasStaleHooks
      ? yield* immediate(
          db,
          Effect.gen(function* () {
            const state = yield* readState(db)
            if (state && state.version > Version) return "newer" as const
            const hooks = yield* db.all<{ name: string }>(
              sql`SELECT name FROM sqlite_master WHERE name GLOB 'session_search*' AND type IN ('view', 'trigger')`,
            )
            const stale =
              hooks.some((row) => LegacyObjects.has(row.name)) ||
              (state !== undefined && state.version < Version && hooks.length > 0)
            if (!stale) return "kept" as const
            yield* unlink(db)
            if (state && state.version <= Version) yield* db.delete(KVTable).where(eq(KVTable.key, StateKey)).run()
            return "detached" as const
          }),
        )
      : "kept"
  if (detached === "newer") return { status: "newer" }
  const indexObject = objects.find((object) => object.name === "session_search")
  // An external-content text table cannot be queried without session_search_document; skip probing it so reset()
  // rebuilds both, while still probing compact so older SQLite never tries to drop contentless_delete=1.
  const missingContent =
    indexObject?.sql?.includes("content='session_search_document'") === true && !names.has("session_search_document")
  const unsupported = yield* probe(db, indexObject !== undefined && !missingContent)
  if (unsupported) return { status: "unsupported", reason: unsupported }
  // Skip the fast path whenever legacy/stale hooks were observed so racing callers re-read state under IMMEDIATE.
  if (!hasLegacy && !hasStaleHooks && current(before) && expected().every((name) => names.has(name)))
    return { status: "ready", state: before }
  // An index this version built keeps its layout while this SQLite can still create it.
  const kept = current(before) && (yield* creatable(db, before.layout)) === undefined ? before.layout : undefined
  const layout = kept ?? (yield* pick(db))
  if (typeof layout !== "string") return { status: "unsupported", reason: layout.reason }
  return yield* immediate(
    db,
    Effect.gen(function* () {
      // Another server may have rebuilt it meanwhile.
      const state = yield* readState(db)
      if (state && state.version > Version) return { status: "newer" } as const
      const present = new Set(
        (yield* db.all<{ name: string }>(
          sql`SELECT name FROM sqlite_master WHERE name GLOB 'session_search*' AND type IN ('table', 'view', 'trigger', 'index')`,
        )).map((row) => row.name),
      )
      if (current(state) && state.layout === layout && expected().every((name) => present.has(name)))
        return { status: "ready", state } as const
      yield* reset(db, layout)
      const next: State = {
        version: Version,
        layout,
        status: "building",
        phase: "titles",
        processed: 0,
        total: yield* total(db),
        skipped: 0,
      }
      yield* writeState(db, next)
      return { status: "ready", state: next } as const
    }),
  )
})

/**
 * Indexes the next chunk of the build and advances the cursor in the same IMMEDIATE transaction, so concurrent servers
 * share one cursor. Titles are indexed 50 at a time; messages also stop at {@link MaxChunkBytes} of stored rows, the
 * first always fitting. `skip` passes the next row without indexing it, for a row that fails on its own.
 */
export const buildChunk = Effect.fn("SessionSearchIndex.buildChunk")(function* (
  db: DatabaseService,
  options: { readonly limit?: number; readonly skip?: boolean } = {},
) {
  const limit = options.limit ?? ChunkLimit
  return yield* immediate(
    db,
    Effect.gen(function* () {
      const state = yield* readState(db)
      if (!current(state) || state.status !== "building") return { done: true }
      const counted = (visited: number) =>
        options.skip
          ? { processed: state.processed + visited, skipped: state.skipped + visited }
          : { processed: state.processed + visited }
      if (state.phase === "titles") {
        // Session IDs descend over time, so ascending order is newest first.
        const after = state.after === undefined ? sql`1 = 1` : sql`id > ${state.after}`
        const rows = yield* db.all<{ id: string }>(
          sql`SELECT id FROM session_v2 WHERE ${after} ORDER BY id LIMIT ${limit}`,
        )
        const ids = rows.map((row) => row.id)
        const last = ids.at(-1)
        if (ids.length > 0 && !options.skip) {
          const docs = yield* extractTitles(db, ids)
          yield* applyBatch(db, state.layout, ids, docs)
        }
        yield* writeState(db, {
          ...state,
          ...counted(ids.length),
          ...(ids.length < limit ? { phase: "messages", after: undefined } : { after: last }),
        })
        return { done: false }
      }
      // Message IDs ascend over time, so descending order is newest first. `octet_length` reads only the record
      // header but needs SQLite 3.43+, like the compact layout.
      const size = sql.raw(state.layout === "compact" ? "octet_length" : "length")
      const before = state.after === undefined ? sql`1 = 1` : sql`id < ${state.after}`
      const candidates = yield* db.all<{ id: string; indexed: number; bytes: number }>(sql`
        SELECT message.id,
          CASE WHEN message.type IN (${sql.raw(Indexed)}) THEN 1 ELSE 0 END AS indexed,
          CASE WHEN message.type IN (${sql.raw(Indexed)}) THEN ${size}(message.data) + coalesce((
            SELECT sum(${size}(part.data)) FROM session_part AS part WHERE part.message_id = message.id
          ), 0) ELSE 0 END AS bytes
        FROM session_message AS message WHERE ${before}
        ORDER BY message.id DESC LIMIT ${limit}
      `)
      const picked = budget(candidates, MaxChunkBytes)
      const last = picked.at(-1)?.id
      const indexed = picked.filter((row) => row.indexed === 1).map((row) => row.id)
      if (indexed.length > 0 && !options.skip) {
        const docs = yield* extractMessages(db, indexed)
        yield* applyBatch(db, state.layout, indexed, docs)
      }
      const done = last === undefined || (candidates.length < limit && picked.length === candidates.length)
      yield* writeState(db, { ...state, ...counted(picked.length), ...(done ? { status: "done" } : { after: last }) })
      return { done }
    }),
  )
})

/**
 * Applies one bounded batch of queued rows from `session_search_dirty` inside an IMMEDIATE transaction. At most one
 * session purge runs per chunk (capped at 500 documents) to bound write-lock hold time, and messages stop at `maxBytes`
 * (default {@link MaxDrainBytes}) beyond the first. `skip` drops the first queued row for poison-row isolation.
 */
export const drainChunk = Effect.fn("SessionSearchIndex.drainChunk")(function* (
  db: DatabaseService,
  options: { readonly limit?: number; readonly maxBytes?: number; readonly skip?: boolean } = {},
) {
  return yield* drain(db, options, "immediate")
})

const drain = (
  db: DatabaseService,
  options: { readonly limit?: number; readonly maxBytes?: number; readonly skip?: boolean },
  behavior: "immediate" | "deferred",
) => {
  const limit = options.limit ?? ChunkLimit
  const maxBytes = options.maxBytes ?? MaxDrainBytes
  return db
    .transaction(
      () =>
        Effect.gen(function* () {
          const state = yield* readState(db)
          if (!current(state) || state.status === "failed") return { done: true, processed: 0 }
          // Query each kind in priority order so SQLite uses PRIMARY KEY (kind, id) instead of sorting the whole queue.
          const rows: Array<{ kind: "p" | "s" | "m"; id: string }> = []
          for (const kind of ["p", "s", "m"] as const) {
            const remaining = limit - rows.length
            if (remaining <= 0) break
            const found = yield* db.all<{ id: string }>(
              sql`SELECT id FROM session_search_dirty WHERE kind = ${kind} ORDER BY id LIMIT ${remaining}`,
            )
            for (const row of found) rows.push({ kind, id: row.id })
          }
          const first = rows[0]
          if (!first) return { done: true, processed: 0 }
          if (options.skip) {
            yield* db.run(sql`DELETE FROM session_search_dirty WHERE kind = ${first.kind} AND id = ${first.id}`)
            yield* writeState(db, { ...state, skipped: state.skipped + 1 })
            return { done: false, processed: 1 }
          }
          const purges = rows.filter((row) => row.kind === "p").map((row) => row.id)
          const dirtyTitles = rows.filter((row) => row.kind === "s").map((row) => row.id)
          const messageIDs = rows.filter((row) => row.kind === "m").map((row) => row.id)

          const purgeID = purges[0]
          const purge = purgeID === undefined ? undefined : yield* purgeSession(db, state.layout, purgeID)
          const allPurgesDone = purges.length === 0 || (purges.length === 1 && purge !== undefined && purge.done)

          const titleIDs =
            purgeID !== undefined && purge?.reindexTitle && !dirtyTitles.includes(purgeID)
              ? [...dirtyTitles, purgeID]
              : dirtyTitles
          const pickedMessageIDs = yield* pickMessages(db, state.layout, messageIDs, maxBytes)

          const titleDocs = titleIDs.length > 0 ? yield* extractTitles(db, titleIDs) : []
          const messageDocs = pickedMessageIDs.length > 0 ? yield* extractMessages(db, pickedMessageIDs) : []
          const removeIDs = [...titleIDs, ...pickedMessageIDs]
          if (removeIDs.length > 0) yield* applyBatch(db, state.layout, removeIDs, [...titleDocs, ...messageDocs])

          for (const batch of DatabaseBatch.batches(dirtyTitles, 1, 1)) {
            yield* db.run(sql`DELETE FROM session_search_dirty WHERE kind = ${"s"} AND id IN (${inList(batch)})`)
          }
          for (const batch of DatabaseBatch.batches(pickedMessageIDs, 1, 1)) {
            yield* db.run(sql`DELETE FROM session_search_dirty WHERE kind = ${"m"} AND id IN (${inList(batch)})`)
          }

          return {
            done: rows.length < limit && allPurgesDone && pickedMessageIDs.length === messageIDs.length,
            processed: (purge?.done ? 1 : 0) + dirtyTitles.length + pickedMessageIDs.length,
          }
        }),
      { behavior },
    )
    .pipe(Effect.orDie)
}

/**
 * Drains `session_search_dirty` up to `budgetMs` before a search, skipping any write lock when the queue is empty.
 * Uses a deferred transaction: because `drain` reads before writing, SQLite fails the write-lock upgrade with
 * `SQLITE_BUSY` at once instead of waiting out the shared connection's `busy_timeout` (and without mutating it for
 * concurrent fibers). Any non-interrupt SQLite error returns `{ done: false }` so callers can still read existing
 * results as partial (or surface a missing/broken index on the query itself).
 */
export const flush = Effect.fn("SessionSearchIndex.flush")(function* (
  db: DatabaseService,
  budgetMs = 150,
): Effect.fn.Return<{ readonly done: boolean }> {
  return yield* Effect.gen(function* () {
    const pending = yield* db
      .get<{ ok: number }>(sql`SELECT 1 AS ok FROM session_search_dirty LIMIT 1`)
      .pipe(Effect.orDie)
    if (!pending) return { done: true }
    if (budgetMs <= 0) return { done: false }
    const started = yield* Clock.currentTimeMillis
    while (true) {
      const result = yield* drain(db, {}, "deferred")
      if (result.done) return { done: true }
      if ((yield* Clock.currentTimeMillis) - started >= budgetMs) return { done: false }
    }
  }).pipe(
    Effect.catchCauseIf(
      (cause) => !Cause.hasInterrupts(cause) && sqlError(Cause.squash(cause)) !== undefined,
      () => Effect.succeed({ done: false }),
    ),
  )
})

/**
 * Marks the index failed for this version and clears queued dirty rows (triggers stop enqueueing while failed), so it
 * is not retried until the version changes or {@link retry}.
 */
export const fail = (db: DatabaseService, error: string) =>
  immediate(
    db,
    Effect.gen(function* () {
      const state = yield* readState(db)
      if (!current(state) || state.status === "failed") return
      yield* writeState(db, { ...state, status: "failed", error })
      yield* db.run("DELETE FROM session_search_dirty")
    }),
  )

/** Resets and restarts a failed index from scratch, since triggers pause enqueueing while failed. */
export const retry = (db: DatabaseService) =>
  immediate(
    db,
    Effect.gen(function* () {
      const state = yield* readState(db)
      if (!current(state) || state.status !== "failed") return
      yield* reset(db, state.layout)
      yield* writeState(db, {
        version: Version,
        layout: state.layout,
        status: "building",
        phase: "titles",
        processed: 0,
        total: yield* total(db),
        skipped: 0,
      })
    }),
  )

export const state = (db: DatabaseService) => readState(db).pipe(Effect.orDie)

/** A state this version wrote and can read. */
export const current = (state: { readonly version: number } | undefined): state is State =>
  state?.version === Version && "status" in state

/**
 * SQLITE_BUSY or SQLITE_LOCKED: another connection held the write lock past busy_timeout. Worth waiting out, unlike a
 * failing row.
 */
export const isBusy = (cause: Cause.Cause<unknown>) => {
  const code = primaryCode(sqlError(Cause.squash(cause))?.reason.cause)
  return code === 5 || code === 6
}

/** SQLITE_READONLY or SQLITE_FULL: storage cannot accept writes right now, so keep queued rows for a later drain. */
export const isTransientStorage = (cause: Cause.Cause<unknown>) => {
  const code = primaryCode(sqlError(Cause.squash(cause))?.reason.cause)
  return code === 8 || code === 13
}

const Columns = "title, summary, user_text, assistant_text"
const Tokenizer = "tokenize='porter unicode61 remove_diacritics 2'"
const MaxTextSql = sql.raw(String(MaxText))
const Indexed = Object.entries(MessageTypes)
  .filter((entry) => entry[1])
  .map((entry) => `'${entry[0]}'`)
  .join(", ")

/**
 * Letters the tokenizer's remove_diacritics leaves alone because they aren't a base letter plus a mark, as in Lucene's
 * ASCII folding: "hóa đơn" is indexed as "hoa don". A search has to fold its words the same way.
 */
const Folds = [
  ["đ", "d"],
  ["Đ", "D"],
  ["ð", "d"],
  ["Ð", "D"],
  ["ł", "l"],
  ["Ł", "L"],
  ["ø", "o"],
  ["Ø", "O"],
  ["ħ", "h"],
  ["Ħ", "H"],
  ["ı", "i"],
  ["ŋ", "n"],
  ["Ŋ", "N"],
  ["ß", "ss"],
  ["æ", "ae"],
  ["Æ", "AE"],
  ["œ", "oe"],
  ["Œ", "OE"],
  ["þ", "th"],
  ["Þ", "TH"],
]

/** Applies the same extra-letter ASCII folds indexed into `session_search`. */
export const foldText = (value: string) => Folds.reduce((text, [from, to]) => text.replaceAll(from, to), value)

// OR and CASE short-circuit, so json_extract never sees invalid JSON.
const finished = (row: string) =>
  `(${row}.type <> 'assistant' OR NOT json_valid(${row}.data) OR json_extract(${row}.data, '$.time.completed') IS NOT NULL)`
const parentFinished = (row: string) =>
  `EXISTS (SELECT 1 FROM session_message AS m WHERE m.id = ${row}.message_id AND m.type = 'assistant' AND json_valid(m.data) AND json_extract(m.data, '$.time.completed') IS NOT NULL)`
const active =
  "EXISTS (SELECT 1 FROM kv WHERE key = 'session.search' AND json_valid(value) AND json_extract(value, '$.status') IN ('building', 'done'))"
// ON CONFLICT DO NOTHING (not INSERT OR IGNORE) so an outer ON CONFLICT DO UPDATE or OR ABORT cannot override it.
const mark = (kind: "p" | "s" | "m", id: string) =>
  `INSERT INTO session_search_dirty (kind, id) VALUES ('${kind}', ${id}) ON CONFLICT DO NOTHING;`

/**
 * Distinct from the v1 trigger names so the v1 cleanup migration leaves them alone. A streaming assistant is not
 * queued until it finishes, so it keeps its last finished text meanwhile.
 */
const DirtyTriggers = {
  session_search_dirty_message_insert: `AFTER INSERT ON session_message WHEN NEW.type IN (${Indexed}) AND ${finished("NEW")} AND ${active} BEGIN ${mark("m", "NEW.id")} END`,
  session_search_dirty_message_update: `AFTER UPDATE OF type, data, time_created ON session_message WHEN ((NEW.type IN (${Indexed}) AND ${finished("NEW")}) OR (OLD.type IN (${Indexed}) AND NEW.type NOT IN (${Indexed}))) AND ${active} BEGIN ${mark("m", "NEW.id")} END`,
  // Skip per-message enqueue during a session_v2 ON DELETE CASCADE; the session trigger queues one 'p' purge instead.
  session_search_dirty_message_delete: `AFTER DELETE ON session_message WHEN OLD.type IN (${Indexed}) AND EXISTS (SELECT 1 FROM session_v2 AS s WHERE s.id = OLD.session_id) AND ${active} BEGIN ${mark("m", "OLD.id")} END`,
  session_search_dirty_part_insert: `AFTER INSERT ON session_part WHEN NEW.type = 'text' AND ${parentFinished("NEW")} AND ${active} BEGIN ${mark("m", "NEW.message_id")} END`,
  session_search_dirty_part_update: `AFTER UPDATE OF type, data, ordinal ON session_part WHEN (NEW.type = 'text' OR OLD.type = 'text') AND ${parentFinished("NEW")} AND ${active} BEGIN ${mark("m", "NEW.message_id")} END`,
  // In a cascade from session_message or session_v2, the parent row is already gone, so this is skipped.
  session_search_dirty_part_delete: `AFTER DELETE ON session_part WHEN OLD.type = 'text' AND EXISTS (SELECT 1 FROM session_v2 AS s WHERE s.id = OLD.session_id) AND ${parentFinished("OLD")} AND ${active} BEGIN ${mark("m", "OLD.message_id")} END`,
  session_search_dirty_session_insert: `AFTER INSERT ON session_v2 WHEN trim(coalesce(NEW.title, '')) <> '' AND ${active} BEGIN ${mark("s", "NEW.id")} END`,
  session_search_dirty_session_update: `AFTER UPDATE OF title, time_created ON session_v2 WHEN (NEW.title IS NOT OLD.title OR NEW.time_created IS NOT OLD.time_created) AND ${active} BEGIN ${mark("s", "NEW.id")} END`,
  session_search_dirty_session_delete: `AFTER DELETE ON session_v2 WHEN ${active} BEGIN ${mark("p", "OLD.id")} END`,
}

const LegacyObjects = new Set([
  "session_search_message_insert",
  "session_search_message_update",
  "session_search_message_delete",
  "session_search_part_insert",
  "session_search_part_update",
  "session_search_part_delete",
  "session_search_session_insert",
  "session_search_session_update",
  "session_search_session_delete",
  "session_search_document_insert",
  "session_search_document_delete",
  "session_search_source",
])

const fts = (name: string, layout: Layout) =>
  layout === "compact"
    ? `CREATE VIRTUAL TABLE ${name} USING fts5(${Columns}, content='', contentless_delete=1, ${Tokenizer})`
    : `CREATE VIRTUAL TABLE ${name} USING fts5(${Columns}, content='session_search_document', content_rowid='id', ${Tokenizer})`

const DirtyTable =
  "CREATE TABLE session_search_dirty (kind TEXT NOT NULL CHECK (kind IN ('p', 's', 'm')), id TEXT NOT NULL, PRIMARY KEY (kind, id)) WITHOUT ROWID"
const DocumentSessionIndex = "session_search_document_session_idx"
const DocumentSessionIndexSql = `CREATE INDEX ${DocumentSessionIndex} ON session_search_document (session_id)`

const Layouts = {
  compact:
    "CREATE TABLE session_search_document (id INTEGER PRIMARY KEY, source_id TEXT NOT NULL UNIQUE, session_id TEXT NOT NULL, time_created INTEGER NOT NULL)",
  text: `CREATE TABLE session_search_document (id INTEGER PRIMARY KEY, source_id TEXT NOT NULL UNIQUE, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, ${Columns})`,
} satisfies Record<Layout, string>

const Tables = ["session_search", "session_search_document", "session_search_dirty"]
const expected = () => [...Tables, DocumentSessionIndex, ...Object.keys(DirtyTriggers)]

type Doc = {
  readonly source_id: string
  readonly session_id: string
  readonly time_created: number
  readonly title: string | null
  readonly summary: string | null
  readonly user_text: string | null
  readonly assistant_text: string | null
}

type TextRow = {
  readonly id: number
  readonly title: string | null
  readonly summary: string | null
  readonly user_text: string | null
  readonly assistant_text: string | null
}

const inList = (values: ReadonlyArray<string | number>) =>
  sql.join(
    values.map((value) => sql`${value}`),
    sql`, `,
  )

const extractTitles = Effect.fnUntraced(function* (db: DatabaseService, ids: ReadonlyArray<string>) {
  const docs: Doc[] = []
  for (const batch of DatabaseBatch.batches(ids, 1)) {
    const rows = yield* db.all<{ id: string; time_created: number; title: string | null }>(sql`
      SELECT id, time_created, substr(title, 1, ${MaxTextSql}) AS title
      FROM session_v2 WHERE id IN (${inList(batch)})
    `)
    for (const row of rows) {
      if (typeof row.title !== "string" || row.title.trim() === "") continue
      docs.push({
        source_id: row.id,
        session_id: row.id,
        time_created: row.time_created,
        title: foldText(row.title),
        summary: null,
        user_text: null,
        assistant_text: null,
      })
    }
  }
  return docs
})

/**
 * Extracts indexable text with raw SQL (bypassing Drizzle JSON decoding): user text, a finished assistant's text (part
 * rows, then inline content), and a completed compaction's summary. Non-object JSON rows are skipped.
 */
const extractMessages = Effect.fnUntraced(function* (db: DatabaseService, ids: ReadonlyArray<string>) {
  const rows: Array<{
    id: string
    session_id: string
    type: string
    time_created: number
    user_text: string | null
    summary: string | null
    completed: number
    has_inline: number
  }> = []
  for (const batch of DatabaseBatch.batches(ids, 1)) {
    rows.push(
      ...(yield* db.all<(typeof rows)[number]>(sql`
        SELECT id, session_id, type, time_created,
          CASE WHEN type = 'user' AND json_type(data, '$.text') = 'text'
            THEN substr(json_extract(data, '$.text'), 1, ${MaxTextSql}) END AS user_text,
          CASE WHEN type = 'compaction' AND json_extract(data, '$.status') = 'completed'
            AND json_type(data, '$.summary') = 'text'
            THEN substr(json_extract(data, '$.summary'), 1, ${MaxTextSql}) END AS summary,
          CASE WHEN type = 'assistant' AND json_extract(data, '$.time.completed') IS NOT NULL THEN 1 ELSE 0 END AS completed,
          CASE WHEN type = 'assistant' AND json_extract(data, '$.time.completed') IS NOT NULL
            AND json_type(data, '$.content') = 'array' AND json_array_length(data, '$.content') > 0 THEN 1 ELSE 0 END AS has_inline
        FROM session_message
        WHERE id IN (${inList(batch)}) AND type IN (${sql.raw(Indexed)}) AND json_valid(data) AND json_type(data) = 'object'
      `)),
    )
  }

  const completed = rows.filter((row) => row.completed === 1).map((row) => row.id)
  const inline = rows.filter((row) => row.has_inline === 1).map((row) => row.id)
  const parts = new Map<string, string[]>()
  const append = (messageID: string, value: string | null) => {
    if (typeof value !== "string" || value.trim() === "") return
    const list = parts.get(messageID)
    if (list) {
      list.push(value)
      return
    }
    parts.set(messageID, [value])
  }

  for (const batch of DatabaseBatch.batches(completed, 1)) {
    const found = yield* db.all<{ message_id: string; text: string | null }>(sql`
      SELECT message_id, substr(json_extract(data, '$.text'), 1, ${MaxTextSql}) AS text
      FROM session_part
      WHERE message_id IN (${inList(batch)}) AND type = 'text' AND json_valid(data) AND json_type(data, '$.text') = 'text'
      ORDER BY message_id, ordinal
    `)
    for (const row of found) append(row.message_id, row.text)
  }

  for (const batch of DatabaseBatch.batches(inline, 1)) {
    const found = yield* db.all<{ message_id: string; text: string | null }>(sql`
      SELECT m.id AS message_id, substr(json_extract(m.data, c.fullkey || '.text'), 1, ${MaxTextSql}) AS text
      FROM session_message AS m, json_each(m.data, '$.content') AS c
      WHERE m.id IN (${inList(batch)})
        AND json_extract(m.data, c.fullkey || '.type') = 'text'
        AND json_type(m.data, c.fullkey || '.text') = 'text'
      ORDER BY m.id, c.key
    `)
    for (const row of found) append(row.message_id, row.text)
  }

  const docs: Doc[] = []
  for (const row of rows) {
    const userText = typeof row.user_text === "string" && row.user_text.trim() !== "" ? foldText(row.user_text) : null
    const summary = typeof row.summary === "string" && row.summary.trim() !== "" ? foldText(row.summary) : null
    const chunks = row.completed === 1 ? parts.get(row.id) : undefined
    const assistantText = chunks && chunks.length > 0 ? foldText(truncate(chunks.join("\n\n"))) : null
    if (userText === null && summary === null && assistantText === null) continue
    docs.push({
      source_id: row.id,
      session_id: row.session_id,
      time_created: row.time_created,
      title: null,
      summary,
      user_text: userText,
      assistant_text: assistantText,
    })
  }
  return docs
})

/** Truncates to {@link MaxText} Unicode code points without splitting surrogate pairs. */
const truncate = (value: string) => {
  if (value.length <= MaxText) return value
  let offset = 0
  let count = 0
  while (offset < value.length && count < MaxText) {
    const code = value.codePointAt(offset)
    offset += code !== undefined && code > 0xffff ? 2 : 1
    count++
  }
  return value.slice(0, offset)
}

const pickMessages = Effect.fnUntraced(function* (
  db: DatabaseService,
  layout: Layout,
  ids: ReadonlyArray<string>,
  maxBytes: number,
) {
  if (ids.length === 0) return []
  const size = sql.raw(layout === "compact" ? "octet_length" : "length")
  const sizes = new Map<string, number>()
  for (const batch of DatabaseBatch.batches(ids, 1)) {
    const rows = yield* db.all<{ id: string; bytes: number }>(sql`
      SELECT message.id,
        CASE WHEN message.type IN (${sql.raw(Indexed)}) THEN ${size}(message.data) + coalesce((
          SELECT sum(${size}(part.data)) FROM session_part AS part WHERE part.message_id = message.id
        ), 0) ELSE 0 END AS bytes
      FROM session_message AS message WHERE message.id IN (${inList(batch)})
    `)
    for (const row of rows) sizes.set(row.id, row.bytes)
  }
  // Missing (deleted) messages have 0 bytes and stay included so their index entries are removed.
  return budget(
    ids.map((id) => ({ id, bytes: sizes.get(id) ?? 0 })),
    maxBytes,
  ).map((row) => row.id)
})

const purgeSession = Effect.fnUntraced(function* (db: DatabaseService, layout: Layout, sessionID: string) {
  const exists =
    (yield* db.get<{ ok: number }>(sql`SELECT 1 AS ok FROM session_v2 WHERE id = ${sessionID}`)) !== undefined
  // If the session ID was deleted and recreated, remove only orphaned message entries so new messages survive.
  const filter = exists
    ? sql`session_id = ${sessionID} AND source_id <> ${sessionID} AND NOT EXISTS (
        SELECT 1 FROM session_message AS m
        WHERE m.id = session_search_document.source_id
          AND m.session_id = ${sessionID}
          AND m.type IN (${sql.raw(Indexed)})
          AND ${sql.raw(finished("m"))}
      )`
    : sql`session_id = ${sessionID}`
  const limit = sql.raw(String(PurgeLimit))
  const removed = yield* layout === "compact"
    ? Effect.gen(function* () {
        const stale = yield* db.all<{ id: number }>(
          sql`SELECT id FROM session_search_document WHERE ${filter} LIMIT ${limit}`,
        )
        const ids = stale.map((row) => row.id)
        for (const batch of DatabaseBatch.batches(ids, 1)) {
          const list = inList(batch)
          yield* db.run(sql`DELETE FROM session_search WHERE rowid IN (${list})`)
          yield* db.run(sql`DELETE FROM session_search_document WHERE id IN (${list})`)
        }
        return stale.length
      })
    : Effect.gen(function* () {
        const stale = yield* db.all<TextRow>(
          sql`SELECT id, title, summary, user_text, assistant_text FROM session_search_document WHERE ${filter} LIMIT ${limit}`,
        )
        yield* deleteTextEntries(db, stale)
        for (const batch of DatabaseBatch.batches(
          stale.map((row) => row.id),
          1,
        )) {
          yield* db.run(sql`DELETE FROM session_search_document WHERE id IN (${inList(batch)})`)
        }
        return stale.length
      })
  const done = removed < PurgeLimit
  if (done) yield* db.run(sql`DELETE FROM session_search_dirty WHERE kind = 'p' AND id = ${sessionID}`)
  return { done, reindexTitle: done && exists }
})

/**
 * Replaces `removeIDs` with `docs`. All `session_search_document` writes (with `RETURNING`) finish before any
 * `session_search` insert runs, and FTS5 inserts execute single-row back-to-back: interleaving `RETURNING` or
 * multi-row inserts triggers FTS5 `xSavepoint` flushes of one segment per row.
 */
const applyBatch = Effect.fnUntraced(function* (
  db: DatabaseService,
  layout: Layout,
  removeIDs: ReadonlyArray<string>,
  docs: ReadonlyArray<Doc>,
) {
  const removed: TextRow[] = []
  if (layout === "compact") {
    for (const batch of DatabaseBatch.batches(removeIDs, 1)) {
      const ids = inList(batch)
      yield* db.run(
        sql`DELETE FROM session_search WHERE rowid IN (SELECT id FROM session_search_document WHERE source_id IN (${ids}))`,
      )
      yield* db.run(sql`DELETE FROM session_search_document WHERE source_id IN (${ids})`)
    }
  }
  if (layout === "text") {
    for (const batch of DatabaseBatch.batches(removeIDs, 1)) {
      removed.push(
        ...(yield* db.all<TextRow>(
          sql`DELETE FROM session_search_document WHERE source_id IN (${inList(batch)}) RETURNING id, title, summary, user_text, assistant_text`,
        )),
      )
    }
  }

  const rowids = new Map<string, number>()
  if (docs.length > 0 && layout === "compact") {
    for (const batch of DatabaseBatch.batches(docs, 3)) {
      const values = sql.join(
        batch.map((doc) => sql`(${doc.source_id}, ${doc.session_id}, ${doc.time_created})`),
        sql`, `,
      )
      const inserted = yield* db.all<{ id: number; source_id: string }>(
        sql`INSERT INTO session_search_document (source_id, session_id, time_created) VALUES ${values} RETURNING id, source_id`,
      )
      for (const row of inserted) rowids.set(row.source_id, row.id)
    }
  }
  if (docs.length > 0 && layout === "text") {
    for (const batch of DatabaseBatch.batches(docs, 7)) {
      const values = sql.join(
        batch.map(
          (doc) =>
            sql`(${doc.source_id}, ${doc.session_id}, ${doc.time_created}, ${doc.title}, ${doc.summary}, ${doc.user_text}, ${doc.assistant_text})`,
        ),
        sql`, `,
      )
      const inserted = yield* db.all<{ id: number; source_id: string }>(
        sql`INSERT INTO session_search_document (source_id, session_id, time_created, ${sql.raw(Columns)}) VALUES ${values} RETURNING id, source_id`,
      )
      for (const row of inserted) rowids.set(row.source_id, row.id)
    }
  }

  // Run text-layout FTS5 deletes right before inserts (after all RETURNING writes) so mixed batches flush one segment.
  if (removed.length > 0) yield* deleteTextEntries(db, removed)
  for (const doc of docs) {
    const rowid = rowids.get(doc.source_id)
    if (rowid === undefined) continue
    yield* db.run(
      sql`INSERT INTO session_search (rowid, ${sql.raw(Columns)}) VALUES (${rowid}, ${doc.title}, ${doc.summary}, ${doc.user_text}, ${doc.assistant_text})`,
    )
  }
})

// External content: removing an entry requires the exact text it was indexed with.
const deleteTextEntries = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<TextRow>) {
  for (const row of rows) {
    yield* db.run(
      sql`INSERT INTO session_search (session_search, rowid, ${sql.raw(Columns)}) VALUES ('delete', ${row.id}, ${row.title}, ${row.summary}, ${row.user_text}, ${row.assistant_text})`,
    )
  }
})

const reset = Effect.fnUntraced(function* (db: DatabaseService, layout: Layout) {
  yield* unlink(db)
  for (const name of Tables) yield* db.run(`DROP TABLE IF EXISTS ${name}`)
  yield* db.run(Layouts[layout])
  yield* db.run(DocumentSessionIndexSql)
  yield* db.run(DirtyTable)
  yield* db.run(fts("session_search", layout))
  yield* link(db)
})

/** Drops every search trigger and the legacy source view without touching `session_search`. */
const unlink = Effect.fnUntraced(function* (db: DatabaseService) {
  const triggers = yield* db.all<{ name: string }>(
    sql`SELECT name FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'session_search*'`,
  )
  for (const row of triggers) yield* db.run(`DROP TRIGGER IF EXISTS "${row.name.replaceAll('"', '""')}"`)
  yield* db.run("DROP VIEW IF EXISTS session_search_source")
})

const link = Effect.fnUntraced(function* (db: DatabaseService) {
  for (const [name, body] of Object.entries(DirtyTriggers)) yield* db.run(`CREATE TRIGGER ${name} ${body}`)
})

const total = (db: DatabaseService) =>
  db
    .get<{
      count: number
    }>(sql`SELECT (SELECT count(*) FROM session_v2) + (SELECT count(*) FROM session_message) AS count`)
    .pipe(Effect.map((row) => row?.count ?? 0))

/**
 * Batches read, then write. A deferred transaction that has read gets SQLITE_BUSY at once when it needs the write lock
 * while another connection writes, skipping busy_timeout; IMMEDIATE takes the lock up front and waits instead.
 */
const immediate = <A, E>(db: DatabaseService, effect: Effect.Effect<A, E>) =>
  db.transaction(() => effect, { behavior: "immediate" }).pipe(Effect.orDie)

/** The triggers and extractor use JSON functions, and the index must open. Returns why not, if not. */
const probe = Effect.fnUntraced(function* (db: DatabaseService, index: boolean) {
  const json = yield* db
    .all(
      sql.raw(
        `SELECT json_extract('{"a":[1]}', '$.a'), json_valid('{}'), json_type('{}'), json_array_length('[1]'), (SELECT count(*) FROM json_each('[1]'))`,
      ),
    )
    .pipe(capability)
  if (json) return json.reason
  if (!index) return undefined
  return (yield* db.all(sql.raw("SELECT rowid FROM session_search WHERE rowid = 0")).pipe(capability))?.reason
})

const pick = Effect.fnUntraced(function* (db: DatabaseService) {
  if (!(yield* creatable(db, "compact"))) return "compact" as const
  return (yield* creatable(db, "text")) ?? ("text" as const)
})

/** Undefined when this SQLite can create the layout's FTS table. */
const creatable = (db: DatabaseService, layout: Layout) =>
  db
    .transaction(
      () =>
        Effect.gen(function* () {
          yield* db.run(fts("session_search_probe", layout))
          yield* db.run("DROP TABLE session_search_probe")
        }),
      { behavior: "immediate" },
    )
    .pipe(capability)

/** True when an error is a generic `SQLITE_ERROR` (code 1: syntax error, unknown function/option/table). */
export const isQueryError = (error: unknown) => {
  const native = sqlError(error)?.reason
  return native?._tag === "UnknownError" && primaryCode(native.cause) === 1
}

/**
 * Only a generic SQLITE_ERROR (unknown module, option or function) means unsupported; locks, read-only files and
 * corruption are defects.
 */
const capability = <A, E>(effect: Effect.Effect<A, E>) =>
  effect.pipe(
    Effect.as(undefined),
    Effect.catch((error) => {
      if (!isQueryError(error)) return Effect.die(error)
      return Effect.succeed({ reason: String(sqlError(error)?.reason.cause) })
    }),
  )

// drizzle wraps the SqlError in a Cause.
const sqlError = (error: unknown) => {
  if (isSqlError(error)) return error
  if (!Predicate.hasProperty(error, "cause") || !Cause.isCause(error.cause)) return
  const failure = Cause.squash(error.cause)
  return isSqlError(failure) ? failure : undefined
}

const primaryCode = (cause: unknown) => {
  const code = resultCode(cause)
  return code === undefined ? undefined : code & 0xff
}

const StateKey = "session.search"
const decodeState = Schema.decodeUnknownOption(State)
const decodeVersion = Schema.decodeUnknownOption(Schema.Struct({ version: Schema.Number }))

/** A state this version can't decode still reports its version, so a newer index is recognized. */
const readState = (db: DatabaseService) =>
  db
    .select({ value: KVTable.value })
    .from(KVTable)
    .where(eq(KVTable.key, StateKey))
    .get()
    .pipe(
      Effect.map((row) => {
        if (!row) return undefined
        return Option.getOrUndefined(decodeState(row.value)) ?? Option.getOrUndefined(decodeVersion(row.value))
      }),
    )

const writeState = (db: DatabaseService, state: State) => {
  const value = Schema.encodeSync(State)(state)
  return db
    .insert(KVTable)
    .values({ key: StateKey, value })
    .onConflictDoUpdate({ target: KVTable.key, set: { value, time_updated: Date.now() } })
    .run()
}

/** The first message always fits, so a larger one still progresses. */
const budget = <T extends { readonly bytes: number }>(rows: ReadonlyArray<T>, maxBytes: number) => {
  const picked: T[] = []
  let bytes = 0
  for (const row of rows) {
    if (picked.length > 0 && bytes + row.bytes > maxBytes) break
    picked.push(row)
    bytes += row.bytes
  }
  return picked
}
