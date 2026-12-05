import { Schema } from "effect"
import { optional } from "./schema.js"

/**
 * Host-supplied session annotations, durable and opaque to core. Keys are
 * arbitrary; values must be JSON-serializable. Children and forks inherit
 * the parent's current metadata unless the creator supplies its own.
 */
export const SessionMetadata = Schema.Record(Schema.String, Schema.Json).annotate({
  identifier: "Session.Metadata",
})
export type SessionMetadata = typeof SessionMetadata.Type

/** Experimental: values replace their metadata key, and null removes it. */
export const SessionMetadataPatch = Schema.Record(Schema.String, Schema.NullOr(Schema.Json)).annotate({
  identifier: "Session.MetadataPatch",
})
export type SessionMetadataPatch = typeof SessionMetadataPatch.Type

/** A target Console accepted for waking its owner session, with its expiry as epoch milliseconds. */
export interface ConsoleWatch extends Schema.Schema.Type<typeof ConsoleWatch> {}
export const ConsoleWatch = Schema.Struct({
  id: Schema.String,
  /** Identifies the owner because children and forks inherit session metadata. */
  sessionID: Schema.String,
  label: Schema.String,
  url: optional(Schema.String),
  expiresAt: Schema.Finite,
}).annotate({ identifier: "Session.Metadata.ConsoleWatch" })

/** The watches Console currently accepts for a session. */
export const ConsoleWatchList = Schema.Array(ConsoleWatch)

/** OpenCode Console's projection of its accepted watches; not an agent's claim that it is waiting. */
export const ConsoleWatches = "console.watches"
