export * as McpResilience from "./resilience.js"

import type { Mcp } from "@opencode/schema/mcp"
import { Hash } from "@opencode/util/hash"
import { and, asc, gt, gte, inArray, lt, lte, or, sql } from "drizzle-orm"
import { Clock, Effect, Schema } from "effect"
import { Database } from "../database/database.js"
import { KV } from "../kv.js"
import { KVTable } from "../kv/sql.js"
import { canonicalJson } from "../util/canonical-json.js"
import type { McpClient } from "./client.js"

export interface Retained {
  readonly tools: ReadonlyArray<McpClient.Tool>
  readonly instructions?: string
  readonly skills: ReadonlyArray<McpClient.Skill>
}

export interface Retry {
  readonly failures: number
  readonly retryAt: number
}

const BACKOFF_MS = 1_000
const MAX_BACKOFF_MS = 10_000

export const nextRetry = (previous: Retry | undefined, now: number): Retry => {
  const failures = (previous?.failures ?? 0) + 1
  return {
    failures,
    retryAt: now + Math.min(BACKOFF_MS * 2 ** (failures - 1), MAX_BACKOFF_MS),
  }
}

const COLD_START_BACKOFF_MS = 2_000
const COLD_START_RETRIES = 6

/** Backoff for a server that never connected: 2s, 8s, 32s, 128s, 512s, 2048s, then no more retries. */
export const nextColdStartRetry = (previous: Retry | undefined, now: number): Retry | undefined => {
  const failures = (previous?.failures ?? 0) + 1
  if (failures > COLD_START_RETRIES) return undefined
  return { failures, retryAt: now + COLD_START_BACKOFF_MS * 4 ** (failures - 1) }
}

export const SAVED_PREFIX = "mcp/tools/"
export const SAVED_TTL_MS = 30 * 24 * 60 * 60 * 1000

const nonEmpty = (map: Readonly<Record<string, string>> | undefined) =>
  map && Object.keys(map).length > 0 ? map : null

/**
 * Cache key for a server's saved tool listing: hashes only fields that can change which tools or instructions
 * are returned, leaving out app version, timeouts, protocol, and OAuth transport settings.
 */
export const savedKey = (input: {
  readonly workspaceID?: string
  readonly config: Mcp.RemoteConfig | Mcp.LocalConfig
  readonly credential?: string
  readonly cwd?: string
}): string =>
  SAVED_PREFIX +
  Hash.sha256(
    canonicalJson(
      input.config.type === "remote"
        ? ({
            workspaceID: input.workspaceID ?? null,
            type: input.config.type,
            url: input.config.url,
            credential: input.credential ?? null,
            headers: nonEmpty(input.config.headers),
            codemode: input.config.codemode !== false,
            // Transport and enablement settings do not change which tools a server lists.
            timeout: null,
            protocol: null,
            oauth: null,
            disabled: null,
            pool: null,
            // Servers that use an identity save no listing, so the key leaves it out and stays as it was.
          } satisfies Record<Exclude<keyof Mcp.RemoteConfig, "identity"> | "workspaceID" | "credential", Schema.Json>)
        : ({
            workspaceID: input.workspaceID ?? null,
            type: input.config.type,
            command: input.config.command,
            cwd: input.cwd ?? null,
            environment: nonEmpty(input.config.environment),
            timeout: null,
            protocol: null,
            disabled: null,
            pool: null,
            codemode: null,
          } satisfies Record<keyof Mcp.LocalConfig | "workspaceID", Schema.Json>),
    ),
  )

const Saved = Schema.Struct({
  updated: Schema.Number,
  instructions: Schema.optional(Schema.String),
  // Checked against the SDK's skill schema when read back (`McpClient.decodeSkills`), since this module can't load the SDK.
  skills: Schema.Array(Schema.Unknown).pipe(Schema.withDecodingDefaultKey(Effect.succeed([]))),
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
  const end = KV.prefixEnd(SAVED_PREFIX)
  // Bound each synchronous SQLite scan, including catalogs with large JSON values.
  // Keep malformed-entry cleanup and the credential-sensitive cache key unchanged.
  const batchSize = 256
  let after: string | undefined
  while (true) {
    const page = yield* database.db
      .select({ key: KVTable.key })
      .from(KVTable)
      .where(
        and(
          gte(KVTable.key, SAVED_PREFIX),
          end === undefined ? undefined : lt(KVTable.key, end),
          after === undefined ? undefined : gt(KVTable.key, after),
        ),
      )
      .orderBy(asc(KVTable.key))
      .limit(batchSize)
      .all()
      .pipe(Effect.orDie)
    if (page.length === 0) return
    yield* database.db
      .delete(KVTable)
      .where(
        and(
          inArray(
            KVTable.key,
            page.map((row) => row.key),
          ),
          // A save that lands after this scan updates time_updated and cannot be removed by it.
          lte(KVTable.time_updated, scannedAt),
          or(lt(KVTable.time_updated, before), sql`json_extract(${KVTable.value}, '$.updated') is null`),
        ),
      )
      .run()
      .pipe(Effect.orDie)
    if (page.length < batchSize) return
    after = page[page.length - 1].key
    yield* Effect.yieldNow
  }
})
