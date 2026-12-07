import { DatabaseBatch } from "@opencode/core/database/batch"
import { Database } from "@opencode/core/database/database"
import { Instance } from "@opencode/core/instance/service"
import { Session } from "@opencode/core/session"
import { SessionBlob } from "@opencode/core/session/blob"
import { SessionMessage } from "@opencode/core/session/message"
import { LiveText } from "@opencode/core/session/runner/live-text"
import { LiveToolMetadata } from "@opencode/core/session/runner/live-tool-metadata"
import { SessionStored } from "@opencode/core/session/stored"
import { InvalidCursorError } from "@opencode/protocol/errors"
import { SessionMediaMessagesResponse } from "@opencode/protocol/groups/message"
import { SessionLegacy } from "@opencode/schema/session-legacy"
import { isRecord } from "@opencode/util/record"
import { Effect, Option, Schema } from "effect"
import { HttpServerResponse } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import type { SqlClient } from "effect/sql"
import { Api } from "../api"
import { wantsMediaRefs } from "../media-uri"
import { failedMessageDecode, missingSession } from "./session-error"

const DefaultMessagesLimit = 50
const EmptyMessagesBody = '{"data":[],"cursor":{"previous":null,"next":null}}'
const MediaRefPattern = /^media:[0-9a-f]{64}$/
const KnownMessageTypes = new Set<string>([
  "agent-switched",
  "model-switched",
  "location-switched",
  "user",
  "synthetic",
  "system",
  "skill",
  "shell",
  "assistant",
  "compaction",
  "idle",
])

const encodeMediaMessages = HttpServerResponse.schemaJson(SessionMediaMessagesResponse)

const Cursor = Schema.Struct({
  id: SessionMessage.ID,
  order: Schema.Union([Schema.Literal("asc"), Schema.Literal("desc")]),
  direction: Schema.Union([Schema.Literal("previous"), Schema.Literal("next")]),
})

const decodeCursor = Schema.decodeUnknownOption(Schema.fromJsonString(Cursor))

const cursor = {
  encode(message: { readonly id: SessionMessage.ID }, order: "asc" | "desc", direction: "previous" | "next") {
    return Buffer.from(JSON.stringify({ id: message.id, order, direction })).toString("base64url")
  },
  decode(input: string) {
    return decodeCursor(Buffer.from(input, "base64url").toString("utf8"))
  },
}

const probeContent: ReadonlyArray<SessionMessage.AssistantText> = [{ type: "text", text: "" }]

export interface RawMessageRow {
  readonly id: SessionMessage.ID
  readonly type: string
  readonly data: string
}

interface RawPartRow {
  readonly message_id: SessionMessage.ID
  readonly data: string
}

interface RawBlobRow {
  readonly hash: string
  readonly data: Uint8Array | ArrayBuffer
}

interface RawBlobMetaRow {
  readonly hash: string
  readonly bytes: number
  readonly width: number | null
  readonly height: number | null
}

interface PendingRow {
  readonly index: number
  readonly row: RawMessageRow
  readonly data: Record<string, unknown>
  readonly media: boolean
  readonly overlay: boolean
  readonly workspace: boolean
}

export const MessageHandler = HttpApiBuilder.group(Api, "server.message", (handlers) =>
  Effect.gen(function* () {
    const session = yield* Session.Service
    const database = yield* Database.Service
    const instances = yield* Instance.Service
    const client = database.db.$client

    return handlers.handle(
      "session.messages",
      Effect.fnUntraced(function* (ctx) {
        if (ctx.query.cursor && ctx.query.order !== undefined)
          return yield* new InvalidCursorError({ message: "Cursor cannot be combined with order" })
        const decoded = ctx.query.cursor
          ? (Option.getOrUndefined(cursor.decode(ctx.query.cursor)) ??
            (yield* new InvalidCursorError({ message: "Invalid cursor" })))
          : undefined
        const order = decoded?.order ?? ctx.query.order ?? "desc"
        const limit = ctx.query.limit ?? DefaultMessagesLimit
        const direction = decoded?.direction ?? "next"
        const sqlOrder = direction === "previous" ? (order === "asc" ? "desc" : "asc") : order
        const mediaRefs = wantsMediaRefs(ctx.request)

        const rows = yield* loadMessagePageRows(client, {
          sessionID: ctx.params.sessionID,
          limit,
          sqlOrder,
          direction,
          type: ctx.query.type,
          cursorID: decoded?.id,
        })

        if (rows.length === 0) {
          if (!(yield* sessionExists(client, ctx.params.sessionID)))
            return yield* missingSession(new Session.NotFoundError({ sessionID: ctx.params.sessionID }))
          return HttpServerResponse.text(EmptyMessagesBody, { contentType: "application/json" })
        }

        const serialized = yield* serializeMessageRows(
          client,
          instances,
          session,
          ctx.params.sessionID,
          rows,
          mediaRefs,
        ).pipe(Effect.catchTag("Session.NotFoundError", missingSession))

        if (serialized !== undefined) {
          const first = rows[0]!
          const last = rows[rows.length - 1]!
          const previous = JSON.stringify(cursor.encode(first, order, "previous"))
          const next = JSON.stringify(cursor.encode(last, order, "next"))
          return HttpServerResponse.text(
            `{"data":[${serialized.join(",")}],"cursor":{"previous":${previous},"next":${next}}}`,
            { contentType: "application/json" },
          )
        }

        const input = {
          sessionID: ctx.params.sessionID,
          limit,
          order,
          type: ctx.query.type,
          cursor: decoded ? { id: decoded.id, direction: decoded.direction } : undefined,
        }
        const page = <Message extends { readonly id: SessionMessage.ID }>(messages: ReadonlyArray<Message>) => {
          const first = messages[0]
          const last = messages.at(-1)
          return {
            data: messages,
            cursor: {
              previous: first ? cursor.encode(first, order, "previous") : undefined,
              next: last ? cursor.encode(last, order, "next") : undefined,
            },
          }
        }
        if (mediaRefs) {
          const messages = yield* session
            .messagesWithRefs(input)
            .pipe(
              Effect.catchTag("Session.NotFoundError", missingSession),
              Effect.catchTag("Session.MessageDecodeError", failedMessageDecode),
            )
          return yield* encodeMediaMessages(page(messages)).pipe(Effect.orDie)
        }
        const messages = yield* session
          .messages(input)
          .pipe(
            Effect.catchTag("Session.NotFoundError", missingSession),
            Effect.catchTag("Session.MessageDecodeError", failedMessageDecode),
          )
        return page(messages)
      }),
    )
  }),
)

/** Checks whether a session row exists without deserializing its JSON columns. */
export const sessionExists = Effect.fnUntraced(function* (client: SqlClient.SqlClient, sessionID: Session.ID) {
  const rows = yield* queryRaw<{ readonly ok: number }>(client, "select 1 as ok from session_v2 where id = ? limit 1", [
    sessionID,
  ])
  return rows.length > 0
})

/**
 * Serializes stored `session_message` rows directly to wire JSON strings, bypassing Effect Schema decode/encode
 * round-trips and `DateTime` boxing on trusted rows. Returns `undefined` if any row appears malformed so callers can
 * fall back to full schema decoding and emit the standard `Session.MessageDecodeError`.
 */
export const serializeMessageRows = Effect.fnUntraced(function* (
  client: SqlClient.SqlClient,
  instances: Instance.Interface,
  session: Session.Interface,
  sessionID: Session.ID,
  rows: ReadonlyArray<RawMessageRow>,
  mediaRefs: boolean,
) {
  const partsByMessage = yield* loadPartsByMessage(client, sessionID, rows)
  const serialized = new Array<string>(rows.length)
  const pending: PendingRow[] = []
  const hashes = new Set<string>()

  for (let i = 0; i < rows.length; i++) {
    const row = rows[i]!
    if (!KnownMessageTypes.has(row.type) || !isRawJsonObject(row.data)) return undefined
    const parsed = parseJsonRecord(row.data)
    if (parsed === undefined || !isRecord(parsed.time)) return undefined
    const parts = partsByMessage?.get(row.id)
    if (parts !== undefined && !parts.every(isRawJsonPart)) return undefined

    const legacy = hasLegacyFields(row.type, row.data, parts)
    const media =
      (row.type === "user" || row.type === "assistant") &&
      (row.data.includes('"media:') || (parts !== undefined && parts.some(containsMediaPrefix)))
    const overlay = row.type === "assistant" && hasLiveOverlay(row.id)
    const workspace = row.type === "location-switched" && row.data.includes('"workspaceID"')

    const combined = parts ? mergeParts(parsed, parts) : parsed
    if (combined === undefined) return undefined

    const upgraded = legacy ? SessionLegacy.message(row.type, combined) : combined
    if (!media && !overlay && !workspace) {
      serialized[i] = JSON.stringify({ ...upgraded, id: row.id, type: row.type })
      continue
    }

    if (media && !collectMediaHashes(row.type, upgraded, hashes)) return undefined
    pending.push({ index: i, row, data: upgraded, media, overlay, workspace })
  }

  const keepRefs =
    hashes.size > 0 && mediaRefs ? yield* SessionBlob.enabledFor(instances, yield* session.get(sessionID)) : false
  const meta = hashes.size > 0 && keepRefs ? yield* loadBlobMeta(client, hashes) : undefined
  const blobs = hashes.size > 0 && !keepRefs ? yield* loadBlobBase64(client, hashes) : undefined

  for (const item of pending) {
    const withMedia =
      item.media && hashes.size > 0
        ? rewriteMediaData(item.row.type, item.data, meta, blobs)
        : item.data
    const withPublicLocation = item.workspace ? stripLocationWorkspace(withMedia) : withMedia
    const message: Record<string, unknown> = {
      ...withPublicLocation,
      id: item.row.id,
      type: item.row.type,
    }
    const final = item.overlay ? applyLiveOverlay(message) : message
    if (final === undefined) return undefined
    serialized[item.index] = JSON.stringify(final)
  }

  return serialized
})

function queryRaw<Row extends object>(client: SqlClient.SqlClient, sql: string, params: ReadonlyArray<unknown>) {
  return client.unsafe<Row>(sql, params).withoutTransform.pipe(Effect.withTracerEnabled(false), Effect.orDie)
}

const loadMessagePageRows = Effect.fnUntraced(function* (
  client: SqlClient.SqlClient,
  input: {
    readonly sessionID: Session.ID
    readonly limit: number
    readonly sqlOrder: "asc" | "desc"
    readonly direction: "previous" | "next"
    readonly type: SessionMessage.Type | undefined
    readonly cursorID: SessionMessage.ID | undefined
  },
) {
  const anchor = input.cursorID
    ? (yield* queryRaw<{ readonly seq: number }>(
        client,
        "select seq from session_message where session_id = ? and id = ? limit 1",
        [input.sessionID, input.cursorID],
      ))[0]
    : undefined
  if (input.cursorID !== undefined && anchor === undefined) return []

  const dir = input.sqlOrder === "asc" ? "asc" : "desc"
  const cmp = input.sqlOrder === "asc" ? ">" : "<"
  const clauses = ["session_id = ?"]
  const params: unknown[] = [input.sessionID]
  if (anchor !== undefined) {
    clauses.push(`seq ${cmp} ?`)
    params.push(anchor.seq)
  }
  if (input.type !== undefined) {
    clauses.push("type = ?")
    params.push(input.type)
  }
  params.push(input.limit)

  const rows = yield* queryRaw<RawMessageRow>(
    client,
    `select id, type, data from session_message where ${clauses.join(" and ")} order by seq ${dir} limit ?`,
    params,
  )
  return input.direction === "previous" ? rows.toReversed() : rows
})

const loadPartsByMessage = Effect.fnUntraced(function* (
  client: SqlClient.SqlClient,
  sessionID: Session.ID,
  rows: ReadonlyArray<RawMessageRow>,
) {
  const assistantIDs = rows.flatMap((row) => (row.type === "assistant" ? [row.id] : []))
  if (assistantIDs.length === 0) return undefined

  if (assistantIDs.length === 1) {
    const partRows = yield* queryRaw<RawPartRow>(
      client,
      "select message_id, data from session_part where message_id = ? order by ordinal asc",
      [assistantIDs[0]!],
    )
    if (partRows.length === 0) return undefined
    return new Map<SessionMessage.ID, string[]>([[assistantIDs[0]!, partRows.map((part) => part.data)]])
  }

  const probe = yield* queryRaw<{ readonly ok: number }>(
    client,
    "select 1 as ok from session_part where session_id = ? limit 1",
    [sessionID],
  )
  if (probe.length === 0) return undefined

  const map = new Map<SessionMessage.ID, string[]>()
  for (const batch of DatabaseBatch.batches(assistantIDs, 1, 1)) {
    const placeholders = batch.map(() => "?").join(",")
    const partRows = yield* queryRaw<RawPartRow>(
      client,
      `select message_id, data from session_part where session_id = ? and message_id in (${placeholders}) order by message_id asc, ordinal asc`,
      [sessionID, ...batch],
    )
    for (const part of partRows) {
      const list = map.get(part.message_id)
      if (list) list.push(part.data)
      if (!list) map.set(part.message_id, [part.data])
    }
  }
  return map.size === 0 ? undefined : map
})

const loadBlobBase64 = Effect.fnUntraced(function* (client: SqlClient.SqlClient, hashes: ReadonlySet<string>) {
  const map = new Map<string, string>()
  for (const batch of DatabaseBatch.batches([...hashes], 1)) {
    const placeholders = batch.map(() => "?").join(",")
    const found = yield* queryRaw<RawBlobRow>(
      client,
      `select hash, data from blob where hash in (${placeholders})`,
      batch,
    )
    for (const blob of found) map.set(blob.hash, toBuffer(blob.data).toString("base64"))
  }
  return map
})

const loadBlobMeta = Effect.fnUntraced(function* (client: SqlClient.SqlClient, hashes: ReadonlySet<string>) {
  const map = new Map<string, SessionBlob.Meta>()
  for (const batch of DatabaseBatch.batches([...hashes], 1)) {
    const placeholders = batch.map(() => "?").join(",")
    const found = yield* queryRaw<RawBlobMetaRow>(
      client,
      `select hash, bytes, width, height from blob where hash in (${placeholders}) and exists (select 1 from blob_ref where blob_ref.hash = blob.hash)`,
      batch,
    )
    for (const blob of found) {
      map.set(blob.hash, {
        bytes: blob.bytes,
        width: blob.width,
        height: blob.height,
      })
    }
  }
  return map
})

function toBuffer(data: Uint8Array | ArrayBuffer) {
  if (Buffer.isBuffer(data)) return data
  if (data instanceof Uint8Array) return Buffer.from(data.buffer, data.byteOffset, data.byteLength)
  return Buffer.from(data)
}

function isRawJsonObject(raw: unknown): raw is string {
  return (
    typeof raw === "string" &&
    raw.length > 2 &&
    raw.charCodeAt(0) === 123 &&
    raw.charCodeAt(raw.length - 1) === 125 &&
    raw.includes('"time":')
  )
}

function isRawJsonPart(raw: unknown): raw is string {
  return (
    typeof raw === "string" &&
    raw.length > 2 &&
    raw.charCodeAt(0) === 123 &&
    raw.charCodeAt(raw.length - 1) === 125
  )
}

function containsMediaPrefix(raw: string) {
  return raw.includes('"media:')
}

function hasLegacyFields(type: string, raw: string, parts: ReadonlyArray<string> | undefined) {
  if (type === "compaction")
    return raw.includes('"providerState":') || raw.includes('"providerContext":') || raw.includes('"recent":')
  if (type !== "assistant") return false
  if (raw.includes('"providerState":') || raw.includes('"providerResultState":') || hasLegacyPartState(raw))
    return true
  if (parts === undefined) return false
  return parts.some(
    (part) =>
      part.includes('"providerState":') || part.includes('"providerResultState":') || hasLegacyPartState(part),
  )
}

function hasLegacyPartState(raw: string) {
  let index = raw.indexOf('"state":')
  if (index === -1) return false
  if (raw.includes('"type":"text"') || raw.includes('"type":"reasoning"')) return true
  while (index !== -1) {
    if (!raw.startsWith('{"status":"', index + 8)) return true
    index = raw.indexOf('"state":', index + 8)
  }
  return false
}

function hasLiveOverlay(id: SessionMessage.ID) {
  const probe = { id, type: "assistant" as const, content: probeContent } as unknown as SessionMessage.Assistant
  return LiveText.overlay(probe) !== probe || LiveToolMetadata.overlay(probe) !== probe
}

function isOverlayablePart(part: unknown) {
  if (!isRecord(part)) return false
  if (part.type !== "tool") return true
  if (!isRecord(part.state)) return false
  if (part.state.status !== "running") return true
  return typeof part.id === "string" && (part.state.metadata === undefined || isRecord(part.state.metadata))
}

function applyLiveOverlay(message: Record<string, unknown>) {
  if (!Array.isArray(message.content) || !message.content.every(isOverlayablePart)) return undefined
  return LiveText.overlay(LiveToolMetadata.overlay(message as unknown as SessionMessage.Assistant))
}

function parseJsonRecord(raw: string): Record<string, unknown> | undefined {
  try {
    const parsed: unknown = JSON.parse(raw)
    return isRecord(parsed) ? parsed : undefined
  } catch {
    return undefined
  }
}

function mergeParts(envelope: Record<string, unknown>, parts: ReadonlyArray<string>) {
  const decoded: Record<string, unknown>[] = []
  for (const raw of parts) {
    const part = parseJsonRecord(raw)
    if (part === undefined) return undefined
    decoded.push(part)
  }
  const inline = envelope.content
  return {
    ...envelope,
    content: Array.isArray(inline) ? [...decoded, ...inline] : decoded,
  }
}

function omitKey(record: Record<string, unknown>, key: string) {
  const copy = { ...record }
  delete copy[key]
  return copy
}

function isFileSource(value: unknown) {
  if (!isRecord(value)) return false
  if (value.type === "inline") return true
  return value.type === "uri" && typeof value.uri === "string"
}

function isUserFileRef(value: unknown): value is Record<string, unknown> & {
  readonly uri: SessionStored.Ref
  readonly mime: string
  readonly name?: string
} {
  return (
    isRecord(value) &&
    !("data" in value) &&
    typeof value.uri === "string" &&
    MediaRefPattern.test(value.uri) &&
    typeof value.mime === "string" &&
    isFileSource(value.source) &&
    (value.name === undefined || typeof value.name === "string")
  )
}

function isToolFileRef(value: unknown): value is Record<string, unknown> & {
  readonly type: "file"
  readonly uri: SessionStored.Ref
  readonly mime: string
  readonly name?: string
} {
  return (
    isRecord(value) &&
    value.type === "file" &&
    typeof value.uri === "string" &&
    MediaRefPattern.test(value.uri) &&
    typeof value.mime === "string" &&
    (value.name === undefined || typeof value.name === "string")
  )
}

function collectMediaHashes(type: string, data: Record<string, unknown>, hashes: Set<string>) {
  if (type === "user" && data.files !== undefined) {
    if (!Array.isArray(data.files)) return false
    for (const file of data.files) {
      if (!isRecord(file)) return false
      if (typeof file.uri === "string" && file.uri.startsWith("media:")) {
        if (!isUserFileRef(file)) return false
        hashes.add(SessionStored.refHash(file.uri))
      }
    }
  }
  if (type === "assistant") {
    if (!Array.isArray(data.content)) return false
    for (const part of data.content) {
      if (!isRecord(part) || part.type !== "tool" || !isRecord(part.state)) continue
      if (part.state.status !== "completed" && part.state.status !== "error") continue
      if (part.state.content === undefined) continue
      if (!Array.isArray(part.state.content)) return false
      for (const item of part.state.content) {
        if (isToolFileRef(item)) hashes.add(SessionStored.refHash(item.uri))
      }
    }
  }
  return true
}

function unavailableText(mime: string, name?: string) {
  return `[media unavailable: ${name === undefined ? mime : `${name} (${mime})`}]`
}

function unavailableFile(file: Record<string, unknown>, mime: string, name?: string) {
  return {
    ...omitKey(file, "uri"),
    data: Buffer.from(unavailableText(mime, name)).toString("base64"),
    mime: "text/plain",
  }
}

function rewriteUserFile(
  file: unknown,
  meta: ReadonlyMap<string, SessionBlob.Meta> | undefined,
  blobs: ReadonlyMap<string, string> | undefined,
) {
  if (!isUserFileRef(file)) return file
  const hash = SessionStored.refHash(file.uri)
  if (meta !== undefined) {
    const info = meta.get(hash)
    if (info === undefined) return unavailableFile(file, file.mime, file.name)
    return {
      ...file,
      bytes: info.bytes,
      ...(info.width === null ? {} : { width: info.width }),
      ...(info.height === null ? {} : { height: info.height }),
    }
  }
  const data = blobs?.get(hash)
  if (data === undefined) return unavailableFile(file, file.mime, file.name)
  return { ...omitKey(file, "uri"), data }
}

function rewriteToolItem(
  item: unknown,
  meta: ReadonlyMap<string, SessionBlob.Meta> | undefined,
  blobs: ReadonlyMap<string, string> | undefined,
) {
  if (!isToolFileRef(item)) return item
  const hash = SessionStored.refHash(item.uri)
  if (meta !== undefined) {
    if (meta.has(hash)) return item
    return { type: "text", text: unavailableText(item.mime, item.name) }
  }
  const data = blobs?.get(hash)
  if (data === undefined) return { type: "text", text: unavailableText(item.mime, item.name) }
  return { ...item, uri: `data:${item.mime};base64,${data}` }
}

function rewriteMediaData(
  type: string,
  data: Record<string, unknown>,
  meta: ReadonlyMap<string, SessionBlob.Meta> | undefined,
  blobs: ReadonlyMap<string, string> | undefined,
) {
  if (type === "user" && Array.isArray(data.files) && data.files.some(isUserFileRef)) {
    return { ...data, files: data.files.map((file) => rewriteUserFile(file, meta, blobs)) }
  }
  if (type === "assistant" && Array.isArray(data.content)) {
    const content = data.content.map((part) => {
      if (!isRecord(part) || part.type !== "tool" || !isRecord(part.state)) return part
      if (part.state.status !== "completed" && part.state.status !== "error") return part
      if (!Array.isArray(part.state.content) || !part.state.content.some(isToolFileRef)) return part
      return {
        ...part,
        state: {
          ...part.state,
          content: part.state.content.map((item) => rewriteToolItem(item, meta, blobs)),
        },
      }
    })
    return { ...data, content }
  }
  return data
}

function stripLocationWorkspace(data: Record<string, unknown>) {
  const location = isRecord(data.location) ? { directory: data.location.directory } : data.location
  const previous =
    isRecord(data.previous) && isRecord(data.previous.location)
      ? { ...data.previous, location: { directory: data.previous.location.directory } }
      : data.previous
  return {
    ...data,
    location,
    ...(data.previous === undefined ? {} : { previous }),
  }
}