export * as SessionViewReader from "./view-reader.js"

import { SessionView } from "@opencode/schema/session-view"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { sql, type SQL } from "drizzle-orm"
import { Cause, Context, Effect, Layer, Schema } from "effect"
import { Database } from "../database/database.js"
import { SessionBlob } from "./blob.js"
import { MessageNotFoundError, NotFoundError } from "./error.js"
import { SessionHistory } from "./history.js"
import type { SessionMessage } from "./message.js"
import { LiveText } from "./runner/live-text.js"
import { LiveToolMetadata } from "./runner/live-tool-metadata.js"
import type { SessionSchema } from "./schema.js"
import { SessionViewer } from "./viewer.js"

/** Reads a session as {@link SessionView} summaries, and the full content behind one. Both results are JSON text. */

const DefaultMaxBytes = 40 * 1024
const MinMaxBytes = 4 * 1024
const MaxMaxBytes = 1024 * 1024
/** Never more messages in one page, however small they are. */
const MaxMessages = 200
/** Never more stored bytes read for one page. Bodies a summary leaves out can make rows far larger than what is sent. */
const RawBytes = 32 * 1024 * 1024

export interface Interface {
  /**
   * A {@link SessionView.Page} of the newest messages before `before` that fit in `maxBytes` of JSON, always at least
   * one. A message that can't be decoded is left out, since every client would fail on it again.
   */
  readonly page: (input: {
    readonly sessionID: SessionSchema.ID
    readonly before?: number
    readonly maxBytes?: number
  }) => Effect.Effect<string, NotFoundError>
  /** The {@link SessionView.PartDetail} at `ordinal` of an assistant message, or a message of another kind at 0. */
  readonly part: (input: {
    readonly sessionID: SessionSchema.ID
    readonly messageID: SessionMessage.ID
    readonly ordinal: number
  }) => Effect.Effect<{ readonly json: string; readonly detailRevision: string }, NotFoundError | MessageNotFoundError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionViewReader") {}

/** One message as stored, with what its row doesn't hold. */
interface Stored {
  readonly row: SessionHistory.StoredRow
  readonly context: SessionViewer.Context
}

interface Candidate {
  readonly id: SessionMessage.ID
  /** Stored size. */
  readonly raw: number
  /** Roughly what its summary takes. */
  readonly estimate: number
}

/** The newest candidates worth reading for a page: about as many as fit, and at least one. */
function fitting(candidates: ReadonlyArray<Candidate>, maxBytes: number) {
  let raw = 0
  let estimate = 0
  const end = candidates.findIndex((item) => {
    const full = estimate >= maxBytes || raw + item.raw > RawBytes
    raw += item.raw
    estimate += item.estimate
    return full
  })
  return candidates.slice(0, Math.min(Math.max(end === -1 ? candidates.length : end, 1), MaxMessages))
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    const all = <T>(query: SQL) => db.all<T>(query).pipe(Effect.orDie)
    // SQLite before 3.43, such as the one in macOS 13, has no octet_length. Measuring then reads the whole value.
    const octets = yield* db.get(sql`SELECT octet_length('')`).pipe(
      Effect.as((column: SQL) => sql`octet_length(${column})`),
      Effect.catchCause((cause) =>
        Cause.hasInterrupts(cause)
          ? Effect.interrupt
          : Effect.succeed((column: SQL) => sql`length(CAST(${column} AS BLOB))`),
      ),
    )

    const exists = (sessionID: SessionSchema.ID) =>
      all(sql`SELECT 1 FROM session_v2 WHERE id = ${sessionID}`).pipe(Effect.map((rows) => rows.length > 0))

    /** Oldest first. Rows stay as text, to be parsed after the transaction every other query waits for. */
    const read = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, ids: ReadonlyArray<SessionMessage.ID>) {
      const messages = yield* all<Omit<SessionHistory.StoredRow, "parts">>(sql`
        SELECT m.id, m.session_id, m.type, m.seq, m.time_created, m.time_updated, m.data
        FROM ${each(ids)} session_message AS m ON m.id = each.value
        WHERE m.session_id = ${sessionID} ORDER BY m.seq
      `)
      const parts = Map.groupBy(
        yield* all<{ message_id: string; data: string }>(sql`
          SELECT p.message_id, p.data
          FROM ${each(messages.map((row) => row.id))} session_part AS p ON p.message_id = each.value
          ORDER BY p.message_id, p.ordinal
        `),
        (part) => part.message_id,
      )
      const rows = messages.map((row) => ({ ...row, parts: parts.get(row.id)?.map((part) => part.data) ?? [] }))
      const media = yield* SessionBlob.ownRefs(
        db,
        sessionID,
        rows.flatMap((row) => ([row.data, ...row.parts].some((data) => data.includes('"media:')) ? [row.id] : [])),
      )
      return rows.map(
        (row): Stored => ({
          row,
          // Read along with the rows, so a text that ends meanwhile is either here or stored.
          context: { text: LiveText.get(row.id), calls: LiveToolMetadata.get(row.id), media: media.get(row.id) },
        }),
      )
    })

    const newest = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, before: number, maxBytes: number) {
      const part = octets(sql`p.data`)
      const candidates = yield* all<Candidate>(sql`
        SELECT m.id, m.data_bytes + coalesce(sum(${part}), 0) AS raw,
          CASE m.type WHEN 'user' THEN min(m.data_bytes, 8000) ELSE 400 END + coalesce(
            sum(CASE p.type WHEN 'text' THEN ${part} WHEN 'reasoning' THEN 150 WHEN 'tool' THEN min(${part}, 600) END),
            0
          ) AS estimate
        FROM (
          SELECT id, seq, type, ${octets(sql`data`)} AS data_bytes FROM session_message
          WHERE session_id = ${sessionID} AND seq < ${before}
          ORDER BY seq DESC LIMIT ${MaxMessages + 1}
        ) AS m LEFT JOIN session_part AS p ON p.message_id = m.id
        GROUP BY m.id ORDER BY m.seq DESC
      `)
      const ids = fitting(candidates, maxBytes).map((item) => item.id)
      return { stored: yield* read(sessionID, ids), more: candidates.length > ids.length }
    })

    const summarize = Effect.fnUntraced(function* ({ row, context }: Stored) {
      return yield* SessionHistory.decodeStored(row, context.media ?? new Map()).pipe(
        Effect.map((message) => [{ seq: row.seq, json: SessionViewer.encode(message, row.seq, context) }]),
        Effect.catchCause((cause) =>
          Cause.hasInterrupts(cause)
            ? Effect.interrupt
            : Effect.logWarning("left a message out of a session view", cause).pipe(
                Effect.annotateLogs({ sessionID: row.session_id, messageID: row.id }),
                Effect.as([]),
              ),
        ),
      )
    })

    const page: Interface["page"] = Effect.fn("SessionViewReader.page")(function* (input) {
      const maxBytes = Math.min(Math.max(input.maxBytes ?? DefaultMaxBytes, MinMaxBytes), MaxMaxBytes)
      let before = input.before ?? Number.MAX_SAFE_INTEGER
      while (true) {
        const found = yield* db
          .transaction(
            () =>
              Effect.gen(function* () {
                return (yield* exists(input.sessionID)) ? yield* newest(input.sessionID, before, maxBytes) : undefined
              }),
            { behavior: "deferred" },
          )
          .pipe(Effect.orDie)
        if (!found) return yield* new NotFoundError({ sessionID: input.sessionID })
        const messages = (yield* Effect.forEach(found.stored, summarize)).flat()
        const oldest = found.stored[0]?.row.seq
        // None of these could be decoded, so look before them.
        if (messages.length === 0 && oldest !== undefined && found.more) {
          before = oldest
          continue
        }
        let bytes = 0
        const cut = messages.findLastIndex((message, index) => {
          bytes += Buffer.byteLength(message.json) + 1
          return bytes > maxBytes && index < messages.length - 1
        })
        const kept = messages.slice(cut + 1)
        const next = cut >= 0 ? kept[0]!.seq : found.more ? oldest : undefined
        return `{"messages":[${kept.map((message) => message.json).join()}]${next === undefined ? "" : `,"before":${next}`}}`
      }
    })

    const part: Interface["part"] = Effect.fn("SessionViewReader.part")(function* ({ sessionID, messageID, ordinal }) {
      const found = yield* db
        .transaction(
          () =>
            Effect.gen(function* () {
              return (yield* exists(sessionID)) ? yield* read(sessionID, [messageID]) : undefined
            }),
          { behavior: "deferred" },
        )
        .pipe(Effect.orDie)
      if (!found) return yield* new NotFoundError({ sessionID })
      const missing = new MessageNotFoundError({ sessionID, messageID })
      const [stored] = found
      if (!stored) return yield* missing
      // A message that can't be decoded is in no page either.
      const message = yield* SessionHistory.decodeStored(stored.row, stored.context.media ?? new Map()).pipe(
        Effect.mapError(() => missing),
      )
      const detail = SessionViewer.detail(message, ordinal, stored.context)
      if (!detail) return yield* missing
      return { detailRevision: detail.detailRevision, json: SessionViewer.json(encodeDetail(detail)) }
    })

    return Service.of({ page, part })
  }),
)

const encodeDetail = Schema.encodeSync(SessionView.PartDetail)

// One parameter whatever the number of IDs, so SQLite prepares each statement once. CROSS JOIN makes it look up each
// ID: without statistics it would rather go through the whole session.
const each = (ids: ReadonlyArray<string>) => sql`json_each(${JSON.stringify(ids)}) AS each CROSS JOIN`

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node] })
