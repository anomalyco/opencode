import { and, asc, between, desc, eq, gt, gte, inArray, lt, or, sql } from "drizzle-orm"
import { type MediaPart, Message } from "@opencode/ai/effect"
import { Context, Effect, Exit, Option, Schema, SchemaGetter } from "effect"
import type { Credential } from "@opencode/schema/credential"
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
import { SessionMessageTable, SessionPartTable } from "./sql.js"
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
 * (`local`), and only when the target model and its credential can replay them.
 */
export type Boundary = "latest" | "local" | { readonly ref: Model.Ref; readonly credentialID?: Credential.ID }

/**
 * Provider state (item IDs, encrypted reasoning, signatures, native windows) belongs to the account that produced it,
 * so it is withheld only when both credentials are known and differ. A record from before credentials were recorded,
 * and a request served by an environment key or an identity token, replay as they always have.
 */
export const sameCredential = (recorded: Credential.ID | undefined, current: Credential.ID | undefined) =>
  recorded === undefined || current === undefined || recorded === current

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
    message.model?.providerID === boundary.ref.providerID &&
    message.model.id === boundary.ref.id &&
    sameCredential(message.credentialID, boundary.credentialID) &&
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
                    sql`json_extract(${SessionMessageTable.data}, '$.model.providerID') = ${boundary.ref.providerID}`,
                    sql`json_extract(${SessionMessageTable.data}, '$.model.id') = ${boundary.ref.id}`,
                    // Matches `sameCredential`, so a window another credential recorded is skipped here instead of
                    // being read and rejected by `replayable`, which rereads the history once per such window.
                    boundary.credentialID === undefined
                      ? undefined
                      : or(
                          sql`json_extract(${SessionMessageTable.data}, '$.credentialID') is null`,
                          sql`json_extract(${SessionMessageTable.data}, '$.credentialID') = ${boundary.credentialID}`,
                        ),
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
 * The first row a history read up to `through` can need: the latest completed summary compaction, or the first message
 * it keeps by reference when that comes earlier. Native windows start later, so a read for any model fits inside it.
 * Undefined when no summary bounds the history, so every row is needed.
 */
export const readStart = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  through: number,
) {
  const compaction = yield* latestCompaction(db, sessionID, "local", through + 1)
  if (!compaction) return undefined
  const row = yield* db
    .select({ keepID: sql<unknown>`json_extract(${SessionMessageTable.data}, '$.metadata.keepID')` })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.seq, compaction.seq)))
    .get()
    .pipe(Effect.orDie)
  const keepID = row?.keepID
  if (!Schema.is(SessionMessage.ID)(keepID)) return compaction.seq
  const kept = yield* db
    .select({ seq: SessionMessageTable.seq })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.id, keepID)))
    .get()
    .pipe(Effect.orDie)
  return Math.min(compaction.seq, kept?.seq ?? compaction.seq)
})

/**
 * Puts each assistant row's `session_part` rows into its `data.content`, in ordinal order. Rows without parts keep
 * their inline content, so legacy rows read unchanged. A row an older build wrote inline content to after its parts
 * were split reads as the parts followed by that content, the order the projector moves them in. Runs before blob
 * hydration so media in parts restores too.
 */
export const withParts = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<MessageRow>) {
  return (yield* attachParts(db, rows, false)).rows
})

const attachParts = Effect.fnUntraced(function* (
  db: DatabaseService,
  rows: ReadonlyArray<MessageRow>,
  trackBytes: boolean,
) {
  const partBytes = new Map<SessionMessage.ID, number>()
  const assistantIDs = rows.flatMap((row) => (row.type === "assistant" ? [row.id] : []))
  if (assistantIDs.length === 0) return { rows, partBytes }
  const partsByMessage = new Map<SessionMessage.ID, Array<(typeof SessionPartTable.$inferSelect)["data"]>>()
  for (const ids of DatabaseBatch.batches(assistantIDs, 1)) {
    const partRows: ReadonlyArray<{
      readonly message_id: SessionMessage.ID
      readonly data: (typeof SessionPartTable.$inferSelect)["data"]
      readonly bytes?: number
    }> = trackBytes
      ? yield* db
          .select({
            message_id: SessionPartTable.message_id,
            data: SessionPartTable.data,
            bytes: sql<number>`length(cast(${SessionPartTable.data} as blob))`,
          })
          .from(SessionPartTable)
          .where(inArray(SessionPartTable.message_id, ids))
          .orderBy(asc(SessionPartTable.message_id), asc(SessionPartTable.ordinal))
          .all()
          .pipe(Effect.orDie)
      : yield* db
          .select({
            message_id: SessionPartTable.message_id,
            data: SessionPartTable.data,
          })
          .from(SessionPartTable)
          .where(inArray(SessionPartTable.message_id, ids))
          .orderBy(asc(SessionPartTable.message_id), asc(SessionPartTable.ordinal))
          .all()
          .pipe(Effect.orDie)
    for (const part of partRows) {
      const list = partsByMessage.get(part.message_id)
      if (list) list.push(part.data)
      else partsByMessage.set(part.message_id, [part.data])
      if (part.bytes !== undefined) partBytes.set(part.message_id, (partBytes.get(part.message_id) ?? 0) + part.bytes)
    }
  }
  if (partsByMessage.size === 0) return { rows, partBytes }
  return {
    rows: rows.map((row) => {
      const parts = partsByMessage.get(row.id)
      if (!parts) return row
      const inline = "content" in row.data ? row.data.content : undefined
      return { ...row, data: { ...row.data, content: Array.isArray(inline) ? [...parts, ...inline] : parts } }
    }),
    partBytes,
  }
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
  const stored = yield* withParts(db, rows)
  return yield* Effect.forEach(
    yield* SessionBlob.hydrate(db, stored),
    (row, index) =>
      decodeMessageRow(row).pipe(
        Effect.tap((message) => Effect.sync(() => SessionBlob.noteStored(stored[index]!.data, message))),
      ),
    { concurrency: 1 },
  )
})

/** {@link decodeMessageRows} for one row. */
export const loadMessageRow = Effect.fnUntraced(function* (
  db: DatabaseService,
  row: typeof SessionMessageTable.$inferSelect,
) {
  const [stored = row] = yield* withParts(db, [row])
  const [hydrated = stored] = yield* SessionBlob.hydrate(db, [stored])
  const message = yield* decodeMessageRow(hydrated)
  SessionBlob.noteStored(stored.data, message)
  return message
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

const messageEntries = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  boundary: Boundary,
  before?: number,
  cache?: CacheState,
  populate = true,
): Effect.fn.Return<ReadonlyArray<Entry>, MessageDecodeError> {
  // Query `main` before `PRAGMA data_version` so a deferred transaction locks in its read snapshot first.
  const compaction = yield* latestCompaction(db, sessionID, boundary, before)
  const fromSeq = compaction?.seq
  const active = cache && (populate || (cache.installed && cache.sessions.has(sessionID))) ? cache : undefined
  if (active) yield* syncCache(db, active)
  const cached = active?.sessions.get(sessionID)
  const watchSeq = cached ? yield* readWatch(db, sessionID) : undefined
  const kept = cached && watchSeq !== undefined && covers(cached, fromSeq) ? sliceKept(cached, fromSeq, watchSeq) : []
  const afterSeq = kept.at(-1)?.seq
  const loaded = yield* loadWindow(db, sessionID, fromSeq, afterSeq, kept, active !== undefined && populate)
  // A window that cannot replay leaves nothing to start from, so read from the compaction before it.
  const start = loaded.decoded[0]
  if (compaction && start && !replayable(start.message, boundary))
    return yield* messageEntries(db, sessionID, boundary, compaction.seq, cache, populate)
  const cachedRecent = cached && kept.length > 0 && cached.fromSeq === fromSeq ? cached.recent : undefined
  const withRecent = compaction
    ? yield* withRecentText(db, sessionID, loaded.decoded, cachedRecent)
    : { entries: loaded.decoded, recent: undefined }
  if (cache && populate) {
    const nextRows = loaded.added.length === 0 ? kept : [...kept, ...loaded.added]
    const keptBytes = cached && kept === cached.rows ? cached.rowBytes : kept.reduce((sum, row) => sum + row.bytes, 0)
    const rowBytes = keptBytes + loaded.addedBytes
    const limit = yield* CacheLimit
    yield* remember(db, cache, sessionID, watchSeq, limit, {
      fromSeq,
      rows: nextRows,
      rowBytes,
      recent: withRecent.recent,
    })
  }
  const entries = withRecent.entries
  // Re-expansion may cross a native checkpoint whose completion already advanced the instruction
  // epoch: the baseline supersedes the chronological updates before it. Forks seed their baseline
  // at sequence 0 but retain parent sequences, so the copied checkpoint still retires them.
  const native = entries.findLast((entry) => isNativeCompaction(entry.message))
  // The instruction baseline covers every update before its epoch. A committed revert that removes an
  // update clears the state, so the next baseline is rendered fresh and covers every surviving update.
  const epoch = (yield* InstructionState.epochStart(db, sessionID)) ?? Number.POSITIVE_INFINITY
  // Skipped native checkpoints are not textual summaries. Their original transcript remains available.
  return entries.filter(
    (entry) =>
      !(entry.message.type === "system" && native && entry.seq < native.seq) &&
      !(entry.message.type === "system" && entry.message.metadata?.notice === "instructions" && entry.seq < epoch) &&
      replayable(entry.message, boundary),
  )
})

const recentRows = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  keepID: SessionMessage.ID,
  beforeSeq: number,
) {
  const start = yield* db
    .select({ seq: SessionMessageTable.seq })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.id, keepID)))
    .get()
    .pipe(Effect.orDie)
  if (!start) return undefined
  return yield* db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        gte(SessionMessageTable.seq, start.seq),
        lt(SessionMessageTable.seq, beforeSeq),
      ),
    )
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
})

/**
 * A summary compaction references its kept messages by `metadata.keepID` instead of storing them, so
 * history rebuilds their text from the messages between that one and the compaction, in memory only (see
 * `SessionRecentText.kept`). Compactions written before the reference have none and keep the text they stored.
 */
export const recentText = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  keepID: SessionMessage.ID,
  beforeSeq: number,
  decodeRows: (
    db: DatabaseService,
    rows: ReadonlyArray<typeof SessionMessageTable.$inferSelect>,
  ) => Effect.Effect<ReadonlyArray<SessionMessage.MediaInfo>, MessageDecodeError>,
) {
  const rows = yield* recentRows(db, sessionID, keepID, beforeSeq)
  if (!rows) return undefined
  // The recent text names attachments by mime and name only, so their bytes are never read.
  const kept = yield* decodeRows(db, rows)
  return kept.map(SessionRecentText.messageToText).filter(Boolean).join("\n\n")
})

const loadRecent = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  keepID: SessionMessage.ID,
  beforeSeq: number,
) {
  const rows = yield* recentRows(db, sessionID, keepID, beforeSeq)
  if (!rows) return { text: undefined, media: [] as ReadonlyArray<MediaPart>, mediaBytes: 0 }
  const stored = yield* withParts(db, rows)
  const decoded = yield* Effect.forEach(stored, decodeStoredRow, { concurrency: 1 })
  const text = decoded.map(SessionRecentText.messageToText).filter(Boolean).join("\n\n")
  // Hydrate only assistant rows so user attachments stay refs; tool-result images with inline URIs skip blob reads.
  const assistantStored = stored.filter((row) => row.type === "assistant")
  const hydratedAssistants =
    assistantStored.length === 0 ? assistantStored : yield* SessionBlob.hydrate(db, assistantStored)
  const mediaSource =
    hydratedAssistants === assistantStored
      ? decoded
      : yield* Effect.forEach(hydratedAssistants, decodeMessageRow, { concurrency: 1 })
  const media = SessionRecentText.extractToolImages(mediaSource)
  const mediaBytes = media.reduce(
    (sum, part) => sum + (part.media.source.type === "base64" ? part.media.source.data.length : 0),
    0,
  )
  return { text, media, mediaBytes }
})

const withRecentText = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  entries: ReadonlyArray<Entry>,
  cached?: CachedRecent,
): Effect.fn.Return<
  { readonly entries: ReadonlyArray<Entry>; readonly recent: CachedRecent | undefined },
  MessageDecodeError
> {
  const first = entries[0]
  const compaction = first?.message
  if (compaction?.type !== "compaction" || compaction.status !== "completed") return { entries, recent: undefined }
  const keepID = compaction.metadata?.keepID
  if (!Schema.is(SessionMessage.ID)(keepID)) return { entries, recent: undefined }
  const hit = cached && cached.compactionID === compaction.id && cached.keepID === keepID
  const recent: CachedRecent = hit
    ? cached
    : { compactionID: compaction.id, keepID, ...(yield* loadRecent(db, sessionID, keepID, first.seq)) }
  if (recent.text === undefined) return { entries, recent }
  const metadata =
    recent.media.length > 0
      ? { ...compaction.metadata, recent: recent.text, recentMedia: recent.media }
      : { ...compaction.metadata, recent: recent.text }
  return {
    entries: [{ ...first, message: { ...compaction, metadata } }, ...entries.slice(1)],
    recent,
  }
})

// Uncached: callers such as SessionStore.context and plugins receive raw message objects directly (and may mutate them;
// bun:test's toMatchObject with expect.any even mutates frozen objects in place). Only internal runner/preview reads share the cache.
export const load = Effect.fn("SessionHistory.load")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  boundary: Boundary,
) {
  return (yield* messageEntries(db, sessionID, boundary)).map((entry) => entry.message)
})

export interface TaskInputsCursor {
  readonly before: number
  readonly after: number | undefined
}

/**
 * The user messages and automation tasks (`metadata.source === "automation"`) `load(db, sessionID, "local")` would
 * return, newest first in chronological pages of up to `2 * limit - 1` rows. Pass `next` back as `cursor` for the next
 * page; it carries the resolved local compaction boundary so compaction rows are scanned once. Queries `user` and
 * `synthetic` separately so both use `session_message_session_type_seq_idx` instead of walking assistant rows.
 */
export const taskInputs = Effect.fn("SessionHistory.taskInputs")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  limit: number,
  cursor?: TaskInputsCursor,
) {
  const after = cursor === undefined ? (yield* latestCompaction(db, sessionID, "local"))?.seq : cursor.after
  const before = cursor?.before
  const users = yield* db
    .select()
    .from(SessionMessageTable)
    .where(
      and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "user"), seqRange(after, before)),
    )
    .orderBy(desc(SessionMessageTable.seq))
    .limit(limit)
    .all()
    .pipe(Effect.orDie)
  // On a full user page, bound synthetics to the oldest user row so non-automation synthetics are not re-scanned later.
  const oldestUser = users.length === limit ? users.at(-1)?.seq : undefined
  const synthetics = yield* db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        eq(SessionMessageTable.type, "synthetic"),
        sql`json_extract(${SessionMessageTable.data}, '$.metadata.source') = 'automation'`,
        seqRange(oldestUser ?? after, before),
      ),
    )
    .orderBy(desc(SessionMessageTable.seq))
    .limit(limit)
    .all()
    .pipe(Effect.orDie)
  // A full synthetic page may leave older automation rows above `oldestUser`; stop at `oldestSynth` to leave no gap.
  const oldestSynth = synthetics.length === limit ? synthetics.at(-1)?.seq : undefined
  const keptUsers = oldestSynth === undefined ? users : users.filter((row) => row.seq >= oldestSynth)
  const page = [...keptUsers, ...synthetics].sort((a, b) => a.seq - b.seq)
  const messages = yield* decodeMessageRows(db, page)
  const floor = oldestSynth ?? oldestUser
  return { messages, next: floor === undefined ? undefined : { before: floor, after } }
})

// Without `sqlite_stat1`, SQLite picks the unique `(session_id, seq)` index for `seq >= ? AND seq < ?` and walks
// intervening assistant rows; `BETWEEN` keeps both-bounded queries on `session_message_session_type_seq_idx`.
const seqRange = (after: number | undefined, before: number | undefined) => {
  if (after !== undefined && before !== undefined) return between(SessionMessageTable.seq, after, before - 1)
  if (after !== undefined) return gte(SessionMessageTable.seq, after)
  if (before !== undefined) return lt(SessionMessageTable.seq, before)
  return undefined
}

/** Message-only replay skips loading and rendering the instruction baseline. */
export const entriesForRunner = Effect.fn("SessionHistory.entriesForRunner")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  instructions: Instructions.List | undefined,
  boundary: Boundary,
) {
  return yield* withCache(db, sessionID, true, (cache) =>
    Effect.gen(function* () {
      const messages = yield* messageEntries(db, sessionID, boundary, undefined, cache)
      return {
        initial: instructions ? yield* InstructionState.initial(db, sessionID, instructions) : [],
        entries: messages,
      }
    }),
  ).pipe(Effect.orDie)
})

export const preview = Effect.fn("SessionHistory.preview")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  instructions: Instructions.List,
  boundary: Boundary,
) {
  const observed = yield* Instructions.read(instructions)
  // Read-only cache access: preview can run on idle sessions (e.g. session.generate), which must not retain history.
  return yield* withCache(db, sessionID, false, (cache) =>
    Effect.gen(function* () {
      const messages = yield* messageEntries(db, sessionID, boundary, undefined, cache, false)
      // An active assistant may contain an unresolved tool call, so only preview the settled prefix.
      const unsettled = messages.findIndex(
        (entry) => entry.message.type === "assistant" && entry.message.time.completed === undefined,
      )
      const settled = unsettled === -1 ? messages : messages.slice(0, unsettled)
      const assembled = yield* InstructionState.preview(db, sessionID, instructions, observed)
      return {
        initial: assembled.initial,
        messages: settled.map((entry) => entry.message),
        messageSeqs: new Map<string, number>(settled.map((entry) => [entry.message.id, entry.seq])),
        instructionUpdate: assembled.update,
      }
    }),
  ).pipe(Effect.catch((error) => (error instanceof Instructions.InitializationBlocked ? error : Effect.die(error))))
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

/** The latest completed compaction, only if no assistant message has followed it. */
export const compactionBeforeStep = Effect.fn("SessionHistory.compactionBeforeStep")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
) {
  const row = yield* db
    .select({ id: SessionMessageTable.id, type: SessionMessageTable.type })
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        or(
          eq(SessionMessageTable.type, "assistant"),
          and(
            eq(SessionMessageTable.type, "compaction"),
            sql`json_extract(${SessionMessageTable.data}, '$.status') = 'completed'`,
          ),
        ),
      ),
    )
    .orderBy(desc(SessionMessageTable.seq))
    .limit(1)
    .get()
    .pipe(Effect.orDie)
  return row?.type === "compaction" ? row.id : undefined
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

/**
 * Maximum stored JSON bytes of decoded history kept per database connection (most recently used last).
 * Matches `SessionBlob`'s 64 MiB cap; rows with `media:` refs stay unhydrated here so their bytes are not double-counted.
 */
export const CACHE_LIMIT = 64 * 1024 * 1024

/** Overrides {@link CACHE_LIMIT} for the current fiber, primarily so tests can exercise eviction with small rows. */
export const CacheLimit = Context.Reference<number>("@opencode/SessionHistory/CacheLimit", {
  defaultValue: () => CACHE_LIMIT,
})

/** Drops a session's cached decoded history (called when a runner drain exits) so idle sessions retain nothing. */
export const evict = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  const cache = caches.get(db.$client)
  if (!cache || !cache.sessions.has(sessionID)) return
  dropSession(cache, sessionID)
  if (!cache.installed) return
  yield* db.run(sql`DELETE FROM session_history_watch WHERE session_id = ${sessionID}`).pipe(Effect.ignore)
})

// Rough per-message JS object overhead (measured ~880 B/row for small assistant+tool rows in JSC) so many tiny rows
// still count meaningfully against CACHE_LIMIT.
const ROW_OVERHEAD = 1024

type MessageRow = typeof SessionMessageTable.$inferSelect
type Entry = { readonly seq: number; readonly message: SessionMessage.Info }

// Rows carrying `media:` refs keep their small stored form so every read re-hydrates against the current
// `BlobStore` and `blob_v2` rows (whose bytes `SessionBlob` already caches).
type CachedRow =
  | { readonly seq: number; readonly bytes: number; readonly message: SessionMessage.Info; readonly stored?: undefined }
  | { readonly seq: number; readonly bytes: number; readonly stored: MessageRow; readonly message?: undefined }

interface CachedRecent {
  readonly compactionID: SessionMessage.ID
  readonly keepID: SessionMessage.ID
  readonly text: string | undefined
  readonly media: ReadonlyArray<MediaPart>
  readonly mediaBytes: number
}

interface CachedSession {
  readonly fromSeq: number | undefined
  readonly lastSeq: number
  readonly rows: ReadonlyArray<CachedRow>
  readonly rowBytes: number
  readonly recent: CachedRecent | undefined
  readonly bytes: number
}

interface CacheState {
  installed: boolean
  dataVersion: number | undefined
  bytes: number
  /** Most recently used last. */
  readonly sessions: Map<SessionSchema.ID, CachedSession>
}

// Keyed by the underlying SqlClient so separate databases (tests, workerd isolates) never share state and
// closing/GCing a database frees its cached history.
const caches = new WeakMap<object, CacheState>()

// Connection-local TEMP table and triggers keep a clean-through `seq` watermark per cached session without
// touching the on-disk schema or `sqlite_master`. They catch every same-connection write, including direct SQL,
// `ON DELETE CASCADE`, and rollbacks (because `temp` rolls back with the transaction). Appends and edits strictly
// above the watermark do not write to `session_history_watch`. Cross-connection writes are caught by `PRAGMA data_version`.
const WATCH_DDL = [
  `CREATE TEMP TABLE IF NOT EXISTS session_history_watch (
    session_id TEXT PRIMARY KEY,
    seq INTEGER NOT NULL
  )`,
  `CREATE TEMP TRIGGER IF NOT EXISTS session_history_msg_insert
   AFTER INSERT ON main.session_message
   WHEN NEW.seq <= (SELECT seq FROM session_history_watch WHERE session_id = NEW.session_id)
   BEGIN
     UPDATE session_history_watch SET seq = NEW.seq - 1 WHERE session_id = NEW.session_id;
   END`,
  `CREATE TEMP TRIGGER IF NOT EXISTS session_history_msg_update
   AFTER UPDATE ON main.session_message
   WHEN min(OLD.seq, NEW.seq) <= (SELECT seq FROM session_history_watch WHERE session_id = OLD.session_id)
     OR OLD.session_id != NEW.session_id
   BEGIN
     UPDATE session_history_watch SET seq = min(seq, OLD.seq - 1) WHERE session_id = OLD.session_id;
     UPDATE session_history_watch SET seq = min(seq, NEW.seq - 1) WHERE session_id = NEW.session_id;
   END`,
  `CREATE TEMP TRIGGER IF NOT EXISTS session_history_msg_delete
   AFTER DELETE ON main.session_message
   WHEN OLD.seq <= (SELECT seq FROM session_history_watch WHERE session_id = OLD.session_id)
   BEGIN
     UPDATE session_history_watch SET seq = OLD.seq - 1 WHERE session_id = OLD.session_id;
   END`,
  `CREATE TEMP TRIGGER IF NOT EXISTS session_history_part_insert
   AFTER INSERT ON main.session_part
   WHEN EXISTS (SELECT 1 FROM session_history_watch WHERE session_id = NEW.session_id)
   BEGIN
     UPDATE session_history_watch
     SET seq = min(seq, coalesce((SELECT m.seq - 1 FROM main.session_message m WHERE m.id = NEW.message_id), -1))
     WHERE session_id = NEW.session_id
       AND seq >= coalesce((SELECT m.seq FROM main.session_message m WHERE m.id = NEW.message_id), 0);
   END`,
  `CREATE TEMP TRIGGER IF NOT EXISTS session_history_part_update
   AFTER UPDATE ON main.session_part
   WHEN EXISTS (SELECT 1 FROM session_history_watch WHERE session_id = OLD.session_id)
     OR (OLD.session_id != NEW.session_id AND EXISTS (SELECT 1 FROM session_history_watch WHERE session_id = NEW.session_id))
   BEGIN
     UPDATE session_history_watch
     SET seq = min(seq, coalesce((SELECT m.seq - 1 FROM main.session_message m WHERE m.id = OLD.message_id), -1))
     WHERE session_id = OLD.session_id
       AND seq >= coalesce((SELECT m.seq FROM main.session_message m WHERE m.id = OLD.message_id), 0);
     UPDATE session_history_watch
     SET seq = min(seq, coalesce((SELECT m.seq - 1 FROM main.session_message m WHERE m.id = NEW.message_id), -1))
     WHERE (OLD.message_id != NEW.message_id OR OLD.session_id != NEW.session_id)
       AND session_id = NEW.session_id
       AND seq >= coalesce((SELECT m.seq FROM main.session_message m WHERE m.id = NEW.message_id), 0);
   END`,
  `CREATE TEMP TRIGGER IF NOT EXISTS session_history_part_delete
   AFTER DELETE ON main.session_part
   WHEN EXISTS (SELECT 1 FROM session_history_watch WHERE session_id = OLD.session_id)
   BEGIN
     UPDATE session_history_watch
     SET seq = min(seq, coalesce((SELECT m.seq - 1 FROM main.session_message m WHERE m.id = OLD.message_id), -1))
     WHERE session_id = OLD.session_id
       AND seq >= coalesce((SELECT m.seq FROM main.session_message m WHERE m.id = OLD.message_id), 0);
   END`,
]

function cacheFor(db: DatabaseService): CacheState {
  const existing = caches.get(db.$client)
  if (existing) return existing
  const created: CacheState = { installed: false, dataVersion: undefined, bytes: 0, sessions: new Map() }
  caches.set(db.$client, created)
  return created
}

function clearCache(cache: CacheState) {
  cache.sessions.clear()
  cache.bytes = 0
}

function dropSession(cache: CacheState, sessionID: SessionSchema.ID) {
  const existing = cache.sessions.get(sessionID)
  if (!existing) return
  cache.sessions.delete(sessionID)
  cache.bytes -= existing.bytes
}

const inTransaction = (db: DatabaseService) =>
  Effect.withFiber((fiber) =>
    Effect.succeed(Option.isSome(Context.getOption(fiber.context, db.$client.transactionService))),
  )

// Only top-level reads on SQLite clients that support TEMP DDL and PRAGMAs use the cache; nested callers may see
// uncommitted writes that later roll back, and Durable Object SQLite rejects PRAGMAs. Deferred transactions keep
// reads off `main`'s write lock while still serializing on the client's connection semaphore.
const withCache = Effect.fnUntraced(function* <A, E, R>(
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  populate: boolean,
  run: (cache: CacheState | undefined) => Effect.Effect<A, E, R>,
) {
  const cache =
    !EffectDrizzleSqlite.managesTransactionsNatively(db.$client) && !(yield* inTransaction(db))
      ? populate
        ? cacheFor(db)
        : caches.get(db.$client)
      : undefined
  let snapshot: { readonly installed: boolean; readonly dataVersion: number | undefined } | undefined
  const rollback = () => {
    if (!cache || !snapshot) return
    const taken = snapshot
    snapshot = undefined
    // The transaction rolled back, so any TEMP DDL or watch update it ran was undone.
    if (!taken.installed) {
      cache.installed = false
      clearCache(cache)
      cache.dataVersion = undefined
      return
    }
    if (cache.dataVersion !== taken.dataVersion) {
      clearCache(cache)
      cache.dataVersion = undefined
      return
    }
    dropSession(cache, sessionID)
  }
  return yield* db
    .transaction(
      () => {
        if (cache) snapshot = { installed: cache.installed, dataVersion: cache.dataVersion }
        return run(cache).pipe(
          Effect.onExit((exit) =>
            Effect.sync(() => {
              if (Exit.isFailure(exit)) rollback()
            }),
          ),
        )
      },
      { behavior: "deferred" },
    )
    .pipe(
      Effect.onExit((exit) =>
        Effect.sync(() => {
          if (Exit.isFailure(exit)) rollback()
        }),
      ),
    )
})

const syncCache = Effect.fnUntraced(function* (db: DatabaseService, cache: CacheState) {
  const wasInstalled = cache.installed
  if (!wasInstalled) {
    for (const statement of WATCH_DDL) yield* db.run(statement).pipe(Effect.orDie)
    cache.installed = true
  }
  const version = (yield* db.get<{ data_version: number }>(sql`PRAGMA data_version`).pipe(Effect.orDie))?.data_version
  if (version !== undefined && cache.dataVersion === version) return
  clearCache(cache)
  if (wasInstalled) yield* db.run(sql`DELETE FROM session_history_watch`).pipe(Effect.orDie)
  cache.dataVersion = version
})

const readWatch = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  const row = yield* db
    .get<{ seq: number }>(sql`SELECT seq FROM session_history_watch WHERE session_id = ${sessionID}`)
    .pipe(Effect.orDie)
  return row?.seq
})

const covers = (cached: CachedSession, fromSeq: number | undefined) =>
  cached.fromSeq === undefined || (fromSeq !== undefined && cached.fromSeq <= fromSeq)

const sliceKept = (cached: CachedSession, fromSeq: number | undefined, watchSeq: number): ReadonlyArray<CachedRow> => {
  const cleanSeq = Math.min(watchSeq, cached.lastSeq)
  if (cached.fromSeq === fromSeq && cleanSeq === cached.lastSeq) return cached.rows
  return cached.rows.filter((row) => row.seq <= cleanSeq && (fromSeq === undefined || row.seq >= fromSeq))
}

const loadWindow = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  fromSeq: number | undefined,
  afterSeq: number | undefined,
  kept: ReadonlyArray<CachedRow>,
  trackBytes: boolean,
): Effect.fn.Return<
  {
    readonly decoded: ReadonlyArray<Entry>
    readonly added: ReadonlyArray<CachedRow>
    readonly addedBytes: number
  },
  MessageDecodeError
> {
  const where = and(
    eq(SessionMessageTable.session_id, sessionID),
    afterSeq !== undefined
      ? gt(SessionMessageTable.seq, afterSeq)
      : fromSeq !== undefined
        ? gte(SessionMessageTable.seq, fromSeq)
        : undefined,
  )
  const raw: ReadonlyArray<MessageRow & { readonly bytes?: number }> = trackBytes
    ? yield* db
        .select({
          id: SessionMessageTable.id,
          session_id: SessionMessageTable.session_id,
          type: SessionMessageTable.type,
          seq: SessionMessageTable.seq,
          time_created: SessionMessageTable.time_created,
          time_updated: SessionMessageTable.time_updated,
          data: SessionMessageTable.data,
          bytes: sql<number>`length(cast(${SessionMessageTable.data} as blob))`,
        })
        .from(SessionMessageTable)
        .where(where)
        .orderBy(asc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie)
    : yield* db
        .select()
        .from(SessionMessageTable)
        .where(where)
        .orderBy(asc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie)

  const attached =
    raw.length === 0
      ? { rows: [] as ReadonlyArray<MessageRow>, partBytes: new Map<SessionMessage.ID, number>() }
      : yield* attachParts(db, raw, trackBytes)
  const refIndices: Array<number> = []
  const pending: Array<MessageRow> = []
  for (let i = 0; i < kept.length; i++) {
    const row = kept[i]!
    if (row.stored === undefined) continue
    refIndices.push(i)
    pending.push(row.stored)
  }
  const refCount = pending.length
  for (const row of attached.rows) pending.push(row)

  if (pending.length === 0) {
    return {
      decoded: kept.map((row) => ({ seq: row.seq, message: row.message! })),
      added: [],
      addedBytes: 0,
    }
  }

  const hydrated = yield* SessionBlob.hydrate(db, pending)
  const fresh = yield* Effect.forEach(
    hydrated,
    (row, index) =>
      decodeMessageRow(row).pipe(
        Effect.map((message) => {
          SessionBlob.noteStored(pending[index]!.data, message)
          return message
        }),
      ),
    { concurrency: 1 },
  )

  const decoded: Array<Entry> = new Array(kept.length + attached.rows.length)
  for (let i = 0; i < kept.length; i++) {
    const row = kept[i]!
    if (row.message !== undefined) decoded[i] = { seq: row.seq, message: row.message }
  }
  for (let i = 0; i < refCount; i++) {
    const at = refIndices[i]!
    decoded[at] = { seq: kept[at]!.seq, message: fresh[i]! }
  }

  const added: Array<CachedRow> = []
  let addedBytes = 0
  for (let i = 0; i < attached.rows.length; i++) {
    const stored = attached.rows[i]!
    const message = fresh[refCount + i]!
    decoded[kept.length + i] = { seq: stored.seq, message }
    if (!trackBytes) continue
    const bytes = (raw[i]!.bytes ?? 0) + (attached.partBytes.get(stored.id) ?? 0) + ROW_OVERHEAD
    addedBytes += bytes
    added.push(
      hydrated[refCount + i] === stored ? { seq: stored.seq, bytes, message } : { seq: stored.seq, bytes, stored },
    )
  }
  return { decoded, added, addedBytes }
})

const remember = Effect.fnUntraced(function* (
  db: DatabaseService,
  cache: CacheState,
  sessionID: SessionSchema.ID,
  watchSeq: number | undefined,
  limit: number,
  next: {
    readonly fromSeq: number | undefined
    readonly rows: ReadonlyArray<CachedRow>
    readonly rowBytes: number
    readonly recent: CachedRecent | undefined
  },
) {
  const bytes = next.rowBytes + (next.recent?.text?.length ?? 0) + (next.recent?.mediaBytes ?? 0)
  const last = next.rows.at(-1)
  dropSession(cache, sessionID)
  if (!last || bytes > limit) {
    if (watchSeq !== undefined) {
      yield* db.run(sql`DELETE FROM session_history_watch WHERE session_id = ${sessionID}`).pipe(Effect.orDie)
    }
    return
  }
  cache.sessions.set(sessionID, {
    fromSeq: next.fromSeq,
    lastSeq: last.seq,
    rows: next.rows,
    rowBytes: next.rowBytes,
    recent: next.recent,
    bytes,
  })
  cache.bytes += bytes

  const evicted: Array<SessionSchema.ID> = []
  for (const [oldest, entry] of cache.sessions) {
    if (cache.bytes <= limit) break
    cache.sessions.delete(oldest)
    cache.bytes -= entry.bytes
    evicted.push(oldest)
  }
  if (watchSeq !== last.seq) {
    yield* db
      .run(
        sql`INSERT INTO session_history_watch (session_id, seq) VALUES (${sessionID}, ${last.seq})
            ON CONFLICT(session_id) DO UPDATE SET seq = excluded.seq`,
      )
      .pipe(Effect.orDie)
  }
  for (const batch of DatabaseBatch.batches(evicted, 1)) {
    yield* db
      .run(
        sql`DELETE FROM session_history_watch WHERE session_id IN (${sql.join(
          batch.map((id) => sql`${id}`),
          sql`, `,
        )})`,
      )
      .pipe(Effect.orDie)
  }
})

export * as SessionHistory from "./history.js"
