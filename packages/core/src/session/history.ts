import { and, asc, desc, eq, gte, inArray, lt, or, sql, type SQL } from "drizzle-orm"
import { Message } from "@opencode/ai/effect"
import { Effect, Option, Schema, SchemaGetter } from "effect"
import type { Model } from "@opencode/schema/model"
import { SessionLegacy } from "@opencode/schema/session-legacy"
import { isRecord } from "@opencode/util/record"
import { Database } from "../database/database.js"
import { DatabaseBatch } from "../database/batch.js"
import { EffectDrizzleSqlite } from "../database/drizzle.js"
import { MessageDecodeError } from "./error.js"
import { SessionMessage } from "./message.js"
import type { SessionSchema } from "./schema.js"
import { Instructions } from "../instructions/index.js"
import { InstructionState } from "./instruction-state.js"
import { SessionBlob } from "./blob.js"
import { SessionRecentText } from "./recent-text.js"
import { InstructionBlobTable, InstructionStateTable, SessionMessageTable, SessionPartTable } from "./sql.js"
import { SessionStored } from "./stored.js"

type DatabaseService = Database.Interface["db"]

const decode = Schema.decodeUnknownEffect(SessionMessage.Info)
const decodeSync = Schema.decodeUnknownSync(SessionMessage.Info)
const decodeStoredUser = Schema.decodeUnknownEffect(SessionStored.User)
const decodeMedia = Schema.decodeUnknownEffect(SessionMessage.MediaInfo)
const decodePartSync = Schema.decodeUnknownSync(SessionMessage.AssistantContent)
export const encodePart = Schema.encodeSync(SessionMessage.AssistantContent)

/**
 * Which completed compactions bound a history read. Local summaries always do. Native
 * windows do for model-neutral readers (`latest`), never for the original transcript
 * (`local`), and only when the target model can replay them.
 */
export type Boundary = "latest" | "local" | Model.Ref

/** A completed provider compaction, which replays `native.messages` instead of a summary. */
export const isNativeCompaction = (
  message: SessionMessage.Info,
): message is SessionMessage.CompactionCompleted & { readonly native: { readonly messages: unknown } } =>
  message.type === "compaction" && message.status === "completed" && message.native?.messages !== undefined

/**
 * A native compaction's window: canonical AI messages, stored as JSON. Windows stored before `@opencode/ai` named
 * provider metadata `native` keep it as `providerMetadata`, so it moves before decoding; stored rows stay as written.
 */
export const NativeWindow = Schema.Unknown.pipe(
  Schema.decodeTo(Schema.Unknown, {
    decode: SchemaGetter.transform((messages) => (Array.isArray(messages) ? messages.map(upgradeMessage) : messages)),
    encode: SchemaGetter.passthrough({ strict: false }),
  }),
  Schema.decodeTo(Schema.toCodecJson(Schema.Array(Message))),
)
const decodeNativeWindow = Schema.decodeUnknownOption(NativeWindow)
const decodesWindow = (messages: unknown) => Option.isSome(decodeNativeWindow(messages))

function upgradeMessage(message: unknown) {
  if (!isRecord(message) || !Array.isArray(message.content)) return message
  return { ...renameMetadata(message), content: message.content.map(upgradePart) }
}

function upgradePart(part: unknown) {
  if (!isRecord(part)) return part
  const renamed = renameMetadata(part)
  return part.type === "media" && isRecord(part.media) ? { ...renamed, media: renameMetadata(part.media) } : renamed
}

// The current name wins when a value carries both.
function renameMetadata(value: Record<string, unknown>) {
  if (!("providerMetadata" in value)) return value
  const { providerMetadata, ...rest } = value
  return "native" in rest ? rest : { ...rest, native: providerMetadata }
}

// Like other native data, a window only replays on the model that made it. One that no longer decodes, for example
// a malformed one from a compaction hook, is skipped the same way instead of failing the session.
const replayable = (message: SessionMessage.Info, boundary: Boundary) =>
  !isNativeCompaction(message) ||
  boundary === "latest" ||
  (boundary !== "local" &&
    message.model?.providerID === boundary.providerID &&
    message.model.id === boundary.id &&
    decodesWindow(message.native.messages))

const latestCompaction = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  boundary: Boundary,
  before?: number,
) {
  return yield* db
    .select({ seq: SessionMessageTable.seq })
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        eq(SessionMessageTable.type, "compaction"),
        sql`json_extract(${SessionMessageTable.data}, '$.status') = 'completed'`,
        before === undefined ? undefined : lt(SessionMessageTable.seq, before),
        boundary === "latest"
          ? undefined
          : or(
              // Rows written before v2.1 hold the window in `providerContext`.
              sql`coalesce(json_extract(${SessionMessageTable.data}, '$.native.messages'), json_extract(${SessionMessageTable.data}, '$.providerContext')) is null`,
              boundary === "local"
                ? undefined
                : and(
                    sql`json_extract(${SessionMessageTable.data}, '$.model.providerID') = ${boundary.providerID}`,
                    sql`json_extract(${SessionMessageTable.data}, '$.model.id') = ${boundary.id}`,
                  ),
            ),
      ),
    )
    .orderBy(desc(SessionMessageTable.seq))
    .limit(1)
    .get()
    .pipe(Effect.orDie)
})

/**
 * Puts each assistant row's `session_part` rows into its `data.content`, in ordinal order. Rows without parts keep
 * their inline content, so legacy rows read unchanged. A row an older build wrote inline content to after its parts
 * were split reads as the parts followed by that content, the order the projector moves them in. Runs before blob
 * hydration so media in parts restores too.
 */
export const withParts = Effect.fnUntraced(function* (
  db: DatabaseService,
  rows: ReadonlyArray<typeof SessionMessageTable.$inferSelect>,
) {
  const assistantIDs = rows.flatMap((row) => (row.type === "assistant" ? [row.id] : []))
  if (assistantIDs.length === 0) return rows
  const partsByMessage = new Map<SessionMessage.ID, Array<(typeof SessionPartTable.$inferSelect)["data"]>>()
  for (const ids of DatabaseBatch.batches(assistantIDs, 1)) {
    const partRows = yield* db
      .select({ message_id: SessionPartTable.message_id, data: SessionPartTable.data })
      .from(SessionPartTable)
      .where(inArray(SessionPartTable.message_id, ids))
      .orderBy(asc(SessionPartTable.message_id), asc(SessionPartTable.ordinal))
      .all()
      .pipe(Effect.orDie)
    for (const part of partRows) {
      const list = partsByMessage.get(part.message_id)
      if (list) list.push(part.data)
      else partsByMessage.set(part.message_id, [part.data])
    }
  }
  if (partsByMessage.size === 0) return rows
  return rows.map((row) => {
    const parts = partsByMessage.get(row.id)
    if (!parts) return row
    const inline = "content" in row.data ? row.data.content : undefined
    return { ...row, data: { ...row.data, content: Array.isArray(inline) ? [...parts, ...inline] : parts } }
  })
})

// Every stored message row decodes through here, so rows written in older shapes are upgraded in one place.
const rowInput = (row: typeof SessionMessageTable.$inferSelect) => ({
  ...SessionLegacy.message(row.type, row.data),
  id: row.id,
  type: row.type,
})

export const decodePartRowSync = (row: typeof SessionPartTable.$inferSelect) =>
  decodePartSync(SessionLegacy.part({ ...row.data, type: row.type }))

export const decodeMessageRowSync = (row: typeof SessionMessageTable.$inferSelect) => decodeSync(rowInput(row))

const decodeError = (row: typeof SessionMessageTable.$inferSelect) => () =>
  new MessageDecodeError({
    sessionID: row.session_id,
    messageID: row.id,
  })

export const decodeMessageRow = (row: typeof SessionMessageTable.$inferSelect) =>
  decode(rowInput(row)).pipe(Effect.mapError(decodeError(row)))

/** Decodes a row without its blobs, so user files may stay refs. Only for readers that never use file bytes. */
const decodeStoredRow = (
  row: typeof SessionMessageTable.$inferSelect,
): Effect.Effect<SessionMessage.Info | SessionStored.User, MessageDecodeError> =>
  row.type === "user" ? decodeStoredUser(rowInput(row)).pipe(Effect.mapError(decodeError(row))) : decodeMessageRow(row)

/** Decodes rows after restoring media stored in `blob`. Reads that return media must use this. */
export const decodeMessageRows = Effect.fnUntraced(function* (
  db: DatabaseService,
  rows: ReadonlyArray<typeof SessionMessageTable.$inferSelect>,
) {
  return yield* Effect.forEach(yield* SessionBlob.hydrate(db, yield* withParts(db, rows)), decodeMessageRow, {
    concurrency: 1,
  })
})

/** {@link decodeMessageRows} for one row. */
export const loadMessageRow = Effect.fnUntraced(function* (
  db: DatabaseService,
  row: typeof SessionMessageTable.$inferSelect,
) {
  const [hydrated = row] = yield* SessionBlob.hydrate(db, yield* withParts(db, [row]))
  return yield* decodeMessageRow(hydrated)
})

/** Decodes rows for clients that fetch media themselves, so files stored in `blob` stay `media:` refs. */
export const decodeMessageRowsWithRefs = Effect.fnUntraced(function* (
  db: DatabaseService,
  rows: ReadonlyArray<typeof SessionMessageTable.$inferSelect>,
) {
  const kept = yield* SessionBlob.keepRefs(db, yield* withParts(db, rows))
  return yield* Effect.forEach(
    kept.rows,
    (row) =>
      decodeMedia(rowInput(row)).pipe(
        Effect.mapError(decodeError(row)),
        Effect.map((message) =>
          message.type === "user" && message.files
            ? { ...message, files: SessionBlob.describe(message.files, kept.meta) }
            : message,
        ),
      ),
    { concurrency: 1 },
  )
})

type MessageRow = typeof SessionMessageTable.$inferSelect
type PartData = (typeof SessionPartTable.$inferSelect)["data"]
type HistoryEntry = { readonly seq: number; readonly message: SessionMessage.Info }

const EMPTY_STRINGS: ReadonlyArray<string> = []
const isFileRef = Schema.is(SessionStored.FileRef)
const isToolFileRef = Schema.is(SessionStored.ToolFileRef)

interface RawMessageRow {
  readonly id: SessionMessage.ID
  readonly session_id: SessionSchema.ID
  readonly type: SessionMessage.Type
  readonly seq: number
  readonly time_created: number
  readonly time_updated: number
  readonly rawData: string
}

interface DbVersion {
  readonly dataVersion: number
  readonly totalChanges: number
}

interface CachedRow {
  readonly id: SessionMessage.ID
  readonly type: SessionMessage.Type
  readonly seq: number
  readonly rawData: string
  readonly rawParts: ReadonlyArray<string>
  readonly entry: HistoryEntry
  readonly presentBlobHashes: ReadonlyArray<string>
  readonly missingBlobHashes: ReadonlyArray<string>
  readonly estimatedBytes: number
}

interface CachedRecentKeepRow {
  readonly id: SessionMessage.ID
  readonly type: SessionMessage.Type
  readonly rawData: string
  readonly rawParts: ReadonlyArray<string>
}

interface CachedRecentKeep {
  readonly compactionID: SessionMessage.ID
  readonly rows: ReadonlyArray<CachedRecentKeepRow>
  readonly recent: string
  readonly estimatedBytes: number
}

interface CachedInitialState {
  readonly values: Readonly<Record<string, Schema.Json>> | undefined
}

interface CachedSessionHistory {
  readonly key: string
  readonly version: DbVersion | undefined
  readonly rowsByID: ReadonlyMap<SessionMessage.ID, CachedRow>
  readonly recentKeep: CachedRecentKeep | undefined
  readonly epoch: number
  readonly filteredEntries: ReadonlyArray<HistoryEntry>
  readonly initial: CachedInitialState | undefined
  readonly messageCount: number
  readonly estimatedBytes: number
}

const MAX_CACHED_SESSIONS = 32
const MAX_CACHED_MESSAGES = 8192
const MAX_CACHED_BYTES = 64 * 1024 * 1024

class HistoryLru {
  private readonly entries = new Map<string, CachedSessionHistory>()
  private messages = 0
  private bytes = 0

  get(key: string) {
    const entry = this.entries.get(key)
    if (!entry) return undefined
    this.entries.delete(key)
    this.entries.set(key, entry)
    return entry
  }

  set(entry: CachedSessionHistory) {
    this.delete(entry.key)
    if (entry.messageCount > MAX_CACHED_MESSAGES || entry.estimatedBytes > MAX_CACHED_BYTES) return
    while (
      this.entries.size >= MAX_CACHED_SESSIONS ||
      this.messages + entry.messageCount > MAX_CACHED_MESSAGES ||
      this.bytes + entry.estimatedBytes > MAX_CACHED_BYTES
    ) {
      const oldest = this.entries.keys().next()
      if (oldest.done) break
      this.delete(oldest.value)
    }
    this.entries.set(entry.key, entry)
    this.messages += entry.messageCount
    this.bytes += entry.estimatedBytes
  }

  delete(key: string) {
    const existing = this.entries.get(key)
    if (!existing) return
    this.entries.delete(key)
    this.messages -= existing.messageCount
    this.bytes -= existing.estimatedBytes
  }
}

const historyCaches = new WeakMap<object, HistoryLru>()

function historyCache(db: DatabaseService) {
  const existing = historyCaches.get(db.session)
  if (existing) return existing
  const created = new HistoryLru()
  historyCaches.set(db.session, created)
  return created
}

const boundaryKey = (boundary: Boundary) =>
  typeof boundary === "string" ? boundary : `${boundary.providerID}\0${boundary.id}`

function hasActiveTransaction(services: ReadonlyMap<string, unknown>) {
  for (const key of services.keys()) {
    if (
      key === "effect/sql/CurrentTransactionService" ||
      key === "@opencode/core/database/SqliteWorkerdTransaction" ||
      key.startsWith("effect/sql/SqlClient/TransactionConnection/")
    )
      return true
  }
  return false
}

const versionsEqual = (a: DbVersion | undefined, b: DbVersion | undefined) =>
  a !== undefined && b !== undefined && a.dataVersion === b.dataVersion && a.totalChanges === b.totalChanges

function stringsEqual(a: ReadonlyArray<string>, b: ReadonlyArray<string>) {
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false
  }
  return true
}

const filterEntries = (entries: ReadonlyArray<HistoryEntry>, boundary: Boundary, epoch: number) => {
  // Re-expansion may cross a native checkpoint whose completion already advanced the instruction
  // epoch: the baseline supersedes the chronological updates before it. Forks seed their baseline
  // at sequence 0 but retain parent sequences, so the copied checkpoint still retires them.
  const native = entries.findLast((entry) => isNativeCompaction(entry.message))
  // Skipped native checkpoints are not textual summaries. Their original transcript remains available.
  return entries.filter(
    (entry) =>
      !(entry.message.type === "system" && native && entry.seq < native.seq) &&
      !(entry.message.type === "system" && entry.message.metadata?.notice === "instructions" && entry.seq < epoch) &&
      replayable(entry.message, boundary),
  )
}

const readDbVersion = Effect.fnUntraced(function* (db: DatabaseService): Effect.fn.Return<DbVersion | undefined> {
  if (!db.$client || EffectDrizzleSqlite.managesTransactionsNatively(db.$client)) return undefined
  const row = yield* db
    .get<{ readonly dv: number; readonly tc: number }>(
      sql`SELECT (SELECT data_version FROM pragma_data_version) AS dv, total_changes() AS tc`,
    )
    .pipe(Effect.orDie)
  if (!row) return undefined
  return { dataVersion: row.dv, totalChanges: row.tc }
})

const selectRawMessages = (db: DatabaseService, where: SQL | undefined) =>
  db
    .select({
      id: SessionMessageTable.id,
      session_id: SessionMessageTable.session_id,
      type: SessionMessageTable.type,
      seq: SessionMessageTable.seq,
      time_created: SessionMessageTable.time_created,
      time_updated: SessionMessageTable.time_updated,
      rawData: sql<string>`${SessionMessageTable.data}`.as("raw_data"),
    })
    .from(SessionMessageTable)
    .where(where)
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)

const fetchRawParts = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  range: { readonly fromSeq?: number; readonly toSeq?: number },
  rows: ReadonlyArray<RawMessageRow>,
) {
  const assistantIDs = rows.flatMap((row) => (row.type === "assistant" ? [row.id] : []))
  const partsByMessage = new Map<SessionMessage.ID, Array<string>>()
  if (assistantIDs.length === 0) return partsByMessage

  const selection = {
    message_id: SessionPartTable.message_id,
    rawData: sql<string>`${SessionPartTable.data}`.as("raw_data"),
  }
  const useRangeScan = assistantIDs.length > DatabaseBatch.MaxBoundParameters
  const assistantSet = useRangeScan ? new Set(assistantIDs) : undefined

  // One ordered range scan avoids N batched IN(...) queries on long sessions.
  const partRows = useRangeScan
    ? range.fromSeq === undefined && range.toSeq === undefined
      ? yield* db
          .select(selection)
          .from(SessionPartTable)
          .where(eq(SessionPartTable.session_id, sessionID))
          .orderBy(asc(SessionPartTable.message_id), asc(SessionPartTable.ordinal))
          .all()
          .pipe(Effect.orDie)
      : yield* db
          .select(selection)
          .from(SessionPartTable)
          .innerJoin(SessionMessageTable, eq(SessionMessageTable.id, SessionPartTable.message_id))
          .where(
            and(
              eq(SessionMessageTable.session_id, sessionID),
              eq(SessionMessageTable.type, "assistant"),
              range.fromSeq === undefined ? undefined : gte(SessionMessageTable.seq, range.fromSeq),
              range.toSeq === undefined ? undefined : lt(SessionMessageTable.seq, range.toSeq),
            ),
          )
          .orderBy(asc(SessionPartTable.message_id), asc(SessionPartTable.ordinal))
          .all()
          .pipe(Effect.orDie)
    : yield* db
        .select(selection)
        .from(SessionPartTable)
        .where(inArray(SessionPartTable.message_id, assistantIDs))
        .orderBy(asc(SessionPartTable.message_id), asc(SessionPartTable.ordinal))
        .all()
        .pipe(Effect.orDie)

  for (const part of partRows) {
    if (assistantSet && !assistantSet.has(part.message_id)) continue
    const list = partsByMessage.get(part.message_id)
    if (list) {
      list.push(part.rawData)
      continue
    }
    partsByMessage.set(part.message_id, [part.rawData])
  }
  return partsByMessage
})

function parseMessageRow(row: RawMessageRow, rawParts: ReadonlyArray<string>): MessageRow {
  const data = JSON.parse(row.rawData) as MessageRow["data"]
  if (rawParts.length === 0) {
    return {
      id: row.id,
      session_id: row.session_id,
      type: row.type,
      seq: row.seq,
      time_created: row.time_created,
      time_updated: row.time_updated,
      data,
    }
  }
  const parts = rawParts.map((part) => JSON.parse(part) as PartData)
  const inline = "content" in data ? data.content : undefined
  return {
    id: row.id,
    session_id: row.session_id,
    type: row.type,
    seq: row.seq,
    time_created: row.time_created,
    time_updated: row.time_updated,
    data: { ...data, content: Array.isArray(inline) ? [...parts, ...inline] : parts },
  }
}

function extractKeepID(reused: CachedRow | undefined, parsed: MessageRow | undefined): SessionMessage.ID | undefined {
  if (reused) {
    const msg = reused.entry.message
    if (msg.type !== "compaction" || msg.status !== "completed") return undefined
    const keepID = msg.metadata?.keepID
    return Schema.is(SessionMessage.ID)(keepID) ? keepID : undefined
  }
  if (!parsed || parsed.type !== "compaction") return undefined
  const upgraded = SessionLegacy.message(parsed.type, parsed.data)
  if (!isRecord(upgraded) || upgraded.status !== "completed" || !isRecord(upgraded.metadata)) return undefined
  const keepID = upgraded.metadata.keepID
  return Schema.is(SessionMessage.ID)(keepID) ? keepID : undefined
}

type RecentKeepSnapshot =
  | { readonly kind: "none" }
  | { readonly kind: "reused"; readonly cached: CachedRecentKeep }
  | {
      readonly kind: "rows"
      readonly compactionID: SessionMessage.ID
      readonly rawRows: ReadonlyArray<RawMessageRow>
      readonly rawPartsByMessage: ReadonlyMap<SessionMessage.ID, ReadonlyArray<string>>
    }

function recentKeepMatches(
  prev: CachedRecentKeep | undefined,
  compactionID: SessionMessage.ID,
  rawRows: ReadonlyArray<RawMessageRow>,
  rawPartsByMessage: ReadonlyMap<SessionMessage.ID, ReadonlyArray<string>>,
) {
  if (!prev || prev.compactionID !== compactionID || prev.rows.length !== rawRows.length) return false
  for (let i = 0; i < rawRows.length; i++) {
    const row = rawRows[i]!
    const prevRow = prev.rows[i]!
    if (prevRow.id !== row.id || prevRow.type !== row.type || prevRow.rawData !== row.rawData) return false
    if (!stringsEqual(prevRow.rawParts, rawPartsByMessage.get(row.id) ?? EMPTY_STRINGS)) return false
  }
  return true
}

const fetchRecentKeepSnapshot = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  first: RawMessageRow | undefined,
  keepID: SessionMessage.ID | undefined,
  prev: CachedRecentKeep | undefined,
): Effect.fn.Return<RecentKeepSnapshot> {
  if (!first || !keepID) return { kind: "none" }
  const start = yield* db
    .select({ seq: SessionMessageTable.seq })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.id, keepID)))
    .get()
    .pipe(Effect.orDie)
  if (!start) return { kind: "none" }
  const rawRows = yield* selectRawMessages(
    db,
    and(
      eq(SessionMessageTable.session_id, sessionID),
      gte(SessionMessageTable.seq, start.seq),
      lt(SessionMessageTable.seq, first.seq),
    ),
  )
  const rawPartsByMessage = yield* fetchRawParts(db, sessionID, { fromSeq: start.seq, toSeq: first.seq }, rawRows)
  if (prev && recentKeepMatches(prev, first.id, rawRows, rawPartsByMessage)) {
    return { kind: "reused", cached: prev }
  }
  return { kind: "rows", compactionID: first.id, rawRows, rawPartsByMessage }
})

/**
 * A summary compaction references its kept messages by `metadata.keepID` instead of storing them, so
 * history rebuilds their text from the messages between that one and the compaction, in memory only (see
 * `SessionRecentText.kept`). Compactions written before the reference have none and keep the text they stored.
 */
const applyRecentText = Effect.fnUntraced(function* (
  entries: ReadonlyArray<HistoryEntry>,
  recentKeep: RecentKeepSnapshot,
) {
  if (recentKeep.kind === "none") return { entries, recentKeep: undefined as CachedRecentKeep | undefined }
  const first = entries[0]
  const compaction = first?.message
  if (compaction?.type !== "compaction" || compaction.status !== "completed") {
    return { entries, recentKeep: undefined as CachedRecentKeep | undefined }
  }
  if (recentKeep.kind === "reused") {
    return {
      entries: [
        { ...first, message: { ...compaction, metadata: { ...compaction.metadata, recent: recentKeep.cached.recent } } },
        ...entries.slice(1),
      ],
      recentKeep: recentKeep.cached,
    }
  }
  // The recent text names attachments by mime and name only, so their bytes are never read.
  const parsed = recentKeep.rawRows.map((row) =>
    parseMessageRow(row, recentKeep.rawPartsByMessage.get(row.id) ?? EMPTY_STRINGS),
  )
  const kept = yield* Effect.forEach(parsed, decodeStoredRow, { concurrency: 1 })
  const recent = kept.map(SessionRecentText.messageToText).filter(Boolean).join("\n\n")
  let estimatedBytes = recent.length * 2 + 128
  const cachedRows: Array<CachedRecentKeepRow> = recentKeep.rawRows.map((row) => {
    const rawParts = recentKeep.rawPartsByMessage.get(row.id) ?? EMPTY_STRINGS
    estimatedBytes += estimateRawBytes(row.rawData, rawParts)
    return { id: row.id, type: row.type, rawData: row.rawData, rawParts }
  })
  return {
    entries: [{ ...first, message: { ...compaction, metadata: { ...compaction.metadata, recent } } }, ...entries.slice(1)],
    recentKeep: { compactionID: recentKeep.compactionID, rows: cachedRows, recent, estimatedBytes },
  }
})

const readInstructionSnapshot = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  needInitial: boolean,
) {
  // The instruction baseline covers every update before its epoch. A committed revert that removes an
  // update clears the state, so the next baseline is rendered fresh and covers every surviving update.
  const state = yield* db
    .select()
    .from(InstructionStateTable)
    .where(eq(InstructionStateTable.session_id, sessionID))
    .get()
    .pipe(Effect.orDie)
  const epoch = state?.epoch_start ?? Number.POSITIVE_INFINITY
  if (!needInitial) return { epoch, initial: undefined as CachedInitialState | undefined }
  if (!state) return { epoch, initial: { values: undefined } satisfies CachedInitialState }
  const hashes = [...new Set(Object.values(state.initial_values))]
  if (hashes.length === 0) return { epoch, initial: { values: {} } satisfies CachedInitialState }
  const blobs = new Map<Instructions.Hash, Schema.Json>()
  for (const batch of DatabaseBatch.batches(hashes, 1)) {
    const rows = yield* db
      .select()
      .from(InstructionBlobTable)
      .where(inArray(InstructionBlobTable.hash, batch))
      .all()
      .pipe(Effect.orDie)
    for (const row of rows) blobs.set(row.hash, row.value)
  }
  const values: Record<string, Schema.Json> = {}
  for (const [key, hash] of Object.entries(state.initial_values)) {
    const value = blobs.get(hash)
    if (value === undefined) return yield* Effect.die(new Error(`Instruction blob not found: ${hash}`))
    values[key] = value
  }
  return { epoch, initial: { values } satisfies CachedInitialState }
})

const blobsUnchanged = Effect.fnUntraced(function* (
  db: DatabaseService,
  presentHashes: ReadonlyArray<string>,
  missingHashes: ReadonlyArray<string>,
) {
  if (presentHashes.length > 0 && (yield* SessionBlob.countExisting(db, presentHashes)) !== presentHashes.length)
    return false
  if (missingHashes.length > 0 && (yield* SessionBlob.countExisting(db, missingHashes)) !== 0) return false
  return true
})

function hydratedBlobBytes(row: MessageRow, blobs: ReadonlyMap<string, string> | undefined) {
  if (!blobs || blobs.size === 0) return 0
  let total = 0
  const data = row.data
  if ("files" in data && data.files) {
    for (const file of data.files) {
      if (!isFileRef(file)) continue
      const base64 = blobs.get(SessionStored.refHash(file.uri))
      if (base64 !== undefined) total += base64.length * 2
    }
  }
  if ("content" in data && Array.isArray(data.content)) {
    for (const part of data.content) {
      if (part.type !== "tool" || (part.state.status !== "completed" && part.state.status !== "error")) continue
      for (const item of part.state.content ?? []) {
        if (!isToolFileRef(item)) continue
        const base64 = blobs.get(SessionStored.refHash(item.uri))
        // Tool file refs expand to `data:${mime};base64,${base64}` (13 chars of fixed prefix).
        if (base64 !== undefined) total += (base64.length + item.mime.length + 13) * 2
      }
    }
  }
  return total
}

function estimateRawBytes(rawData: string, rawParts: ReadonlyArray<string>) {
  let partsBytes = 0
  for (const part of rawParts) partsBytes += part.length * 2 + 64
  return rawData.length * 2 + partsBytes + 256
}

function estimateRowsBytes(rows: ReadonlyArray<CachedRow>, recentKeep: CachedRecentKeep | undefined) {
  let total = recentKeep?.estimatedBytes ?? 0
  for (const row of rows) total += row.estimatedBytes
  return total
}

type HistorySnapshot<X> =
  | {
      readonly kind: "hit"
      readonly cached: CachedSessionHistory
      readonly initial: CachedInitialState | undefined
      readonly extra: X
    }
  | {
      readonly kind: "full"
      readonly version: DbVersion | undefined
      readonly compactionSeq: number | null
      readonly rawRows: ReadonlyArray<RawMessageRow>
      readonly rawPartsByMessage: ReadonlyMap<SessionMessage.ID, ReadonlyArray<string>>
      readonly slots: ReadonlyArray<CachedRow | undefined>
      readonly changedIndices: ReadonlyArray<number>
      readonly changedParsed: ReadonlyArray<MessageRow>
      readonly pendingBlobs: SessionBlob.PendingMessageBlobs | undefined
      readonly recentKeep: RecentKeepSnapshot
      readonly epoch: number
      readonly initial: CachedInitialState | undefined
      readonly extra: X
    }

function resolveHistory<X = undefined>(
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  boundary: Boundary,
  options: {
    readonly needInitial: boolean
    readonly afterSnapshot?: () => Effect.Effect<X>
  },
): Effect.Effect<
  { readonly entries: ReadonlyArray<HistoryEntry>; readonly initial: CachedInitialState | undefined; readonly extra: X },
  MessageDecodeError
> {
  return Effect.gen(function* () {
    const context = yield* Effect.context<never>()
    const inOuterTx = !db.$client || hasActiveTransaction(context.mapUnsafe)
    const cacheable = !inOuterTx
    const key = `${sessionID}\0${boundaryKey(boundary)}`
    const cache = historyCache(db)
    const cached = cache.get(key)

    let before: number | undefined = undefined

    while (true) {
      const currentBefore = before

      const runRead = () =>
        Effect.gen(function* (): Effect.fn.Return<HistorySnapshot<X>> {
          const version = yield* readDbVersion(db)

          // Tier 1: identical (data_version, total_changes) guarantees zero writes anywhere in SQLite.
          if (cacheable && currentBefore === undefined && cached && versionsEqual(version, cached.version)) {
            const initial =
              options.needInitial && cached.initial === undefined
                ? (yield* readInstructionSnapshot(db, sessionID, true)).initial
                : cached.initial
            const extra = options.afterSnapshot ? yield* options.afterSnapshot() : (undefined as X)
            return { kind: "hit", cached, initial, extra }
          }

          // Tier 2: read raw JSON strings and reuse decoded messages only on exact string equality + blob presence.
          const compaction = yield* latestCompaction(db, sessionID, boundary, currentBefore)
          const compactionSeq = compaction?.seq ?? null
          const rawRows = yield* selectRawMessages(
            db,
            and(
              eq(SessionMessageTable.session_id, sessionID),
              compactionSeq !== null ? gte(SessionMessageTable.seq, compactionSeq) : undefined,
            ),
          )
          const rawPartsByMessage = yield* fetchRawParts(
            db,
            sessionID,
            compactionSeq !== null ? { fromSeq: compactionSeq } : {},
            rawRows,
          )

          const prevByID = cached?.rowsByID
          const slots: Array<CachedRow | undefined> = new Array(rawRows.length)
          const candidatePresent = new Set<string>()
          const candidateMissing = new Set<string>()

          if (prevByID && prevByID.size > 0) {
            for (let i = 0; i < rawRows.length; i++) {
              const row = rawRows[i]!
              const prev = prevByID.get(row.id)
              if (!prev || prev.type !== row.type || prev.seq !== row.seq || prev.rawData !== row.rawData) continue
              if (!stringsEqual(prev.rawParts, rawPartsByMessage.get(row.id) ?? EMPTY_STRINGS)) continue
              slots[i] = prev
              for (const hash of prev.presentBlobHashes) candidatePresent.add(hash)
              for (const hash of prev.missingBlobHashes) candidateMissing.add(hash)
            }
          }

          if (
            (candidatePresent.size > 0 || candidateMissing.size > 0) &&
            !(yield* blobsUnchanged(db, [...candidatePresent], [...candidateMissing]))
          ) {
            for (let i = 0; i < slots.length; i++) {
              const prev = slots[i]
              if (prev && (prev.presentBlobHashes.length > 0 || prev.missingBlobHashes.length > 0)) {
                slots[i] = undefined
              }
            }
          }

          const changedIndices: Array<number> = []
          const changedParsed: Array<MessageRow> = []
          for (let i = 0; i < rawRows.length; i++) {
            if (slots[i] !== undefined) continue
            const row = rawRows[i]!
            changedIndices.push(i)
            changedParsed.push(parseMessageRow(row, rawPartsByMessage.get(row.id) ?? EMPTY_STRINGS))
          }

          const pendingBlobs =
            changedParsed.length > 0 ? yield* SessionBlob.fetchMessageBlobs(db, changedParsed) : undefined
          const firstReused = slots[0]
          const firstParsed = firstReused === undefined && changedIndices[0] === 0 ? changedParsed[0] : undefined
          const keepID = compactionSeq !== null ? extractKeepID(firstReused, firstParsed) : undefined
          const recentKeep =
            compactionSeq !== null
              ? yield* fetchRecentKeepSnapshot(db, sessionID, rawRows[0], keepID, cached?.recentKeep)
              : ({ kind: "none" } satisfies RecentKeepSnapshot)
          const inst = yield* readInstructionSnapshot(db, sessionID, options.needInitial)
          const extra = options.afterSnapshot ? yield* options.afterSnapshot() : (undefined as X)
          return {
            kind: "full",
            version,
            compactionSeq,
            rawRows,
            rawPartsByMessage,
            slots,
            changedIndices,
            changedParsed,
            pendingBlobs,
            recentKeep,
            epoch: inst.epoch,
            initial: inst.initial,
            extra,
          }
        })

      // Use BEGIN DEFERRED so read snapshots never acquire a SQLite WAL write lock.
      const snapshot = inOuterTx
        ? yield* runRead()
        : yield* db.transaction(runRead, { behavior: "deferred" }).pipe(Effect.orDie)

      if (snapshot.kind === "hit") {
        if (cacheable && snapshot.initial !== snapshot.cached.initial) {
          cache.set({ ...snapshot.cached, initial: snapshot.initial })
        }
        return { entries: snapshot.cached.filteredEntries, initial: snapshot.initial, extra: snapshot.extra }
      }

      const rowRefHashes = snapshot.changedParsed.map((row) => SessionBlob.rowHashes(row))
      const hydrated = SessionBlob.applyMessageBlobs(db, snapshot.changedParsed, snapshot.pendingBlobs, cacheable)
      const decodedChanged = yield* Effect.forEach(
        hydrated,
        (row) => decodeMessageRow(row).pipe(Effect.map((message) => ({ seq: row.seq, message }))),
        { concurrency: 1 },
      )

      const blobMap = snapshot.pendingBlobs?.cached
      const resolvedRows: Array<CachedRow> = new Array(snapshot.rawRows.length)
      for (let i = 0; i < snapshot.slots.length; i++) {
        const reused = snapshot.slots[i]
        if (reused) resolvedRows[i] = reused
      }
      for (let k = 0; k < snapshot.changedIndices.length; k++) {
        const index = snapshot.changedIndices[k]!
        const raw = snapshot.rawRows[index]!
        const rawParts = snapshot.rawPartsByMessage.get(raw.id) ?? EMPTY_STRINGS
        const entry = decodedChanged[k]!
        const present: Array<string> = []
        const missing: Array<string> = []
        for (const hash of rowRefHashes[k]!) {
          if (blobMap?.has(hash)) {
            present.push(hash)
            continue
          }
          missing.push(hash)
        }
        const estimatedBytes =
          estimateRawBytes(raw.rawData, rawParts) + hydratedBlobBytes(snapshot.changedParsed[k]!, blobMap)
        resolvedRows[index] = {
          id: raw.id,
          type: raw.type,
          seq: raw.seq,
          rawData: raw.rawData,
          rawParts,
          entry,
          presentBlobHashes: present,
          missingBlobHashes: missing,
          estimatedBytes,
        }
      }

      // A window that cannot replay leaves nothing to start from, so read from the compaction before it.
      const start = resolvedRows[0]
      if (snapshot.compactionSeq !== null && start && !replayable(start.entry.message, boundary)) {
        before = snapshot.compactionSeq
        continue
      }

      const decoded = resolvedRows.map((row) => row.entry)
      const applied =
        snapshot.compactionSeq !== null
          ? yield* applyRecentText(decoded, snapshot.recentKeep)
          : { entries: decoded, recentKeep: undefined }
      const filtered = filterEntries(applied.entries, boundary, snapshot.epoch)

      if (cacheable) {
        const sameRows =
          cached !== undefined &&
          snapshot.changedIndices.length === 0 &&
          resolvedRows.length === cached.rowsByID.size
        const rowsByID = sameRows ? cached.rowsByID : new Map(resolvedRows.map((row) => [row.id, row]))
        cache.set({
          key,
          version: snapshot.version,
          rowsByID,
          recentKeep: applied.recentKeep,
          epoch: snapshot.epoch,
          filteredEntries: filtered,
          initial: snapshot.initial,
          messageCount: resolvedRows.length,
          estimatedBytes: estimateRowsBytes(resolvedRows, applied.recentKeep),
        })
      }

      return { entries: filtered, initial: snapshot.initial, extra: snapshot.extra }
    }
  })
}

export const load = Effect.fn("SessionHistory.load")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  boundary: Boundary,
) {
  return (yield* resolveHistory(db, sessionID, boundary, { needInitial: false })).entries.map((entry) => entry.message)
})

export const entriesForRunner = Effect.fn("SessionHistory.entriesForRunner")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  instructions: Instructions.List,
  boundary: Boundary,
) {
  const result = yield* resolveHistory(db, sessionID, boundary, { needInitial: true }).pipe(Effect.orDie)
  const values = result.initial?.values
  if (values === undefined)
    return yield* Effect.die(new Error(`Instruction state not found during assembly: ${sessionID}`))
  return {
    initial: Instructions.renderInitial(instructions, values),
    entries: result.entries,
  }
})

export const preview = Effect.fn("SessionHistory.preview")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  instructions: Instructions.List,
  boundary: Boundary,
) {
  const observed = yield* Instructions.read(instructions)
  const result = yield* resolveHistory(db, sessionID, boundary, {
    needInitial: false,
    afterSnapshot: () => Effect.exit(InstructionState.preview(db, sessionID, instructions, observed)),
  }).pipe(Effect.orDie)
  // An active assistant may contain an unresolved tool call, so only preview the settled prefix.
  const unsettled = result.entries.findIndex(
    (entry) => entry.message.type === "assistant" && entry.message.time.completed === undefined,
  )
  const settled = unsettled === -1 ? result.entries : result.entries.slice(0, unsettled)
  const assembled = yield* result.extra.pipe(
    Effect.catch((error) => (error instanceof Instructions.InitializationBlocked ? error : Effect.die(error))),
  )
  return {
    initial: assembled.initial,
    messages: settled.map((entry) => entry.message),
    instructionUpdate: assembled.update,
  }
})

/**
 * The synthetic messages `load(db, sessionID, "latest")` would return, read without the rest of the transcript. Under
 * that boundary every row from the latest completed compaction on is kept, and synthetic rows carry no media.
 */
export const synthetics = Effect.fn("SessionHistory.synthetics")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
) {
  const compaction = yield* latestCompaction(db, sessionID, "latest")
  const rows = yield* db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        eq(SessionMessageTable.type, "synthetic"),
        compaction ? gte(SessionMessageTable.seq, compaction.seq) : undefined,
      ),
    )
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  return yield* Effect.forEach(rows, decodeMessageRow, { concurrency: 1 })
})

/**
 * The unfinished assistant messages `load(db, sessionID, "latest")` would return, read without the rest of the
 * transcript. Only these can hold a tool call that is still streaming or running.
 */
export const incompleteAssistants = Effect.fn("SessionHistory.incompleteAssistants")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
) {
  const compaction = yield* latestCompaction(db, sessionID, "latest")
  const rows = yield* db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        eq(SessionMessageTable.type, "assistant"),
        sql`json_extract(${SessionMessageTable.data}, '$.time.completed') is null`,
        compaction ? gte(SessionMessageTable.seq, compaction.seq) : undefined,
      ),
    )
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  return yield* decodeMessageRows(db, rows)
})

/** The id and text of the session's first user message. */
export const firstUserMessage = Effect.fn("SessionHistory.firstUserMessage")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
) {
  const row = yield* db
    .select({
      id: SessionMessageTable.id,
      text: sql<unknown>`json_extract(${SessionMessageTable.data}, '$.text')`,
    })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "user")))
    .orderBy(asc(SessionMessageTable.seq))
    .limit(1)
    .get()
    .pipe(Effect.orDie)
  return row && Schema.is(Schema.String)(row.text) ? { id: row.id, text: row.text } : undefined
})

export * as SessionHistory from "./history.js"
