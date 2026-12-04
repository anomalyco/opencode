export * as BlobStore from "./blob-store.js"

import { createHash } from "node:crypto"
import path from "path"
import { and, asc, desc, eq, gt, lt, not, or, sql } from "drizzle-orm"
import { Media } from "@opencode/ai/effect"
import { BlobStore } from "@opencode/schema/blob-store"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer, Schema, Stream } from "effect"
import { Database } from "./database/database.js"
import type { SessionSchema } from "./session/schema.js"
import { BlobV2Table } from "./blob-store/sql.js"

export const ID = BlobStore.ID
export type ID = BlobStore.ID
export type Info = BlobStore.Info
export const Type = BlobStore.Type
export type Type = BlobStore.Type
export const Metadata = BlobStore.Metadata
export type Metadata = BlobStore.Metadata
export const METADATA_LIMIT = BlobStore.METADATA_LIMIT
export const ListCursor = BlobStore.ListCursor
export type ListCursor = BlobStore.ListCursor

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("BlobStore.NotFoundError", {
  id: Schema.String,
  message: Schema.String,
}) {}

export class InvalidCursorError extends Schema.TaggedError<InvalidCursorError>()("BlobStore.InvalidCursorError", {
  message: Schema.String,
}) {}

export class UnavailableError extends Schema.TaggedError<UnavailableError>()("BlobStore.UnavailableError", {
  message: Schema.String,
}) {}

/** Every blob is a file here, named by the SHA-256 of its bytes and shared by blobs with the same bytes; the table holds what's known about each blob. */
export const DIRECTORY = "blobs"
const LIST_LIMIT = 50

export interface WriteOptions {
  readonly sessionID?: SessionSchema.ID
  readonly name?: string
  /** The type the writer claims. The type read from the first bytes wins over it. */
  readonly mime?: string
}

export interface Range {
  readonly offset: number
  readonly length: number
}

export interface Interface {
  /** Stores the stream as a new blob, flushed before it returns. A failed write leaves no blob. */
  readonly write: <E>(
    stream: Stream.Stream<Uint8Array, E>,
    options?: WriteOptions,
  ) => Effect.Effect<Info, E | UnavailableError>
  readonly get: (id: ID) => Effect.Effect<Info, NotFoundError>
  /** Newest first, one session's blobs or every blob, of one type or all, a page at a time. A cursor carries its filter, so one given with it is ignored. */
  readonly list: (input?: {
    readonly sessionID?: SessionSchema.ID
    readonly type?: Type
    readonly limit?: number
    readonly cursor?: ListCursor
  }) => Effect.Effect<
    { readonly data: readonly Info[]; readonly cursor: { readonly previous?: ListCursor; readonly next?: ListCursor } },
    InvalidCursorError
  >
  /** The bytes, or the given range of them. */
  readonly content: (id: ID, range?: Range) => Effect.Effect<Stream.Stream<Uint8Array>, NotFoundError>
  /** Replaces the name or metadata given; the bytes and what was read from them never change. */
  readonly update: (
    id: ID,
    patch: { readonly name?: string; readonly metadata?: Metadata },
  ) => Effect.Effect<Info, NotFoundError>
  readonly remove: (id: ID) => Effect.Effect<void, NotFoundError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/BlobStore") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const fs = yield* FSUtil.Service
    const global = yield* Global.Service
    const db = (yield* Database.Service).db
    const directory = path.join(global.data, DIRECTORY)
    const file = (hash: string) => path.join(directory, hash)
    const missing = (id: string) => new NotFoundError({ id, message: `Blob not found: ${id}` })
    const readFile = (target: string, range: Range) =>
      fs.stream(target, { offset: range.offset, bytesToRead: range.length })

    const find = Effect.fnUntraced(function* (id: ID) {
      const row = yield* db.select().from(BlobV2Table).where(eq(BlobV2Table.id, id)).get().pipe(Effect.orDie)
      if (row === undefined) return yield* missing(id)
      return row
    })

    const get = Effect.fn("BlobStore.get")(function* (id: ID) {
      return toInfo(yield* find(id))
    })

    const list = Effect.fn("BlobStore.list")(function* (
      input: {
        readonly sessionID?: SessionSchema.ID
        readonly type?: Type
        readonly limit?: number
        readonly cursor?: ListCursor
      } = {},
    ) {
      const anchor =
        input.cursor === undefined
          ? undefined
          : yield* ListCursor.parse(input.cursor).pipe(
              Effect.mapError(() => new InvalidCursorError({ message: "Invalid cursor" })),
            )
      const sessionID = anchor ? anchor.sessionID : input.sessionID
      const type = anchor ? anchor.type : input.type
      // Newest first. IDs sort by age only within one cycle of their clock, so they only break ties of time.
      const previous = anchor?.direction === "previous"
      const after =
        anchor === undefined
          ? undefined
          : previous
            ? or(
                gt(BlobV2Table.time_created, anchor.time),
                and(eq(BlobV2Table.time_created, anchor.time), lt(BlobV2Table.id, anchor.id)),
              )
            : or(
                lt(BlobV2Table.time_created, anchor.time),
                and(eq(BlobV2Table.time_created, anchor.time), gt(BlobV2Table.id, anchor.id)),
              )
      const rows = yield* db
        .select()
        .from(BlobV2Table)
        .where(
          and(
            sessionID === undefined ? undefined : eq(BlobV2Table.session_id, sessionID),
            type === undefined ? undefined : ofType(type),
            after,
          ),
        )
        .orderBy(
          ...(previous
            ? [asc(BlobV2Table.time_created), desc(BlobV2Table.id)]
            : [desc(BlobV2Table.time_created), asc(BlobV2Table.id)]),
        )
        .limit(input.limit ?? LIST_LIMIT)
        .all()
        .pipe(Effect.orDie)
      const data = (previous ? rows.toReversed() : rows).map(toInfo)
      const first = data[0]
      const last = data.at(-1)
      return {
        data,
        cursor: {
          previous: first
            ? ListCursor.make({ sessionID, type, time: first.time.created, id: first.id, direction: "previous" })
            : undefined,
          next: last
            ? ListCursor.make({ sessionID, type, time: last.time.created, id: last.id, direction: "next" })
            : undefined,
        },
      }
    })

    const content = Effect.fn("BlobStore.content")(function* (id: ID, range?: Range) {
      const row = yield* find(id)
      if (!(yield* fs.exists(file(row.hash)).pipe(Effect.orElseSucceed(() => false)))) return yield* missing(id)
      return readFile(file(row.hash), range ?? { offset: 0, length: row.bytes }).pipe(Stream.orDie)
    })

    const update = Effect.fn("BlobStore.update")(function* (
      id: ID,
      patch: { readonly name?: string; readonly metadata?: Metadata },
    ) {
      if (patch.name === undefined && patch.metadata === undefined) return yield* get(id)
      const row = yield* db
        .update(BlobV2Table)
        .set({ name: patch.name, metadata: patch.metadata })
        .where(eq(BlobV2Table.id, id))
        .returning()
        .get()
        .pipe(Effect.orDie)
      if (row === undefined) return yield* missing(id)
      return toInfo(row)
    })

    // In one write transaction with the check, so a write of the same bytes can't land between them and lose its file.
    const remove = Effect.fn("BlobStore.remove")(function* (id: ID) {
      yield* db
        .transaction((tx) =>
          Effect.gen(function* () {
            const removed = yield* tx
              .delete(BlobV2Table)
              .where(eq(BlobV2Table.id, id))
              .returning({ hash: BlobV2Table.hash })
              .get()
            if (removed === undefined) return yield* missing(id)
            const shared = yield* tx
              .select({ id: BlobV2Table.id })
              .from(BlobV2Table)
              .where(eq(BlobV2Table.hash, removed.hash))
              .limit(1)
              .get()
            if (shared === undefined) yield* fs.remove(file(removed.hash), { force: true }).pipe(Effect.ignore)
          }),
        )
        .pipe(Effect.catch((error) => (error instanceof NotFoundError ? Effect.fail(error) : Effect.die(error))))
    })

    const store = Effect.fnUntraced(function* <E>(id: ID, stream: Stream.Stream<Uint8Array, E>, options: WriteOptions) {
      const part = path.join(directory, id + ".part")
      const unavailable = (cause: unknown) =>
        new UnavailableError({ message: `Could not store blob ${id}: ${String(cause)}` })
      const written = yield* Effect.scoped(
        Effect.gen(function* () {
          yield* fs.makeDirectory(directory, { recursive: true }).pipe(Effect.mapError(unavailable))
          const handle = yield* fs.open(part, { flag: "w", mode: 0o600 }).pipe(Effect.mapError(unavailable))
          const hash = createHash("sha256")
          const total = { bytes: 0 }
          yield* stream.pipe(
            Stream.runForEach((chunk) =>
              handle.writeAll(chunk).pipe(
                Effect.mapError(unavailable),
                Effect.tap(() =>
                  Effect.sync(() => {
                    hash.update(chunk)
                    total.bytes += chunk.length
                  }),
                ),
              ),
            ),
          )
          yield* handle.sync.pipe(Effect.mapError(unavailable))
          return { bytes: total.bytes, hash: hash.digest("hex") }
        }),
      )
      const head = yield* readFile(part, { offset: 0, length: 64 }).pipe(
        Stream.runCollect,
        Effect.map((chunks) => Buffer.concat([...chunks])),
        Effect.mapError(unavailable),
      )
      const mime = Media.detectMediaType(head) ?? options.mime ?? "application/octet-stream"
      const now = Date.now()
      const row: Row = {
        id,
        session_id: options.sessionID ?? null,
        hash: written.hash,
        mime,
        bytes: written.bytes,
        name: options.name ?? null,
        // Read from the bytes in a follow-up; empty until then.
        width: null,
        height: null,
        duration_ms: null,
        metadata: null,
        time_created: now,
        time_updated: now,
      }
      // The row and the file land together; renaming over a file with the same bytes changes nothing.
      yield* db
        .transaction((tx) =>
          Effect.gen(function* () {
            yield* tx.insert(BlobV2Table).values(row).run()
            yield* fs.rename(part, file(written.hash))
          }),
        )
        .pipe(Effect.mapError(unavailable))
      return toInfo(row)
    })

    const write = <E>(stream: Stream.Stream<Uint8Array, E>, options: WriteOptions = {}) =>
      Effect.suspend(() => {
        const id = ID.create()
        return store(id, stream, options).pipe(
          Effect.onError(() => fs.remove(path.join(directory, id + ".part"), { force: true }).pipe(Effect.ignore)),
        )
      }).pipe(Effect.withSpan("BlobStore.write"))

    return Service.of({ write, get, list, content, update, remove })
  }),
)

type Row = typeof BlobV2Table.$inferSelect

/** The types named by their mime prefix; any other mime is a file. */
const MEDIA = ["image", "video", "audio"] as const

// GLOB, not LIKE: it is case-sensitive, like startsWith.
const ofType = (type: Type) =>
  type === "file"
    ? and(...MEDIA.map((media) => not(sql`${BlobV2Table.mime} GLOB ${media + "/*"}`)))
    : sql`${BlobV2Table.mime} GLOB ${type + "/*"}`

/** The row's columns are flat; which facts a blob has depends on its type. */
function toInfo(row: Row): Info {
  const base = {
    id: row.id,
    ...(row.session_id === null ? {} : { sessionID: row.session_id }),
    mime: row.mime,
    bytes: row.bytes,
    ...(row.name === null ? {} : { name: row.name }),
    ...(row.metadata === null ? {} : { metadata: row.metadata }),
    time: { created: row.time_created, updated: row.time_updated },
  }
  const size = row.width === null || row.height === null ? {} : { size: { width: row.width, height: row.height } }
  const duration = row.duration_ms === null ? {} : { durationMs: row.duration_ms }
  const type = MEDIA.find((media) => row.mime.startsWith(media + "/")) ?? "file"
  if (type === "image") return { type, ...base, ...size }
  if (type === "video") return { type, ...base, ...size, ...duration }
  if (type === "audio") return { type, ...base, ...duration }
  return { type, ...base }
}

/** Blobs need a local disk, which Durable Objects don't have. */
export const unsupportedLayer = Layer.succeed(
  Service,
  Service.of({
    write: () => Effect.fail(new UnavailableError({ message: "Blob storage is not supported in this runtime" })),
    get: (id) => Effect.fail(new NotFoundError({ id, message: `Blob not found: ${id}` })),
    list: () => Effect.succeed({ data: [], cursor: {} }),
    content: (id) => Effect.fail(new NotFoundError({ id, message: `Blob not found: ${id}` })),
    update: (id) => Effect.fail(new NotFoundError({ id, message: `Blob not found: ${id}` })),
    remove: (id) => Effect.fail(new NotFoundError({ id, message: `Blob not found: ${id}` })),
  }),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [Database.node, FSUtil.node, Global.node],
})
