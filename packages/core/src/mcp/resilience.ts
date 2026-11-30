export * as McpResilience from "./resilience.js"

import type { Mcp } from "@opencode/schema/mcp"
import { Hash } from "@opencode/util/hash"
import { Schema } from "effect"
import type { McpClient } from "./client.js"
import { McpPool } from "./pool.js"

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

/** Exact connection identity first; a local server can also seed a directory it has not run in yet. */
export const savedKeys = (input: {
  readonly workspaceID: string | undefined
  readonly config: Mcp.ServerConfig
  readonly cwd?: string
  readonly credential?: string
  readonly clientInfo?: { readonly name: string; readonly version: string }
  readonly skills?: boolean
}) => {
  const key = (cwd?: string) =>
    SAVED_PREFIX +
    Hash.sha256(
      JSON.stringify([
        input.workspaceID,
        input.config.type === "remote"
          ? McpPool.catalogKey({
              config: input.config,
              credential: input.credential,
              clientInfo: input.clientInfo,
              skills: input.skills,
            })
          : McpPool.catalogKey({
              config: input.config,
              cwd,
              clientInfo: input.clientInfo,
              skills: input.skills,
            }),
      ]),
    )
  return input.config.type === "local" ? [key(input.cwd), key()] : [key()]
}
