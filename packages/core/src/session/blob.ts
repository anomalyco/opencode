export * as SessionBlob from "./blob.js"

import { existsSync } from "node:fs"
import { readFile, stat } from "node:fs/promises"
import { and, eq, exists, gte, inArray, not, type SQL, sql } from "drizzle-orm"
import { Cause, Context, Effect, Option, Schema } from "effect"
import { map } from "effect/Array"
import type { Attachment, FileAttachment } from "@opencode/schema/prompt"
import type { Tool } from "@opencode/schema/tool"
import { BlobStore } from "../blob-store.js"
import { BlobV2Table } from "../blob-store/sql.js"
import { DatabaseBatch } from "../database/batch.js"
import type { Database } from "../database/database.js"
import { Flag } from "../flag.js"
import type { Instance } from "../instance/service.js"
import type { SessionMessage } from "./message.js"
import type { SessionSchema } from "./schema.js"
import { BlobRefTable, LegacyBlobRefTable, LegacyBlobTable, SessionInboxTable, SessionMessageTable } from "./sql.js"
import { SessionStored } from "./stored.js"

type DatabaseService = Database.Interface["db"]
type MessageRow = typeof SessionMessageTable.$inferSelect
type InboxRow = typeof SessionInboxTable.$inferSelect
type Part = Extract<MessageRow["data"], { readonly content: unknown }>["content"][number]
/** Base64 bytes by blob hash. */
type Blobs = ReadonlyMap<BlobStore.Hash, string>

/** The blob store, where this runtime has one that can store files. */
const blobStore = Effect.serviceOption(BlobStore.Service).pipe(
  Effect.map((store) => (Option.isSome(store) && store.value.supported ? store.value : undefined)),
)

const isFileRef = Schema.is(SessionStored.FileRef)
const isToolFileRef = Schema.is(SessionStored.ToolFileRef)

const toolItems = (part: Part): ReadonlyArray<Tool.Content> =>
  part.type === "tool" && (part.state.status === "completed" || part.state.status === "error")
    ? (part.state.content ?? [])
    : []

/** A stored row, one `session_part` row, or the `session_part` rows of one assistant message. */
type Refs = MessageRow["data"] | InboxRow["payload"] | Part | { readonly content: ReadonlyArray<Part> }

/** What a stored ref says about its file, used when a session needs its own blob row for it. */
interface RefInfo {
  readonly mime: string
  readonly name?: string
}

function visit(data: Refs, use: (ref: { readonly uri: SessionStored.Ref } & RefInfo) => void) {
  if ("files" in data) for (const file of data.files ?? []) if (isFileRef(file)) use(file)
  // A corrupt row's non-array content is left for decoding to reject.
  if ("content" in data && Array.isArray(data.content))
    for (const part of data.content) for (const item of toolItems(part)) if (isToolFileRef(item)) use(item)
  if ("type" in data && data.type === "tool") for (const item of toolItems(data)) if (isToolFileRef(item)) use(item)
}

function collect(data: Refs, hashes: Set<BlobStore.Hash>) {
  visit(data, (ref) => hashes.add(SessionStored.refHash(ref.uri)))
}

function refsOf(data: Refs) {
  const refs = new Map<BlobStore.Hash, RefInfo>()
  visit(data, (ref) => refs.set(SessionStored.refHash(ref.uri), { mime: ref.mime, name: ref.name }))
  return refs
}

/** A ref whose blob is gone reads as this text, so clients and the model never see a bare ref. */
const unavailable = (mime: string, name?: string) =>
  `[media unavailable: ${name === undefined ? mime : `${name} (${mime})`}]`

export function unavailableFile(file: SessionStored.FileRef): FileAttachment {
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
  if (row.type === "user" && "files" in data && data.files?.some(isFileRef))
    return { ...row, data: { ...data, files: data.files.map(file) } }
  if (row.type === "assistant" && "content" in data && data.content.some((part) => toolItems(part).some(isToolFileRef)))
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

/**
 * Base64 bytes by hash, most recently used last. History is re-read on every model step, so the same images would
 * otherwise be read from disk and encoded again each time. Bytes under a hash never change, so entries never go stale.
 */
const cache = new Map<BlobStore.Hash, string>()
const CACHE_LIMIT = 64 * 1024 * 1024
const cached = { size: 0 }

function remember(hash: BlobStore.Hash, data: string) {
  // Two loads that missed the same hash both get here; only the first is counted.
  if (cache.has(hash)) return
  cache.set(hash, data)
  cached.size += data.length
  for (const [oldest, value] of cache) {
    if (cached.size <= CACHE_LIMIT) break
    cache.delete(oldest)
    cached.size -= value.length
  }
}

/** The bytes of each hash some blob row still names and whose file is there; others read as unavailable. */
const load = Effect.fnUntraced(function* (db: DatabaseService, hashes: ReadonlySet<BlobStore.Hash>) {
  const blobs = new Map<BlobStore.Hash, string>()
  const store = yield* blobStore
  if (store !== undefined) {
    const named = new Set<BlobStore.Hash>()
    for (const batch of DatabaseBatch.batches([...hashes], 1))
      for (const row of yield* db
        .selectDistinct({ hash: BlobV2Table.hash })
        .from(BlobV2Table)
        .where(inArray(BlobV2Table.hash, batch))
        .all()
        .pipe(Effect.orDie))
        named.add(row.hash)
    yield* Effect.forEach(
      named,
      (hash) => {
        const hit = cache.get(hash)
        if (hit !== undefined) {
          cache.delete(hash)
          cache.set(hash, hit)
          blobs.set(hash, hit)
          return Effect.void
        }
        return Effect.promise(() => readFile(store.path(hash)).catch(() => undefined)).pipe(
          Effect.map((bytes) => {
            if (bytes === undefined) return
            const data = bytes.toString("base64")
            remember(hash, data)
            blobs.set(hash, data)
          }),
        )
      },
      { concurrency: 8, discard: true },
    )
  }
  // Pre-blob-store media stay readable in the legacy SQLite table without migrating them at startup.
  if (blobs.size < hashes.size) {
    const missing = [...hashes].filter((hash) => !blobs.has(hash))
    for (const batch of DatabaseBatch.batches(missing, 1))
      for (const row of yield* db
        .select({ hash: LegacyBlobTable.hash, data: LegacyBlobTable.data })
        .from(LegacyBlobTable)
        .where(inArray(LegacyBlobTable.hash, batch))
        .all()
        .pipe(Effect.orDie))
        blobs.set(BlobStore.Hash.make(row.hash), Buffer.from(row.data).toString("base64"))
  }
  return blobs
})

/** Restores inline media for the refs in `session_message` rows. Rows without refs are returned untouched. */
export const hydrate = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<MessageRow>) {
  const hashes = new Set<BlobStore.Hash>()
  for (const row of rows) collect(row.data, hashes)
  if (hashes.size === 0) return rows
  const blobs = yield* load(db, hashes)
  return rows.map((row) =>
    rewriteMessage(
      row,
      (file) => inlineFile(file, blobs),
      (item) => inlineToolItem(item, blobs),
    ),
  )
})

/** Restores inline media for the refs in `session_inbox` rows. Rows without refs are returned untouched. */
export const hydrateInbox = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<InboxRow>) {
  const hashes = new Set<BlobStore.Hash>()
  for (const row of rows) collect(row.payload, hashes)
  if (hashes.size === 0) return rows
  const blobs = yield* load(db, hashes)
  return rows.map((row) => rewriteInbox(row, (file) => inlineFile(file, blobs)))
})

/** What a client that fetches bytes itself learns about a blob. */
export interface Meta {
  readonly mime: string
  readonly bytes: number
  readonly width: number | null
  readonly height: number | null
}

/**
 * For clients that fetch media themselves: refs stay in `rows`, except those whose blob is gone or not referenced (the media route only serves referenced blobs), which become the
 * same unavailable placeholder {@link hydrate} gives. Returns the size and dimensions of every blob still named.
 */
export const keepRefs = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<MessageRow>) {
  const hashes = new Set<BlobStore.Hash>()
  for (const row of rows) collect(row.data, hashes)
  const meta = yield* loadMeta(db, hashes)
  return { rows: rows.map((row) => rewriteMessage(row, keepFile(meta), keepToolItem(meta))), meta }
})

/**
 * The blobs each of these messages references itself, by message and hash. Unlike {@link keepRefs}, a ref to bytes only
 * another message or session holds isn't among them.
 */
export const ownRefs = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  ids: ReadonlyArray<SessionMessage.ID>,
) {
  const owned = new Map(ids.map((id) => [id, new Map<string, Meta>()]))
  for (const batch of DatabaseBatch.batches(ids, 1, 1)) {
    const legacy = yield* db
      .select({
        message: LegacyBlobRefTable.message_id,
        hash: LegacyBlobTable.hash,
        mime: LegacyBlobTable.mime,
        bytes: LegacyBlobTable.bytes,
        width: LegacyBlobTable.width,
        height: LegacyBlobTable.height,
      })
      .from(LegacyBlobRefTable)
      .innerJoin(LegacyBlobTable, eq(LegacyBlobTable.hash, LegacyBlobRefTable.hash))
      .where(and(eq(LegacyBlobRefTable.session_id, sessionID), inArray(LegacyBlobRefTable.message_id, batch)))
      .all()
      .pipe(Effect.orDie)
    const stored = yield* db
      .select({
        message: BlobRefTable.message_id,
        hash: BlobV2Table.hash,
        mime: BlobV2Table.mime,
        bytes: BlobV2Table.bytes,
        width: BlobV2Table.width,
        height: BlobV2Table.height,
      })
      .from(BlobRefTable)
      .innerJoin(BlobV2Table, eq(BlobV2Table.id, BlobRefTable.blob_id))
      .where(and(eq(BlobRefTable.session_id, sessionID), inArray(BlobRefTable.message_id, batch)))
      .all()
      .pipe(Effect.orDie)
    // The store's copy of the same bytes wins.
    for (const { message, hash, ...meta } of [...legacy, ...stored]) owned.get(message)?.set(hash, meta)
  }
  return owned as ReadonlyMap<string, ReadonlyMap<string, Meta>>
})

/** A row in which tool results name only blobs in `meta`. A user's files all stay; {@link describe} sizes those in it. */
export const keepToolRefs = (row: MessageRow, meta: ReadonlyMap<string, Meta>) =>
  rewriteMessage(row, (file) => file, keepToolItem(meta))

/** {@link keepRefs} for inbox rows. */
export const keepInboxRefs = Effect.fnUntraced(function* (db: DatabaseService, rows: ReadonlyArray<InboxRow>) {
  const hashes = new Set<BlobStore.Hash>()
  for (const row of rows) collect(row.payload, hashes)
  const meta = yield* loadMeta(db, hashes)
  return { rows: rows.map((row) => rewriteInbox(row, keepFile(meta))), meta }
})

/** A blob row that some message or inbox row links to. */
const referenced = exists(sql`(select 1 from ${BlobRefTable} where ${BlobRefTable.blob_id} = ${BlobV2Table.id})`)
const legacyReferenced = exists(
  sql`(select 1 from ${LegacyBlobRefTable} where ${LegacyBlobRefTable.hash} = ${LegacyBlobTable.hash})`,
)

/** Pre-blob-store media stay readable in the legacy SQLite table without migrating them at startup. */
const legacyBlobData = Effect.fnUntraced(function* (
  db: DatabaseService,
  hashes: ReadonlyArray<BlobStore.Hash>,
  referencedOnly: boolean,
) {
  const blobs = new Map<string, { readonly mime: string; readonly data: Buffer }>()
  for (const batch of DatabaseBatch.batches(hashes, 1))
    for (const row of yield* db
      .select({ hash: LegacyBlobTable.hash, mime: LegacyBlobTable.mime, data: LegacyBlobTable.data })
      .from(LegacyBlobTable)
      .where(
        referencedOnly
          ? and(inArray(LegacyBlobTable.hash, batch), legacyReferenced)
          : inArray(LegacyBlobTable.hash, batch),
      )
      .all()
      .pipe(Effect.orDie))
      blobs.set(row.hash, { mime: row.mime, data: row.data })
  return blobs
})

export const loadMeta = Effect.fnUntraced(function* (
  db: DatabaseService,
  hashes: ReadonlySet<BlobStore.Hash>,
  options?: { readonly referencedOnly?: boolean },
) {
  const referencedOnly = options?.referencedOnly ?? true
  const meta = new Map<string, Meta>()
  for (const batch of DatabaseBatch.batches([...hashes], 1)) {
    const found = yield* db
      .select({
        hash: BlobV2Table.hash,
        mime: BlobV2Table.mime,
        bytes: BlobV2Table.bytes,
        width: BlobV2Table.width,
        height: BlobV2Table.height,
      })
      .from(BlobV2Table)
      .where(referencedOnly ? and(inArray(BlobV2Table.hash, batch), referenced) : inArray(BlobV2Table.hash, batch))
      .all()
      .pipe(Effect.orDie)
    for (const { hash, ...rest } of found) meta.set(hash, rest)
  }
  if (meta.size < hashes.size) {
    const missing = [...hashes].filter((hash) => !meta.has(hash))
    for (const batch of DatabaseBatch.batches(missing, 1)) {
      const found = yield* db
        .select({
          hash: LegacyBlobTable.hash,
          mime: LegacyBlobTable.mime,
          bytes: LegacyBlobTable.bytes,
          width: LegacyBlobTable.width,
          height: LegacyBlobTable.height,
        })
        .from(LegacyBlobTable)
        .where(
          referencedOnly
            ? and(inArray(LegacyBlobTable.hash, batch), legacyReferenced)
            : inArray(LegacyBlobTable.hash, batch),
        )
        .all()
        .pipe(Effect.orDie)
      for (const { hash, ...rest } of found) meta.set(hash, rest)
    }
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
export const read = Effect.fnUntraced(function* (db: DatabaseService, hash: BlobStore.Hash) {
  const store = yield* blobStore
  if (store !== undefined) {
    const blob = yield* db
      .select({ mime: BlobV2Table.mime })
      .from(BlobV2Table)
      .where(and(eq(BlobV2Table.hash, hash), referenced))
      .limit(1)
      .get()
      .pipe(Effect.orDie)
    if (blob !== undefined) {
      const data = yield* Effect.promise(() => readFile(store.path(hash)).catch(() => undefined))
      if (data !== undefined) return { mime: blob.mime, data }
    }
  }
  return (yield* legacyBlobData(db, [hash], true)).get(hash)
})

/** The row a ref keeps its blob alive for: a message at its `seq`, or a pending inbox row at its `enqueued_seq`. */
export interface Owner {
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID
  readonly seq: number
}

/** Bytes taken out of one row, to be staged, by hash. */
type Pending = Map<BlobStore.Hash, BlobStore.Bytes>
type AssistantPart = SessionMessage.Assistant["content"][number]

/** Reads the `media_blob` flag from the Flag.Service in scope on every call; without one, it is off. */
const enabled = Effect.gen(function* () {
  const flag = yield* Effect.serviceOption(Flag.Service)
  if (Option.isNone(flag) || !(yield* supported)) return false
  return yield* flag.value.enabled("media_blob")
})

/** Whether this runtime can store blobs; without a local disk, media stay inline. */
const supported = blobStore.pipe(Effect.map((store) => store !== undefined))

/**
 * {@link Flag.enabled} for `media_blob` as `session`'s location configures it, where its media is written. Off when
 * that location can't boot or load its config, which surfaces as defects too, so a broken location never fails the caller.
 */
export const enabledFor = (instances: Instance.Interface, session: SessionSchema.Info): Effect.Effect<boolean> =>
  Flag.enabled("media_blob").pipe(
    instances.provide(session),
    Effect.flatMap((on) => (on ? supported : Effect.succeed(false))),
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

function take(pending: Pending, raw: Buffer) {
  const bytes = BlobStore.Bytes.of(raw)
  if (!pending.has(bytes.hash)) pending.set(bytes.hash, bytes)
  return SessionStored.ref(bytes.hash)
}

/** Text and folder listings are read inline anyway, and @-mentions add many of them, so they stay in the row. */
const keptInline = new Set(["text/plain", "application/x-directory"])

function fileRef(pending: Pending, file: SessionStored.File): SessionStored.File {
  if (isFileRef(file) || keptInline.has(file.mime)) return file
  const { data, ...rest } = file
  return { ...rest, uri: take(pending, Buffer.from(data, "base64")) }
}

function toolRef(pending: Pending, item: Tool.Content): Tool.Content {
  if (item.type !== "file") return item
  const data = DATA_URI.exec(item.uri)?.[1]
  return data === undefined ? item : { ...item, uri: take(pending, Buffer.from(data, "base64")) }
}

function toolPartRefs(pending: Pending, part: AssistantPart): AssistantPart {
  if (part.type !== "tool" || (part.state.status !== "completed" && part.state.status !== "error")) return part
  const content = part.state.content
  if (!content) return part
  return { ...part, state: { ...part.state, content: map(content, (item) => toolRef(pending, item)) } }
}

/**
 * Makes sure each blob's bytes are on disk. Rows come later, when {@link recordRefs} links the owning message, so
 * bytes no message keeps never get a row. Usually already staged before the transaction, which makes this a check.
 */
export const save = Effect.fnUntraced(function* (blobs: ReadonlyArray<BlobStore.Bytes>) {
  const store = yield* blobStore
  if (store === undefined) return yield* Effect.die(new Error("Session media need a blob store"))
  yield* Effect.forEach(blobs, (blob) => store.stage(blob).pipe(Effect.orDie), { discard: true })
})

/**
 * Writes an attachment's bytes under their hash before the prompt's transaction, so storing it there is only a check.
 * Best effort: the transaction writes them itself when this didn't.
 */
export const stage = Effect.fnUntraced(function* (file: FileAttachment) {
  if (keptInline.has(file.mime) || !(yield* enabled)) return
  const store = yield* blobStore
  if (store === undefined) return
  yield* store.stage(BlobStore.Bytes.of(Buffer.from(file.data, "base64"))).pipe(Effect.ignore)
})

/** {@link externalize} for a user message or pending inbox user payload. */
export const externalizePayload = Effect.fnUntraced(function* <
  T extends { readonly files?: ReadonlyArray<SessionStored.File> },
>(input: T): Effect.fn.Return<T> {
  if (input.files === undefined || !(yield* enabled)) return input
  const pending: Pending = new Map()
  const files = input.files.map((file) => fileRef(pending, file))
  if (pending.size === 0) return input
  yield* save([...pending.values()])
  return { ...input, files }
})

/**
 * With `experimental.media_blob` on, moves inline user files and tool `data:` files into the blob store and returns the
 * message to store with refs in their place. Existing refs pass through.
 */
export const externalize = Effect.fnUntraced(function* (message: SessionMessage.Info | SessionStored.User) {
  if (message.type === "user") return yield* externalizePayload(message)
  if (message.type !== "assistant" || !(yield* enabled)) return message
  const pending: Pending = new Map()
  const content = message.content.map((part) => toolPartRefs(pending, part))
  if (pending.size === 0) return message
  yield* save([...pending.values()])
  return { ...message, content }
})

/** {@link externalize} for one assistant part. Returns the same part when nothing moved. */
export const externalizePart = Effect.fnUntraced(function* (part: AssistantPart) {
  if (!(yield* enabled)) return part
  const pending: Pending = new Map()
  const stored = toolPartRefs(pending, part)
  if (pending.size === 0) return part
  yield* save([...pending.values()])
  return stored
})

function storedPartRefs(pending: Pending, part: Part): Part {
  if (part.type !== "tool" || (part.state.status !== "completed" && part.state.status !== "error")) return part
  const content = part.state.content
  if (!content?.some((item) => item.type === "file" && DATA_URI.test(item.uri))) return part
  return { ...part, state: { ...part.state, content: map(content, (item) => toolRef(pending, item)) } }
}

/**
 * Moves a stored row's inline media into blobs whatever the flag says, for offline backfills. Returns the row to
 * store (the same object when nothing moved) and the blobs to stage.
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
  return { data: result, moved: pending.size > 0, blobs: [...pending.values()] }
}

/**
 * {@link split} for a message row copied into another session by a fork: saves the moved blobs and returns the row
 * to store. Callers check {@link ForkMedia} and record the copy's refs.
 */
export const externalizeRow = Effect.fnUntraced(function* (data: MessageRow["data"]) {
  const result = split(data)
  if (!result.moved) return data
  yield* save(result.blobs)
  return result.data
})

/**
 * Records that `owner` references each blob its stored row names, so release keeps them until it lets go. With
 * `only`, just those hashes, such as the blobs an import took out of its own inline data, so refs it carried in
 * can't keep or expose blobs it never held.
 */
export const recordRefs = Effect.fnUntraced(function* (
  db: DatabaseService,
  owner: Owner,
  data: Refs,
  only?: ReadonlySet<BlobStore.Hash>,
) {
  const refs = refsOf(data)
  yield* link(db, owner, only ? new Map([...refs].filter(([hash]) => only.has(hash))) : refs)
})

/**
 * Links `owner` to each ref's blob. Each session links to a blob row of its own for those bytes, which a fork or a
 * delivered prompt creates without writing them again.
 */
const link = Effect.fnUntraced(function* (
  db: DatabaseService,
  owner: Owner,
  refs: ReadonlyMap<BlobStore.Hash, RefInfo>,
) {
  const entries = [...refs]
  const linked = yield* Effect.forEach(entries, ([hash, info]) =>
    blobFor(db, owner.sessionID, hash, info).pipe(Effect.map((id) => ({ hash, id }))),
  )
  const rows = linked.flatMap(({ id }) =>
    id === undefined ? [] : [{ session_id: owner.sessionID, message_id: owner.messageID, blob_id: id, seq: owner.seq }],
  )
  // The conflict update binds `seq` once more.
  for (const batch of DatabaseBatch.insertBatches(BlobRefTable, rows, 1))
    yield* db
      .insert(BlobRefTable)
      .values(batch)
      .onConflictDoUpdate({
        target: [BlobRefTable.session_id, BlobRefTable.message_id, BlobRefTable.blob_id],
        set: { seq: owner.seq },
      })
      .run()
      .pipe(Effect.orDie)
  const unlinked = linked.flatMap(({ hash, id }) => (id === undefined ? [hash] : []))
  if (unlinked.length === 0) return
  const legacyRows: Array<typeof LegacyBlobRefTable.$inferInsert> = []
  for (const batch of DatabaseBatch.batches(unlinked, 1))
    for (const row of yield* db
      .select({ hash: LegacyBlobTable.hash })
      .from(LegacyBlobTable)
      .where(inArray(LegacyBlobTable.hash, batch))
      .all()
      .pipe(Effect.orDie))
      legacyRows.push({ session_id: owner.sessionID, message_id: owner.messageID, hash: row.hash, seq: owner.seq })
  for (const batch of DatabaseBatch.insertBatches(LegacyBlobRefTable, legacyRows, 1))
    yield* db
      .insert(LegacyBlobRefTable)
      .values(batch)
      .onConflictDoUpdate({
        target: [LegacyBlobRefTable.session_id, LegacyBlobRefTable.message_id, LegacyBlobRefTable.hash],
        set: { seq: owner.seq },
      })
      .run()
      .pipe(Effect.orDie)
})

/**
 * The session's own blob row for these bytes: one a message of the session already links to, or a new one. A row
 * no ref links to, such as a generated video with the same bytes, is never reused, so releasing refs can't remove it.
 * Bytes whose file is gone get no row, and their refs read as unavailable.
 */
const blobFor = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  hash: BlobStore.Hash,
  info: RefInfo,
) {
  const own = yield* db
    .select({ id: BlobV2Table.id })
    .from(BlobV2Table)
    .where(and(eq(BlobV2Table.session_id, sessionID), eq(BlobV2Table.hash, hash), referenced))
    .limit(1)
    .get()
    .pipe(Effect.orDie)
  if (own) return own.id
  const known = yield* db
    .select({ bytes: BlobV2Table.bytes, width: BlobV2Table.width, height: BlobV2Table.height })
    .from(BlobV2Table)
    .where(eq(BlobV2Table.hash, hash))
    .limit(1)
    .get()
    .pipe(Effect.orDie)
  const store = yield* blobStore
  if (store === undefined) return undefined
  const size =
    known?.bytes ??
    (yield* Effect.promise(() =>
      stat(store.path(hash)).then(
        (file) => file.size,
        () => undefined,
      ),
    ))
  if (size === undefined) return undefined
  const now = Date.now()
  const id = BlobStore.ID.create()
  yield* db
    .insert(BlobV2Table)
    .values({
      id,
      session_id: sessionID,
      hash,
      mime: info.mime,
      bytes: size,
      name: info.name ?? null,
      width: known?.width ?? null,
      height: known?.height ?? null,
      duration_ms: null,
      metadata: null,
      time_created: now,
      time_updated: now,
    })
    .run()
    .pipe(Effect.orDie)
  return id
})

/** Records the refs a rewritten message names and releases the ones it no longer does. */
export const syncRefs = Effect.fnUntraced(function* (db: DatabaseService, owner: Owner, data: Refs) {
  const present = refsOf(data)
  yield* link(db, owner, present)
  if (present.size === 0) return yield* releaseMessage(db, owner.sessionID, owner.messageID)
  const own = [eq(BlobRefTable.session_id, owner.sessionID), eq(BlobRefTable.message_id, owner.messageID)] as const
  const stale = (yield* db
    .select({ id: BlobRefTable.blob_id, hash: BlobV2Table.hash })
    .from(BlobRefTable)
    .innerJoin(BlobV2Table, eq(BlobV2Table.id, BlobRefTable.blob_id))
    .where(and(...own))
    .all()
    .pipe(Effect.orDie)).flatMap((ref) => (present.has(ref.hash) ? [] : [ref.id]))
  for (const batch of DatabaseBatch.batches(stale, 1, own.length))
    yield* release(db, ...own, inArray(BlobRefTable.blob_id, batch))
  const legacyOwn = [
    eq(LegacyBlobRefTable.session_id, owner.sessionID),
    eq(LegacyBlobRefTable.message_id, owner.messageID),
  ] as const
  const legacyStale = (yield* db
    .select({ hash: LegacyBlobRefTable.hash })
    .from(LegacyBlobRefTable)
    .where(and(...legacyOwn))
    .all()
    .pipe(Effect.orDie)).flatMap((ref) => (present.has(BlobStore.Hash.make(ref.hash)) ? [] : [ref.hash]))
  for (const batch of DatabaseBatch.batches(legacyStale, 1, legacyOwn.length))
    yield* releaseLegacy(db, ...legacyOwn, inArray(LegacyBlobRefTable.hash, batch))
})

/**
 * Deletes the matching refs, then every blob row among theirs that no ref names anymore. Their files are left to the
 * blob store to remove after this transaction, which may still roll back.
 */
const release = Effect.fnUntraced(function* (db: DatabaseService, ...where: readonly [SQL, ...SQL[]]) {
  const released = yield* db
    .delete(BlobRefTable)
    .where(and(...where))
    .returning({ id: BlobRefTable.blob_id })
    .all()
    .pipe(Effect.orDie)
  const store = yield* blobStore
  for (const batch of DatabaseBatch.batches([...new Set(released.map((ref) => ref.id))], 1)) {
    const removed = yield* db
      .delete(BlobV2Table)
      .where(and(inArray(BlobV2Table.id, batch), not(referenced)))
      .returning({ hash: BlobV2Table.hash })
      .all()
      .pipe(Effect.orDie)
    if (store) yield* store.release(removed.map((row) => row.hash))
  }
})

/** Same cleanup for pre-blob-store rows left in the legacy SQLite tables. */
const releaseLegacy = Effect.fnUntraced(function* (db: DatabaseService, ...where: readonly [SQL, ...SQL[]]) {
  const released = yield* db
    .delete(LegacyBlobRefTable)
    .where(and(...where))
    .returning({ hash: LegacyBlobRefTable.hash })
    .all()
    .pipe(Effect.orDie)
  for (const batch of DatabaseBatch.batches([...new Set(released.map((ref) => ref.hash))], 1))
    yield* db
      .delete(LegacyBlobTable)
      .where(and(inArray(LegacyBlobTable.hash, batch), not(legacyReferenced)))
      .run()
      .pipe(Effect.orDie)
})

/** Releases the blobs a removed message or cancelled inbox row referenced. */
export const releaseMessage = (db: DatabaseService, sessionID: SessionSchema.ID, messageID: SessionMessage.ID) =>
  release(db, eq(BlobRefTable.session_id, sessionID), eq(BlobRefTable.message_id, messageID)).pipe(
    Effect.andThen(
      releaseLegacy(db, eq(LegacyBlobRefTable.session_id, sessionID), eq(LegacyBlobRefTable.message_id, messageID)),
    ),
  )

/** Releases the blobs referenced at or after `seq`, for a revert. */
export const releaseFrom = (db: DatabaseService, sessionID: SessionSchema.ID, seq: number) =>
  release(db, eq(BlobRefTable.session_id, sessionID), gte(BlobRefTable.seq, seq)).pipe(
    Effect.andThen(releaseLegacy(db, eq(LegacyBlobRefTable.session_id, sessionID), gte(LegacyBlobRefTable.seq, seq))),
  )

/** Releases every blob a deleted session referenced. */
export const releaseSession = (db: DatabaseService, sessionID: SessionSchema.ID) =>
  release(db, eq(BlobRefTable.session_id, sessionID)).pipe(
    Effect.andThen(releaseLegacy(db, eq(LegacyBlobRefTable.session_id, sessionID))),
  )

/** The hash of each user attachment decoded from a stored ref, so the request builder needn't hash its bytes again. */
const storedHashes = new WeakMap<FileAttachment, BlobStore.Hash>()

/** Remembers which of a decoded user message's attachments came from which stored ref. */
export function noteStored(stored: MessageRow["data"], message: SessionMessage.Info) {
  if (message.type !== "user" || !("files" in stored)) return
  for (const [index, file] of (stored.files ?? []).entries()) {
    const decoded = message.files?.[index]
    if (decoded && isFileRef(file)) storedHashes.set(decoded, SessionStored.refHash(file.uri))
  }
}

/**
 * The stored, read-only file of each pasted user attachment decoded from a blob ref, by attachment, for the request
 * builder to name. Inline attachments never stored as blobs are skipped without decoding or hashing their bytes.
 */
export function attachmentPaths(store: BlobStore.Interface, messages: ReadonlyArray<SessionMessage.Info>) {
  const paths = new Map<FileAttachment, string>()
  for (const message of messages) {
    if (message.type !== "user") continue
    for (const file of message.files ?? []) {
      if (file.source.type !== "inline" || keptInline.has(file.mime)) continue
      const hash = storedHashes.get(file)
      if (hash !== undefined && existsSync(store.path(hash))) paths.set(file, store.path(hash))
    }
  }
  return paths
}
