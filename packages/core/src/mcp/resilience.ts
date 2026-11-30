export * as McpResilience from "./resilience.js"

import { and, eq, like, lt, lte, or, sql } from "drizzle-orm"
import { Clock, Effect, Schema } from "effect"
import { Database } from "../database/database.js"
import { KVTable } from "../kv/sql.js"
import type { McpClient } from "./client.js"

export interface Retained {
  readonly tools: ReadonlyArray<McpClient.Tool>
  readonly instructions?: string
}

export interface Retry {
  readonly failures: number
  readonly retryAt: number
}

const BACKOFF_MS = 1_000
const MAX_BACKOFF_MS = 30_000

export const nextRetry = (previous: Retry | undefined, now: number): Retry => {
  const failures = (previous?.failures ?? 0) + 1
  return {
    failures,
    retryAt: now + Math.min(BACKOFF_MS * 2 ** Math.min(failures - 1, 5), MAX_BACKOFF_MS),
  }
}

export const SAVED_PREFIX = "mcp/tools/"
export const SAVED_TTL_MS = 30 * 24 * 60 * 60 * 1000

const Saved = Schema.Struct({
  updated: Schema.Number,
  instructions: Schema.optional(Schema.String),
  tools: Schema.Array(
    Schema.Struct({
      name: Schema.String,
      title: Schema.optional(Schema.String),
      description: Schema.optional(Schema.String),
      inputSchema: Schema.StructWithRest(
        Schema.Struct({
          type: Schema.Literal("object"),
          properties: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
          required: Schema.optional(Schema.mutable(Schema.Array(Schema.String))),
        }),
        [Schema.Record(Schema.String, Schema.Unknown)],
      ),
      outputSchema: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
      annotations: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
      execution: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
      _meta: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
    }),
  ),
})
const SavedJson = Schema.toCodecJson(Saved)
export const decodeSaved = Schema.decodeUnknownOption(SavedJson)
export const encodeSaved = Schema.encodeSync(SavedJson)

export const prune = Effect.fnUntraced(function* (database: Database.Interface) {
  const scannedAt = yield* Clock.currentTimeMillis
  const before = scannedAt - SAVED_TTL_MS
  const rows = yield* database.db
    .select({ key: KVTable.key, time_updated: KVTable.time_updated })
    .from(KVTable)
    .where(like(KVTable.key, `${SAVED_PREFIX}%`))
    .all()
    .pipe(Effect.orDie)
  yield* Effect.forEach(
    rows,
    (row) =>
      database.db
        .delete(KVTable)
        .where(
          and(
            eq(KVTable.key, row.key),
            // A save that lands after this scan updates time_updated and cannot be removed by it.
            lte(KVTable.time_updated, scannedAt),
            or(lt(KVTable.time_updated, before), sql`json_extract(${KVTable.value}, '$.updated') is null`),
          ),
        )
        .run()
        .pipe(Effect.orDie),
    { discard: true },
  )
})
