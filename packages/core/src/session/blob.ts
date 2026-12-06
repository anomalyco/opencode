export * as SessionBlob from "./blob.js"

import { createHash } from "node:crypto"
import { and, eq, exists, gte, inArray, notExists, type SQL, sql } from "drizzle-orm"
import { Cause, Context, Effect, Option, Schema } from "effect"
import { map } from "effect/Array"
import type { Attachment, FileAttachment } from "@opencode/schema/prompt"
import type { Tool } from "@opencode/schema/tool"
import { DatabaseBatch } from "../database/batch.js"
import type { Database } from "../database/database.js"
import { Flag } from "../flag.js"
import type { Instance } from "../instance/service.js"
import type { SessionMessage } from "./message.js"
import type { SessionSchema } from "./schema.js"
import { BlobRefTable, BlobTable, SessionInboxTable, SessionMessageTable } from "./sql.js"
import { SessionStored } from "./stored.js"

type DatabaseService = Database.Interface["db"]
type MessageRow = typeof SessionMessageTable.$inferSelect
type InboxRow = typeof SessionInboxTable.$inferSelect
type Part = Extract<MessageRow["data"], { readonly content: unknown }>["content"][number]
/** Base64 bytes by blob hash. */
type Blobs = ReadonlyMap<string, string>

const isFileRef = Schema.is(SessionStored.FileRef)
const isToolFileRef = Schema.is(SessionStored.ToolFileRef)

const toolItems = (part: Part): ReadonlyArray<Tool.Content> =>
  part.type === "tool" && (part.state.status === "completed" || part.state.status === "error")
    ? (part.state.content ?? [])
    : []

/** A stored row, one `session_part` row, or the `session_part` rows of one assistant message. */
type Refs = MessageRow["data"] | InboxRow["payload"] | Part | { readonly content: ReadonlyArray<Part> }

function collect(data: Refs, hashes: Set<string>) {
  if ("files" in data)
    for (const file of data.files ?? []) if (isFileRef(file)) hashes.add(SessionStored.refHash(file.uri))
  // A corrupt row's non-array content is left for decoding to reject.
  if ("content" in data && Array.isArray(data.content))
    for (const part of data.content)
      for (const item of toolItems(part)) if (isToolFileRef(item)) hashes.add(SessionStored.refHash(item.uri))
  if ("type" in data && data.type === "tool")
    for (const item of toolItems(data)) if (isToolFileRef(item)) hashes.add(SessionStored.refHash(item.uri))
}

/** A ref whose blob is gone reads as this text, so clients and the model never see a bare ref. */
const unavailable = (mime: string, name?: string) =>
  `[media unavailable: ${name === undefined ? mime : `${name} (${mime})`}]`

function unavailableFile(file: SessionStored.FileRef): FileAttachment {
  const { uri: _, ...rest } = file
  return { ...rest, data: Buffer.from(unavailable(file.mime, file.name)).toString("base64"), mime: "text/plain" }
}

const unavailableToolItem = (item: Tool.Content & { readonly type: "file" }): Tool.Content => ({
  type: "text",
  text: unavailable(item.mime, item.name),
})

function inlineFile(file: SessionStored.File, blobs: Blobs): SessionStored.File {
  if (!isFileRef(file)) return file
  const data = blobs.get(SessionStored.refHash(file.uri))
  if (data === undefined) return unavailableFile(file)
  const { uri: _, ...rest } = file
  return { ...rest, data }
}

function inlineToolItem(item: Tool.Content, blobs: Blobs): Tool.Content {
  if (!isToolFileRef(item)) return item
  const data = blobs.get(SessionStored.refHash(item.uri))
  if (data === undefined) return unavailableToolItem(item)
  return { ...item, uri: `data:${item.mime};base64,${data}` }
}

/** Rewrites the ref files in a message row, returning the row itself when it names none. */
function rewriteMessage(
  row: MessageRow,
  file: (file: SessionStored.File) => SessionStored.File,
  item: (item: Tool.Content) => Tool.Content,
): MessageRow {
  const data = row.data
  if ("files" in data && data.files?.some(isFileRef)) return { ...row, data: { ...data, files: data.files.map(file) } }
  if ("content" in data && data.content.some((part) => toolItems(part).some(isToolFileRef)))
    return {
      ...row,
      data: {
        ...data,
        content: data.content.map((part): Part => {
          if (part.type !== "tool" || (part.state.status !== "completed" && part.state.status !== "error")) return part
          const content = part.state.content
          if (!content?.some(isToolFileRef)) return part
          return { ...part, state: { ...part.state, content: map(content, item) } }
        }),
      },
    }
  return row
}

function rewriteInbox(row: InboxRow, file: (file: SessionStored.File) => SessionStored.File): InboxRow {
  const payload = row.payload
  if (!("files" in payload) || !payload.files?.some(isFileRef)) return row
  return { ...row, payload: { ...payload, files: payload.files.map(file) } }
}

const MAX_BASE64_CACHE_BYTES = 64 * 1024 * 1024

class Base64Lru {
  private readonly entries = new Map<string, string>()
  private bytes = 0

  get(hash: string) {
    const value = this.entries.get(hash)
    if (value === undefined) return undefined
    this.entries.delete(hash)
    this.entries.set(hash, value)
    return value
  }

  set(hash: string, value: string) {
    this.delete(hash)
    if (value.length > MAX_BASE64_CACHE_BYTES) return
    while (this.bytes + value.length > MAX_BASE64_CACHE_BYTES) {
      const oldest = this.entries.keys().next()
      if (oldest.done) break
      this.delete(oldest.value)
    }
    this.entries.set(hash, value)
    this.bytes += value.length
  }

  delete(hash: string) {
    const existing = this.entries.get(hash)
    if (existing === undefined) return
    this.entries.delete(hash)
    this.bytes -= existing.length
  }
}

const blobCaches = new WeakMap<object, Base64Lru>()

function base64Cache(db: DatabaseService) {
  const existing = blobCaches.get(db.session)
  if (existing) return existing
  const created = new Base64Lru()
  blobCaches.set(db.session, created)
  return created
}

/** Raw blob rows read inside a snapshot before base64 encoding runs outside the transaction. */
export interface PendingMessageBlobs {
  readonly cached: Map<string, string>
  readonly raw: ReadonlyArray<{ readonly hash: string; readonly data: Uint8Array }>
}

const fetchBlobs = Effect.fnUntraced(function* (db: DatabaseService, hashes: ReadonlySet<string>) {
  const cache = base64Cache(db)
  const cachedHits = new Map<string, string>()
  const missing: Array<string> = []
  for (const hash of hashes) {
    const hit = cache.get(hash)
    if (hit !== undefined) {
      cachedHits.set(hash, hit)
      continue
    }
    missing.push(hash)
  }

  const cached = new Map<string, string>()
  if (cachedHits.size > 0) {
    // Primary-key covering check confirms cached hashes still exist in this database without reading payload pages.
    for (const batch of DatabaseBatch.batches([...cachedHits.keys()], 1)) {
      const present = yield* db
        .select({ hash: BlobTable.hash })
        .from(BlobTable)
        .where(inArray(BlobTable.hash, batch))
        .all()
        .pipe(Effect.orDie)
      const presentSet = new Set(present.map((row) => row.hash))
      for (const hash of batch) {
        if (presentSet.has(hash)) {
          const hit = cachedHits.get(hash)
          if (hit !== undefined) cached.set(hash, hit)
          continue
        }
        cache.delete(hash)
      }
    }
  }

  const raw: Array<{ readonly hash: string; readonly data: Uint8Array }> = []
  for (const batch of DatabaseBatch.batches(missing, 1)) {
    const found = yield* db
      .select({ hash: BlobTable.hash, data: BlobTable.data })
      .from(BlobTable)
      .where(inArray(BlobTable.hash, batch))
      .all()
      .pipe(Effect.orDie)
    for (const blob of found) raw.push(blob)
  }

  return { cached, raw } satisfies PendingMessageBlobs
})

function resolveBlobs(db: DatabaseService, pending: PendingMessageBlobs, cacheable = true): Blobs {
  if (pending.raw.length === 0) return pending.cached
  const cache = cacheable ? base64Cache(db) : undefined
  for (const blob of pending.raw) {
    const base64 = view(blob.data).toString("base64")
    cache?.set(blob.hash, base64)
    pending.cached.set(blob.hash, base64)
  }
  return pending.cached
}

const view = (data: Uint8Array) =>
  Buffer.isBuffer(data) ? data : Buffer.from(data.buffer, data.byteOffset, data.byteLength)

/** Collects blob hashes referenced by a single message row. */
export function rowHashes(row: MessageRow): ReadonlySet<string> {
  const hashes = new Set<string>()
  collect(row.data, hashes)
  return hashes
}

/** Counts how many of the given blob hashes currently exist in `blob`. */
export const countExisting = Effect.fnUntraced(function* (db: DatabaseService, hashes: ReadonlyArray<string>) {
  if (hashes.length === 0) return 0
  let total = 0
  for (const batch of DatabaseBatch.batches(hashes, 1)) {
    const row = yield* db
      .select({ count: sql<number>`count(*)` })
      .from(BlobTable)
      .where(inArray(BlobTable.hash, batch))
      .get()
      .pipe(Effect.orDie)
    total += row?.count ?? 0
  }
  return total
})

/** Reads raw uncached blobs and verifies cached blob existence for `session_message` rows. */
export const fetchMessageBlobs = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<MessageRow>) {
  const hashes = new Set<string>()
  for (const row of rows) collect(row.data, hashes)
  if (hashes.size === 0) return undefined
  return yield* fetchBlobs(db, hashes)
})

/** Base64-encodes pending blobs (populating the per-database LRU cache) and rewrites refs in `rows`. */
export function applyMessageBlobs(
  db: DatabaseService,
  rows: ReadonlyArray<MessageRow>,
  pending: PendingMessageBlobs | undefined,
  cacheable = true,
) {
  if (!pending) return rows
  const blobs = resolveBlobs(db, pending, cacheable)
  return rows.map((row) =>
    rewriteMessage(
      row,
      (file) => inlineFile(file, blobs),
      (item) => inlineToolItem(item, blobs),
    ),
  )
}

/** Restores inline media for the refs in `session_message` rows. Rows without refs are returned untouched. */
export const hydrate = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<MessageRow>) {
  return applyMessageBlobs(db, rows, yield* fetchMessageBlobs(db, rows))
})

/** Restores inline media for the refs in `session_inbox` rows. Rows without refs are returned untouched. */
export const hydrateInbox = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<InboxRow>) {
  const hashes = new Set<string>()
  for (const row of rows) collect(row.payload, hashes)
  if (hashes.size === 0) return rows
  const blobs = resolveBlobs(db, yield* fetchBlobs(db, hashes))
  return rows.map((row) => rewriteInbox(row, (file) => inlineFile(file, blobs)))
})

/** What a client that fetches bytes itself learns about a blob. */
export interface Meta {
  readonly bytes: number
  readonly width: number | null
  readonly height: number | null
}

/**
 * For clients that fetch media themselves: refs stay in `rows`, except those whose blob is gone or not referenced (the media route only serves referenced blobs), which become the
 * same unavailable placeholder {@link hydrate} gives. Returns the size and dimensions of every blob still named.
 */
export const keepRefs = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<MessageRow>) {
  const hashes = new Set<string>()
  for (const row of rows) collect(row.data, hashes)
  if (hashes.size === 0) return { rows, meta: new Map<string, Meta>() }
  const meta = yield* loadMeta(db, hashes)
  return { rows: rows.map((row) => rewriteMessage(row, keepFile(meta), keepToolItem(meta))), meta }
})

/** {@link keepRefs} for inbox rows. */
export const keepInboxRefs = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<InboxRow>) {
  const hashes = new Set<string>()
  for (const row of rows) collect(row.payload, hashes)
  if (hashes.size === 0) return { rows, meta: new Map<string, Meta>() }
  const meta = yield* loadMeta(db, hashes)
  return { rows: rows.map((row) => rewriteInbox(row, keepFile(meta))), meta }
})

const loadMeta = Effect.fnUntraced(function* (db: DatabaseService, hashes: ReadonlySet<string>) {
  const meta = new Map<string, Meta>()
  for (const batch of DatabaseBatch.batches([...hashes], 1)) {
    const found = yield* db
      .select({ hash: BlobTable.hash, bytes: BlobTable.bytes, width: BlobTable.width, height: BlobTable.height })
      .from(BlobTable)
      .where(
        and(
          inArray(BlobTable.hash, batch),
          exists(
            db
              .select({ one: sql`1` })
              .from(BlobRefTable)
              .where(eq(BlobRefTable.hash, BlobTable.hash)),
          ),
        ),
      )
      .all()
      .pipe(Effect.orDie)
    for (const { hash, ...rest } of found) meta.set(hash, rest)
  }
  return meta
})

const keepFile =
  (meta: ReadonlyMap<string, Meta>) =>
  (file: SessionStored.File): SessionStored.File =>
    isFileRef(file) && !meta.has(SessionStored.refHash(file.uri)) ? unavailableFile(file) : file

const keepToolItem =
  (meta: ReadonlyMap<string, Meta>) =>
  (item: Tool.Content): Tool.Content =>
    isToolFileRef(item) && !meta.has(SessionStored.refHash(item.uri)) ? unavailableToolItem(item) : item

/** Adds each kept ref's blob size and dimensions to files decoded from {@link keepRefs} or {@link keepInboxRefs}. */
export function describe(files: ReadonlyArray<Attachment>, meta: ReadonlyMap<string, Meta>): Attachment[] {
  return files.map((file) => {
    if (!("uri" in file)) return file
    const blob = meta.get(SessionStored.refHash(file.uri))
    if (!blob) return file
    return {
      ...file,
      bytes: blob.bytes,
      ...(blob.width === null ? {} : { width: blob.width }),
      ...(blob.height === null ? {} : { height: blob.height }),
    }
  })
}

/**
 * One blob's type and bytes, for the experimental media route and `media:` prompt attachments. Only a blob some
 * message or inbox item still references is readable; an unreferenced one awaiting its sweep reads as missing.
 */
export const read = Effect.fnUntraced(function* (db: DatabaseService, hash: string) {
  const blob = yield* db
    .select({ mime: BlobTable.mime, data: BlobTable.data })
    .from(BlobTable)
    .where(
      and(
        eq(BlobTable.hash, hash),
        exists(
          db
            .select({ one: sql`1` })
            .from(BlobRefTable)
            .where(eq(BlobRefTable.hash, BlobTable.hash)),
        ),
      ),
    )
    .get()
    .pipe(Effect.orDie)
  return blob && { mime: blob.mime, data: view(blob.data) }
})

/** A blob's hash is the lowercase hex SHA-256 of its raw bytes. */
export const hashBytes = (raw: Uint8Array) => createHash("sha256").update(raw).digest("hex")

/** The row a ref keeps its blob alive for: a message at its `seq`, or a pending inbox row at its `enqueued_seq`. */
export interface Owner {
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID
  readonly seq: number
}

/** Blobs taken out of one row, by hash. */
type Pending = Map<string, typeof BlobTable.$inferInsert>
type AssistantPart = SessionMessage.Assistant["content"][number]

/** Reads the `media_blob` flag from the Flag.Service in scope on every call; without one, it is off. */
export const enabled = Effect.gen(function* () {
  const flag = yield* Effect.serviceOption(Flag.Service)
  if (Option.isNone(flag)) return false
  return yield* flag.value.enabled("media_blob")
})

/**
 * {@link Flag.enabled} for `media_blob` as `session`'s location configures it, where its media is written. Off when
 * that location can't boot or load its config, which surfaces as defects too, so a broken location never fails the caller.
 */
export const enabledFor = (instances: Instance.Interface, session: SessionSchema.Info): Effect.Effect<boolean> =>
  Flag.enabled("media_blob").pipe(
    instances.provide(session),
    Effect.catchCause((cause) =>
      Cause.hasInterrupts(cause)
        ? Effect.failCause(Cause.fromReasons<never>(cause.reasons.filter(Cause.isInterruptReason)))
        : Effect.logWarning("could not resolve experimental.media_blob; keeping media inline", { cause }).pipe(
            Effect.as(false),
          ),
    ),
  )

/**
 * Whether a fork's projection stores the child's copied media as blobs. `Session.fork` sets it from the parent's
 * location; the projection ignores the caller's own config, and a replayed fork without it copies media inline.
 */
export const ForkMedia = Context.Reference<boolean>("@opencode/SessionBlob/ForkMedia", { defaultValue: () => false })

const DATA_URI = /^data:[^,]*;base64,(.*)$/s

function take(pending: Pending, raw: Buffer, mime: string) {
  const hash = hashBytes(raw)
  if (!pending.has(hash)) pending.set(hash, { hash, mime, bytes: raw.byteLength, data: raw })
  return SessionStored.ref(hash)
}

function fileRef(pending: Pending, file: SessionStored.File): SessionStored.File {
  if (isFileRef(file)) return file
  const { data, ...rest } = file
  return { ...rest, uri: take(pending, Buffer.from(data, "base64"), file.mime) }
}

function toolRef(pending: Pending, item: Tool.Content): Tool.Content {
  if (item.type !== "file") return item
  const data = DATA_URI.exec(item.uri)?.[1]
  return data === undefined ? item : { ...item, uri: take(pending, Buffer.from(data, "base64"), item.mime) }
}

function toolPartRefs(pending: Pending, part: AssistantPart): AssistantPart {
  if (part.type !== "tool" || (part.state.status !== "completed" && part.state.status !== "error")) return part
  const content = part.state.content
  if (!content) return part
  return { ...part, state: { ...part.state, content: map(content, (item) => toolRef(pending, item)) } }
}

/** Inserts blobs, keeping any that already exist. */
export const save = Effect.fnUntraced(function* (
  db: DatabaseService,
  blobs: ReadonlyArray<typeof BlobTable.$inferInsert>,
) {
  for (const batch of DatabaseBatch.insertBatches(BlobTable, blobs))
    yield* db.insert(BlobTable).values(batch).onConflictDoNothing().run().pipe(Effect.orDie)
})

/** {@link externalize} for a user message or pending inbox user payload. */
export const externalizePayload = Effect.fnUntraced(function* <
  T extends { readonly files?: ReadonlyArray<SessionStored.File> },
>(db: DatabaseService, input: T): Effect.fn.Return<T> {
  if (input.files === undefined || !(yield* enabled)) return input
  const pending: Pending = new Map()
  const files = input.files.map((file) => fileRef(pending, file))
  if (pending.size === 0) return input
  yield* save(db, [...pending.values()])
  return { ...input, files }
})

/**
 * With `experimental.media_blob` on, moves inline user files and tool `data:` files into `blob` and returns the
 * message to store with refs in their place. Existing refs pass through.
 */
export const externalize = Effect.fnUntraced(function* (
  db: DatabaseService,
  message: SessionMessage.Info | SessionStored.User,
) {
  if (message.type === "user") return yield* externalizePayload(db, message)
  if (message.type !== "assistant" || !(yield* enabled)) return message
  const pending: Pending = new Map()
  const content = message.content.map((part) => toolPartRefs(pending, part))
  if (pending.size === 0) return message
  yield* save(db, [...pending.values()])
  return { ...message, content }
})

/** {@link externalize} for one assistant part. Returns the same part when nothing moved. */
export const externalizePart = Effect.fnUntraced(function* (db: DatabaseService, part: AssistantPart) {
  if (!(yield* enabled)) return part
  const pending: Pending = new Map()
  const stored = toolPartRefs(pending, part)
  if (pending.size === 0) return part
  yield* save(db, [...pending.values()])
  return stored
})

const hashesOf = (data: Refs) => {
  const hashes = new Set<string>()
  collect(data, hashes)
  return hashes
}

function storedPartRefs(pending: Pending, part: Part): Part {
  if (part.type !== "tool" || (part.state.status !== "completed" && part.state.status !== "error")) return part
  const content = part.state.content
  if (!content?.some((item) => item.type === "file" && DATA_URI.test(item.uri))) return part
  return { ...part, state: { ...part.state, content: map(content, (item) => toolRef(pending, item)) } }
}

/**
 * Moves a stored row's inline media into blobs whatever the flag says, for offline backfills. Returns the row to
 * store (the same object when nothing moved), the blobs to insert, and every hash the row then names.
 */
export function split<T extends MessageRow["data"] | InboxRow["payload"] | Part>(data: T) {
  const pending: Pending = new Map()
  const stored = (
    "files" in data && data.files?.some((file) => !isFileRef(file))
      ? { ...data, files: data.files.map((file) => fileRef(pending, file)) }
      : "content" in data
        ? { ...data, content: data.content.map((part) => storedPartRefs(pending, part)) }
        : "type" in data && data.type === "tool"
          ? storedPartRefs(pending, data)
          : data
  ) as T
  const result = pending.size > 0 ? stored : data
  return { data: result, moved: pending.size > 0, blobs: [...pending.values()], hashes: hashesOf(result) }
}

/**
 * {@link split} for a message row copied into another session by a fork: saves the moved blobs and returns the row
 * to store. Callers check {@link ForkMedia} and record the copy's refs.
 */
export const externalizeRow = Effect.fnUntraced(function* (db: DatabaseService, data: MessageRow["data"]) {
  const result = split(data)
  if (!result.moved) return data
  yield* save(db, result.blobs)
  return result.data
})

/** Records that `owner` references each blob its stored row names, so release keeps them until it lets go. */
export const recordRefs = Effect.fnUntraced(function* (db: DatabaseService, owner: Owner, data: Refs) {
  yield* recordHashes(db, owner, hashesOf(data))
})

/**
 * {@link recordRefs} for the given hashes only, such as the blobs an import took out of its own inline data, so
 * refs it carried in can't keep or expose blobs it never held.
 */
export const recordHashes = Effect.fnUntraced(function* (
  db: DatabaseService,
  owner: Owner,
  hashes: ReadonlySet<string>,
) {
  if (hashes.size === 0) return
  // A ref whose blob is already gone keeps nothing alive; reads render it as unavailable.
  const found: Array<{ hash: string }> = []
  for (const batch of DatabaseBatch.batches([...hashes], 1))
    found.push(
      ...(yield* db
        .select({ hash: BlobTable.hash })
        .from(BlobTable)
        .where(inArray(BlobTable.hash, batch))
        .all()
        .pipe(Effect.orDie)),
    )
  const refs = found.map(({ hash }) => ({
    session_id: owner.sessionID,
    message_id: owner.messageID,
    hash,
    seq: owner.seq,
  }))
  // The conflict update binds `seq` once more.
  for (const batch of DatabaseBatch.insertBatches(BlobRefTable, refs, 1))
    yield* db
      .insert(BlobRefTable)
      .values(batch)
      .onConflictDoUpdate({
        target: [BlobRefTable.session_id, BlobRefTable.message_id, BlobRefTable.hash],
        set: { seq: owner.seq },
      })
      .run()
      .pipe(Effect.orDie)
})

/** Records the refs a rewritten message names and releases the ones it no longer does. */
export const syncRefs = Effect.fnUntraced(function* (db: DatabaseService, owner: Owner, data: Refs) {
  yield* recordRefs(db, owner, data)
  const present = hashesOf(data)
  const own = [eq(BlobRefTable.session_id, owner.sessionID), eq(BlobRefTable.message_id, owner.messageID)] as const
  if (present.size === 0) return yield* release(db, ...own)
  const stale = (yield* db
    .select({ hash: BlobRefTable.hash })
    .from(BlobRefTable)
    .where(and(...own))
    .all()
    .pipe(Effect.orDie)).flatMap((ref) => (present.has(ref.hash) ? [] : [ref.hash]))
  for (const batch of DatabaseBatch.batches(stale, 1, own.length))
    yield* release(db, ...own, inArray(BlobRefTable.hash, batch))
})

/** Deletes the matching refs, then every blob among theirs that no ref names anymore. */
const release = Effect.fnUntraced(function* (db: DatabaseService, ...where: readonly [SQL, ...SQL[]]) {
  const released = yield* db
    .delete(BlobRefTable)
    .where(and(...where))
    .returning({ hash: BlobRefTable.hash })
    .all()
    .pipe(Effect.orDie)
  if (released.length === 0) return
  const cache = blobCaches.get(db.session)
  for (const batch of DatabaseBatch.batches([...new Set(released.map((ref) => ref.hash))], 1)) {
    const deleted = yield* db
      .delete(BlobTable)
      .where(
        and(
          inArray(BlobTable.hash, batch),
          notExists(
            db
              .select({ one: sql`1` })
              .from(BlobRefTable)
              .where(eq(BlobRefTable.hash, BlobTable.hash)),
          ),
        ),
      )
      .returning({ hash: BlobTable.hash })
      .all()
      .pipe(Effect.orDie)
    if (cache) for (const row of deleted) cache.delete(row.hash)
  }
})

/** Releases the blobs a removed message or cancelled inbox row referenced. */
export const releaseMessage = (db: DatabaseService, sessionID: SessionSchema.ID, messageID: SessionMessage.ID) =>
  release(db, eq(BlobRefTable.session_id, sessionID), eq(BlobRefTable.message_id, messageID))

/** Releases the blobs referenced at or after `seq`, for a revert. */
export const releaseFrom = (db: DatabaseService, sessionID: SessionSchema.ID, seq: number) =>
  release(db, eq(BlobRefTable.session_id, sessionID), gte(BlobRefTable.seq, seq))

/** Releases every blob a deleted session referenced. */
export const releaseSession = (db: DatabaseService, sessionID: SessionSchema.ID) =>
  release(db, eq(BlobRefTable.session_id, sessionID))
