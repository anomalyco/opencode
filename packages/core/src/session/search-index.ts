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
const FlushPurgeLimit = 50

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

export type BuildTarget = { readonly phase: State["phase"]; readonly after: string | undefined; readonly id: string }
export type DirtyTarget = { readonly kind: "p" | "s" | "m"; readonly id: string }

type Ensured =
  | { readonly status: "newer" }
  | { readonly status: "unsupported"; readonly reason: string }
  | { readonly status: "ready"; readonly state: State }

/**
 * Creates the index and its triggers, or recreates them when the version is older or an object is gone, and starts a
 * build. An index from a newer version is left alone so two versions sharing a database don't keep rebuilding it.
 */
export const ensure = Effect.fn("SessionSearchIndex.ensure")(function* (
  db: DatabaseService,
): Effect.fn.Return<Ensured> {
  const before = yield* readState(db).pipe(Effect.orDie)
  if (before && before.version > Version) return { status: "newer" }
  const objects = yield* db
    .all<{
      name: string
      sql: string | null
    }>(
      sql`SELECT name, sql FROM sqlite_master WHERE name GLOB 'session_search*' AND type IN ('table', 'view', 'trigger', 'index')`,
    )
    .pipe(Effect.orDie)
  const names = new Set(objects.map((object) => object.name))
  const indexObject = objects.find((object) => object.name === "session_search")
  // An external-content text table cannot be queried without session_search_document; skip probing it so reset()
  // rebuilds both, while still probing compact so older SQLite never tries to drop contentless_delete=1.
  const missingContent =
    indexObject?.sql?.includes("content='session_search_document'") === true && !names.has("session_search_document")
  const unsupported = yield* probe(db, indexObject !== undefined && !missingContent)
  if (unsupported) return { status: "unsupported", reason: unsupported }
  if (current(before) && expected().every((name) => names.has(name))) return { status: "ready", state: before }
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
      return { status: "ready", state: yield* reset(db, layout) } as const
    }),
  )
})

/**
 * Indexes the next chunk of the build and advances the cursor in the same IMMEDIATE transaction, so concurrent servers
 * share one cursor. Titles are indexed 50 at a time; messages also stop at {@link MaxChunkBytes} of stored rows, the
 * first always fitting. `skip` advances past the exact target row only if the cursor and next row still match.
 */
export const buildChunk = Effect.fn("SessionSearchIndex.buildChunk")(function* (
  db: DatabaseService,
  options: {
    readonly limit?: number
    readonly skip?: BuildTarget
    readonly onTarget?: (target: BuildTarget) => void
  } = {},
): Effect.fn.Return<{ readonly done: boolean; readonly skipped?: boolean }> {
  const limit = options.limit ?? ChunkLimit
  return yield* immediate(
    db,
    Effect.gen(function* () {
      const state = yield* readState(db)
      if (!current(state) || state.status !== "building") return { done: true }
      const skip = options.skip
      if (skip) {
        if (state.phase !== skip.phase || state.after !== skip.after) return { done: false, skipped: false }
        const next =
          state.phase === "titles"
            ? yield* db.get<{ id: string }>(
                sql`SELECT id FROM session_v2 WHERE ${state.after === undefined ? sql`1 = 1` : sql`id > ${state.after}`} ORDER BY id LIMIT 1`,
              )
            : yield* db.get<{ id: string }>(
                sql`SELECT id FROM session_message WHERE ${state.after === undefined ? sql`1 = 1` : sql`id < ${state.after}`} ORDER BY id DESC LIMIT 1`,
              )
        if (next?.id !== skip.id) return { done: false, skipped: false }
        yield* writeState(db, {
          ...state,
          after: skip.id,
          processed: state.processed + 1,
          skipped: state.skipped + 1,
        })
        return { done: false, skipped: true }
      }
      if (state.phase === "titles") {
        // Session IDs descend over time, so ascending order is newest first.
        const after = state.after === undefined ? sql`1 = 1` : sql`id > ${state.after}`
        const rows = yield* db.all<{ id: string }>(
          sql`SELECT id FROM session_v2 WHERE ${after} ORDER BY id LIMIT ${limit}`,
        )
        const ids = rows.map((row) => row.id)
        const first = ids[0]
        if (limit === 1 && first !== undefined)
          options.onTarget?.({ phase: state.phase, after: state.after, id: first })
        if (ids.length > 0) {
          const docs = yield* extractTitles(db, ids)
          yield* applyBatch(db, state.layout, ids, docs)
        }
        yield* writeState(db, {
          ...state,
          processed: state.processed + ids.length,
          ...(ids.length < limit ? { phase: "messages", after: undefined } : { after: ids.at(-1) }),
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
            SELECT sum(${size}(part.data)) FROM session_part AS part WHERE part.message_id = message.id AND part.type = 'text'
          ), 0) ELSE 0 END AS bytes
        FROM session_message AS message WHERE ${before}
        ORDER BY message.id DESC LIMIT ${limit}
      `)
      const picked = budget(candidates, MaxChunkBytes)
      const first = picked[0]?.id
      if (limit === 1 && first !== undefined) options.onTarget?.({ phase: state.phase, after: state.after, id: first })
      const last = picked.at(-1)?.id
      const indexed = picked.filter((row) => row.indexed === 1).map((row) => row.id)
      if (indexed.length > 0) {
        const extracted = yield* extractMessages(db, indexed)
        const removeIDs = indexed.filter((id) => !extracted.keep.has(id))
        if (removeIDs.length > 0) yield* applyBatch(db, state.layout, removeIDs, extracted.docs)
      }
      const done = last === undefined || (candidates.length < limit && picked.length === candidates.length)
      yield* writeState(db, {
        ...state,
        processed: state.processed + picked.length,
        ...(done ? { status: "done" } : { after: last }),
      })
      return { done }
    }),
  )
})

type DrainOptions = {
  readonly limit?: number
  readonly maxBytes?: number
  readonly skip?: DirtyTarget
  readonly onTarget?: (target: DirtyTarget) => void
}

/**
 * Applies one bounded batch of queued rows from `session_search_dirty` inside an IMMEDIATE transaction, returning
 * without a write lock when the queue is empty. At most one session purge runs per chunk (capped at 500 documents) to
 * bound write-lock hold time, and messages stop at `maxBytes` (default {@link MaxDrainBytes}) beyond the first. `skip`
 * deletes only the exact target row for poison-row isolation.
 */
export const drainChunk = Effect.fn("SessionSearchIndex.drainChunk")(function* (
  db: DatabaseService,
  options: DrainOptions = {},
) {
  return yield* drain(db, options, "immediate", PurgeLimit)
})

const hasDirty = (db: DatabaseService) =>
  db
    .get<{ ok: number }>(sql`SELECT 1 AS ok FROM session_search_dirty LIMIT 1`)
    .pipe(Effect.map((row) => row !== undefined))

const drain = Effect.fnUntraced(function* (
  db: DatabaseService,
  options: DrainOptions,
  behavior: "immediate" | "deferred",
  purgeLimit: number,
): Effect.fn.Return<{ readonly done: boolean; readonly processed: number; readonly skipped?: boolean }> {
  if (!options.skip) {
    const pending = yield* hasDirty(db).pipe(
      Effect.catch((error) => {
        if (!isQueryError(error)) return Effect.die(error)
        // Before ensure() (or if a newer version removed the queue), draining is a no-op; keep the hot path to 1 query.
        return readState(db).pipe(
          Effect.orDie,
          Effect.flatMap((state) =>
            !current(state) || state.status === "failed" ? Effect.succeed(false) : Effect.die(error),
          ),
        )
      }),
    )
    if (!pending) return { done: true, processed: 0 }
  }
  const limit = options.limit ?? ChunkLimit
  const maxBytes = options.maxBytes ?? MaxDrainBytes
  return yield* db
    .transaction(
      () =>
        Effect.gen(function* () {
          const state = yield* readState(db)
          if (!current(state) || state.status === "failed") return { done: true, processed: 0 }
          const skip = options.skip
          if (skip) {
            const deleted = yield* db.get<{ id: string }>(
              sql`DELETE FROM session_search_dirty WHERE kind = ${skip.kind} AND id = ${skip.id} RETURNING id`,
            )
            if (!deleted) return { done: false, processed: 0, skipped: false }
            yield* writeState(db, { ...state, skipped: state.skipped + 1 })
            return { done: false, processed: 1, skipped: true }
          }
          // 's' > 'p' > 'm', so walking PRIMARY KEY (kind, id) in reverse yields titles, purges, then newest messages
          // with no temp sort.
          const rows = yield* db.all<DirtyTarget>(
            sql`SELECT kind, id FROM session_search_dirty ORDER BY kind DESC, id DESC LIMIT ${limit}`,
          )
          const first = rows[0]
          if (!first) return { done: true, processed: 0 }
          if (limit === 1) options.onTarget?.(first)
          const purges = rows.filter((row) => row.kind === "p").map((row) => row.id)
          const dirtyTitles = rows.filter((row) => row.kind === "s").map((row) => row.id)
          const messageIDs = rows.filter((row) => row.kind === "m").map((row) => row.id)

          const purgeID = purges[0]
          const purge = purgeID === undefined ? undefined : yield* purgeSession(db, state.layout, purgeID, purgeLimit)
          const allPurgesDone = purges.length === 0 || (purges.length === 1 && purge !== undefined && purge.done)

          const titleIDs =
            purgeID !== undefined && purge?.reindexTitle && !dirtyTitles.includes(purgeID)
              ? [...dirtyTitles, purgeID]
              : dirtyTitles
          const pickedMessageIDs = yield* pickMessages(db, state.layout, messageIDs, maxBytes)

          const titleDocs = titleIDs.length > 0 ? yield* extractTitles(db, titleIDs) : []
          const messages =
            pickedMessageIDs.length > 0
              ? yield* extractMessages(db, pickedMessageIDs)
              : { docs: [], keep: new Set<string>() }
          const removeIDs = [...titleIDs, ...pickedMessageIDs.filter((id) => !messages.keep.has(id))]
          if (removeIDs.length > 0) yield* applyBatch(db, state.layout, removeIDs, [...titleDocs, ...messages.docs])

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
})

/**
 * Drains `session_search_dirty` up to `budgetMs` before a search, skipping any write lock when the queue is empty.
 * Uses a deferred transaction: because `drain` reads before writing, SQLite fails the write-lock upgrade with
 * `SQLITE_BUSY` at once instead of waiting out the shared connection's `busy_timeout` (and without mutating it for
 * concurrent fibers). Any non-interrupt SQLite error returns `{ done: false }` (logging non-busy failures) so callers
 * can still read existing results as partial (or surface a missing/broken index on the query itself).
 */
export const flush = Effect.fn("SessionSearchIndex.flush")(function* (
  db: DatabaseService,
  budgetMs = 150,
): Effect.fn.Return<{ readonly done: boolean }> {
  return yield* Effect.gen(function* () {
    const started = yield* Clock.currentTimeMillis
    if (budgetMs <= 0) return { done: !(yield* hasDirty(db).pipe(Effect.orDie)) }
    while (true) {
      const result = yield* drain(db, {}, "deferred", FlushPurgeLimit)
      if (result.done) return { done: true }
      if ((yield* Clock.currentTimeMillis) - started >= budgetMs) return { done: false }
    }
  }).pipe(
    Effect.catchCauseIf(
      (cause) => !Cause.hasInterrupts(cause) && sqlError(Cause.squash(cause)) !== undefined,
      (cause) =>
        isBusy(cause)
          ? Effect.succeed({ done: false })
          : Effect.logWarning("session search flush failed", { cause }).pipe(Effect.as({ done: false })),
    ),
  )
})

/**
 * Marks the index failed for this version and clears queued dirty rows, so it is not retried until the version changes
 * or {@link retry}. Triggers stay installed (deduplicated by `(kind, id)`), and {@link retry} recreates the queue.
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

/** Resets and restarts a failed index from scratch, recreating its tables, dirty queue, and triggers. */
export const retry = (db: DatabaseService) =>
  immediate(
    db,
    Effect.gen(function* () {
      const state = yield* readState(db)
      if (!current(state) || state.status !== "failed") return
      yield* reset(db, state.layout)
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

/**
 * SQLITE_NOMEM, SQLITE_READONLY, SQLITE_IOERR, SQLITE_FULL, or SQLITE_CANTOPEN: storage or memory is temporarily
 * unavailable, so defer and retry later instead of skipping rows or failing the index.
 */
export const isTransientStorage = (cause: Cause.Cause<unknown>) => {
  const code = primaryCode(sqlError(Cause.squash(cause))?.reason.cause)
  return code === 7 || code === 8 || code === 10 || code === 13 || code === 14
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
// ON CONFLICT DO NOTHING (not INSERT OR IGNORE) so an outer ON CONFLICT DO UPDATE or OR ABORT cannot override it.
const mark = (kind: "p" | "s" | "m", id: string) =>
  `INSERT INTO session_search_dirty (kind, id) VALUES ('${kind}', ${id}) ON CONFLICT DO NOTHING;`

/**
 * Distinct from the v1 trigger names so the v1 cleanup migration leaves them alone, and independent of `kv` so writes
 * avoid an extra lookup and `kv` rebuilds cannot break them. A streaming assistant is not queued until it finishes, and
 * {@link extractMessages} preserves any prior indexed text if a queued assistant reopens before draining.
 */
const DirtyTriggers = {
  session_search_dirty_message_insert: `AFTER INSERT ON session_message WHEN NEW.type IN (${Indexed}) AND ${finished("NEW")} BEGIN ${mark("m", "NEW.id")} END`,
  session_search_dirty_message_update: `AFTER UPDATE OF type, data, time_created ON session_message WHEN (NEW.type IN (${Indexed}) AND ${finished("NEW")}) OR (OLD.type IN (${Indexed}) AND NEW.type NOT IN (${Indexed})) BEGIN ${mark("m", "NEW.id")} END`,
  // Skip per-message enqueue during a session_v2 ON DELETE CASCADE; the session trigger queues one 'p' purge instead.
  session_search_dirty_message_delete: `AFTER DELETE ON session_message WHEN OLD.type IN (${Indexed}) AND EXISTS (SELECT 1 FROM session_v2 AS s WHERE s.id = OLD.session_id) BEGIN ${mark("m", "OLD.id")} END`,
  session_search_dirty_part_insert: `AFTER INSERT ON session_part WHEN NEW.type = 'text' AND ${parentFinished("NEW")} BEGIN ${mark("m", "NEW.message_id")} END`,
  session_search_dirty_part_update: `AFTER UPDATE OF type, data, ordinal ON session_part WHEN (NEW.type = 'text' OR OLD.type = 'text') AND ${parentFinished("NEW")} BEGIN ${mark("m", "NEW.message_id")} END`,
  // In a cascade from session_message or session_v2, the parent row is already gone, so this is skipped.
  session_search_dirty_part_delete: `AFTER DELETE ON session_part WHEN OLD.type = 'text' AND EXISTS (SELECT 1 FROM session_v2 AS s WHERE s.id = OLD.session_id) AND ${parentFinished("OLD")} BEGIN ${mark("m", "OLD.message_id")} END`,
  session_search_dirty_session_insert: `AFTER INSERT ON session_v2 WHEN trim(coalesce(NEW.title, '')) <> '' BEGIN ${mark("s", "NEW.id")} END`,
  session_search_dirty_session_update: `AFTER UPDATE OF title, time_created ON session_v2 WHEN NEW.title IS NOT OLD.title OR NEW.time_created IS NOT OLD.time_created BEGIN ${mark("s", "NEW.id")} END`,
  session_search_dirty_session_delete: `AFTER DELETE ON session_v2 BEGIN ${mark("p", "OLD.id")} END`,
}

const fts = (name: string, layout: Layout) =>
  layout === "compact"
    ? `CREATE VIRTUAL TABLE ${name} USING fts5(${Columns}, content='', contentless_delete=1, ${Tokenizer})`
    : `CREATE VIRTUAL TABLE ${name} USING fts5(${Columns}, content='session_search_document', content_rowid='id', ${Tokenizer})`

const DirtyTable =
  "CREATE TABLE session_search_dirty (kind TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY (kind, id)) WITHOUT ROWID"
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
  const keep = new Set<string>()
  for (const row of rows) {
    if (row.type === "assistant" && row.completed === 0) {
      keep.add(row.id)
      continue
    }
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
  return { docs, keep }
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
          SELECT sum(${size}(part.data)) FROM session_part AS part WHERE part.message_id = message.id AND part.type = 'text'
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

const purgeSession = Effect.fnUntraced(function* (
  db: DatabaseService,
  layout: Layout,
  sessionID: string,
  purgeLimit: number,
) {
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
  const stale = yield* db.all<{ source_id: string }>(
    sql`SELECT source_id FROM session_search_document WHERE ${filter} LIMIT ${sql.raw(String(purgeLimit))}`,
  )
  if (stale.length > 0)
    yield* applyBatch(
      db,
      layout,
      stale.map((row) => row.source_id),
      [],
    )
  const done = stale.length < purgeLimit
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
  for (const batch of DatabaseBatch.batches(removeIDs, 1)) {
    const ids = inList(batch)
    if (layout === "compact") {
      yield* db.run(
        sql`DELETE FROM session_search WHERE rowid IN (SELECT id FROM session_search_document WHERE source_id IN (${ids}))`,
      )
      yield* db.run(sql`DELETE FROM session_search_document WHERE source_id IN (${ids})`)
      continue
    }
    removed.push(
      ...(yield* db.all<TextRow>(
        sql`DELETE FROM session_search_document WHERE source_id IN (${ids}) RETURNING id, title, summary, user_text, assistant_text`,
      )),
    )
  }

  const rowids = new Map<string, number>()
  if (docs.length > 0) {
    const perRow = layout === "compact" ? 3 : 7
    const columns = sql.raw(
      layout === "compact" ? "source_id, session_id, time_created" : `source_id, session_id, time_created, ${Columns}`,
    )
    const toValues = (doc: Doc) =>
      layout === "compact"
        ? sql`(${doc.source_id}, ${doc.session_id}, ${doc.time_created})`
        : sql`(${doc.source_id}, ${doc.session_id}, ${doc.time_created}, ${doc.title}, ${doc.summary}, ${doc.user_text}, ${doc.assistant_text})`
    for (const batch of DatabaseBatch.batches(docs, perRow)) {
      const inserted = yield* db.all<{ id: number; source_id: string }>(
        sql`INSERT INTO session_search_document (${columns}) VALUES ${sql.join(batch.map(toValues), sql`, `)} RETURNING id, source_id`,
      )
      for (const row of inserted) rowids.set(row.source_id, row.id)
    }
  }

  // External content deletes need the exact prior text; run them right before inserts (after all RETURNING writes) so
  // mixed text-layout batches flush one FTS5 segment.
  for (const row of removed) {
    yield* db.run(
      sql`INSERT INTO session_search (session_search, rowid, ${sql.raw(Columns)}) VALUES ('delete', ${row.id}, ${row.title}, ${row.summary}, ${row.user_text}, ${row.assistant_text})`,
    )
  }
  for (const doc of docs) {
    const rowid = rowids.get(doc.source_id)
    if (rowid === undefined) continue
    yield* db.run(
      sql`INSERT INTO session_search (rowid, ${sql.raw(Columns)}) VALUES (${rowid}, ${doc.title}, ${doc.summary}, ${doc.user_text}, ${doc.assistant_text})`,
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
  return next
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
