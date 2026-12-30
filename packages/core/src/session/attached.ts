export * as SessionAttached from "./attached.js"

import { and, eq, or, sql, type SQL } from "drizzle-orm"
import type { SessionSchema } from "./schema.js"
import { SessionSide } from "./side.js"
import { SessionTable } from "./sql.js"

/** Declarative ownership for a fork attached to its source session (hidden from default lists and search). */
export interface Input {
  readonly source: string
}

const legacySide = sql`(${SessionTable.attached_to_session_id} IS NULL AND ${SessionTable.metadata} IS NOT NULL AND json_type(${SessionTable.metadata}, ${SessionSide.METADATA_PATH}) = 'true')`

/** Excludes attached forks (and legacy `$opencode_experimental_side` rows), short-circuiting before reading JSON. */
export const excluded = sql`(${SessionTable.attached_to_session_id} IS NULL AND (${SessionTable.fork_session_id} IS NULL OR ${SessionTable.metadata} IS NULL OR json_type(${SessionTable.metadata}, ${SessionSide.METADATA_PATH}) IS NOT 'true'))`

/** Matches forks attached to `parentID`, optionally restricted to one `source`. */
export function childrenOf(parentID: SessionSchema.ID, source?: string): SQL {
  const direct =
    source === undefined
      ? eq(SessionTable.attached_to_session_id, parentID)
      : and(eq(SessionTable.attached_to_session_id, parentID), eq(SessionTable.attached_source, source))!
  if (source !== undefined && source !== SessionSide.SOURCE) return direct
  return or(direct, and(eq(SessionTable.fork_session_id, parentID), legacySide))!
}

/** Resolves the owning session of an attached row, including legacy `$opencode_experimental_side` rows. */
export function parentOf(
  row: {
    readonly attached_to_session_id: SessionSchema.ID | null
    readonly attached_source: string | null
    readonly fork_session_id: SessionSchema.ID | null
    readonly metadata: SessionSchema.Metadata | null
  },
  source?: string,
): SessionSchema.ID | undefined {
  if (row.attached_to_session_id)
    return source === undefined || row.attached_source === source ? row.attached_to_session_id : undefined
  if ((source === undefined || source === SessionSide.SOURCE) && row.fork_session_id)
    return SessionSide.readStored(row.metadata).side ? row.fork_session_id : undefined
  return undefined
}

/** Reads the attached-fork source from transient `session.forked` publish metadata. */
export function fromMetadata(metadata: Readonly<Record<string, unknown>> | undefined): string | undefined {
  if (typeof metadata?.attachedSource === "string" && metadata.attachedSource.length > 0) return metadata.attachedSource
  return metadata?.sideThread === true ? SessionSide.SOURCE : undefined
}
