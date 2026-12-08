export * as SessionCwdStore from "./cwd-store.js"

import { eq } from "drizzle-orm"
import { Effect, Option, Schema } from "effect"
import type { Database } from "../database/database.js"
import { Environment } from "../environment/index.js"
import type { SessionSchema } from "./schema.js"
import { SessionTable } from "./sql.js"

// Experimental storage inside session_v2.metadata so these stay internal with zero DB migration.
// Stripped from public Session.Info.metadata and preserved across MetadataUpdated.
const cwdKey = "$opencode_experimental_cwd"
// Set when the client that created the session, or its parent, draws MCP App views.
const mcpAppsKey = "$opencode_experimental_mcp_apps"
const internalKeys = [cwdKey, mcpAppsKey]
const decodePlace = Schema.decodeUnknownOption(Environment.Place)

export interface Internal {
  readonly cwd?: Environment.Place
  readonly mcpApps?: boolean
}

export function readStored(metadata: SessionSchema.Metadata | null | undefined): Internal & {
  readonly metadata: SessionSchema.Metadata | undefined
} {
  if (!metadata) return { metadata: undefined }
  if (!internalKeys.some((key) => Object.hasOwn(metadata, key))) return { metadata }
  const rest = Object.fromEntries(Object.entries(metadata).filter(([key]) => !internalKeys.includes(key)))
  return {
    cwd: Object.hasOwn(metadata, cwdKey) ? Option.getOrUndefined(decodePlace(metadata[cwdKey])) : undefined,
    mcpApps: metadata[mcpAppsKey] === true,
    metadata: Object.keys(rest).length > 0 ? rest : undefined,
  }
}

export function writeStored(
  metadata: SessionSchema.Metadata | null | undefined,
  internal: Internal,
): SessionSchema.Metadata | null {
  if (!internal.cwd && !internal.mcpApps && !internalKeys.some((key) => Object.hasOwn(metadata ?? {}, key)))
    return metadata ?? null
  const clean = Object.fromEntries(Object.entries(metadata ?? {}).filter(([key]) => !internalKeys.includes(key)))
  const next = {
    ...clean,
    ...(internal.cwd ? { [cwdKey]: internal.cwd } : {}),
    ...(internal.mcpApps ? { [mcpAppsKey]: true } : {}),
  }
  return Object.keys(next).length > 0 ? next : null
}

export const readInternal = Effect.fnUntraced(function* (db: Database.Interface["db"], sessionID: SessionSchema.ID) {
  const row = yield* db
    .select({ metadata: SessionTable.metadata })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(Effect.orDie)
  return readStored(row?.metadata)
})

export const read = Effect.fn("SessionCwd.read")(function* (db: Database.Interface["db"], sessionID: SessionSchema.ID) {
  return (yield* readInternal(db, sessionID)).cwd
})

/** Whether the session's client draws MCP App views; see the `mcp_apps` flag. */
export const readMcpApps = Effect.fn("SessionCwd.readMcpApps")(function* (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
) {
  return (yield* readInternal(db, sessionID)).mcpApps === true
})

const update = Effect.fnUntraced(function* (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
  change: (existing: Internal) => Internal | undefined,
) {
  const row = yield* db
    .select({ metadata: SessionTable.metadata })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(Effect.orDie)
  if (!row) return
  const next = change(readStored(row.metadata))
  if (!next) return
  yield* db
    .update(SessionTable)
    .set({ metadata: writeStored(row.metadata, next) })
    .where(eq(SessionTable.id, sessionID))
    .run()
    .pipe(Effect.orDie)
})

export const write = Effect.fn("SessionCwd.write")(function* (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
  cwd: Environment.Place | undefined,
) {
  yield* update(db, sessionID, (existing) =>
    existing.cwd?.absolute === cwd?.absolute && existing.cwd?.environment.id === cwd?.environment.id
      ? undefined
      : { ...existing, cwd },
  )
})

export const writeMcpApps = Effect.fn("SessionCwd.writeMcpApps")(function* (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
) {
  yield* update(db, sessionID, (existing) => (existing.mcpApps ? undefined : { ...existing, mcpApps: true }))
})
