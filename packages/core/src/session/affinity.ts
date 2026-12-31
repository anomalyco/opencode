export * as SessionAffinity from "./affinity.js"

import { eq } from "drizzle-orm"
import { Effect } from "effect"
import type { Database } from "../database/database.js"
import type { SessionSchema } from "./schema.js"
import { SessionTable } from "./sql.js"

type DatabaseService = Database.Interface["db"]
type Link = Pick<SessionSchema.Info, "id" | "parentID" | "fork">

/** One-hop fallback when only a Session snapshot is available. */
export const get = (session: Link) => session.parentID ?? session.fork?.sessionID ?? session.id

/**
 * Resolves the root Session ID for provider cache routing from `session_v2`.
 * Uses persisted `cache_root_id` in one lookup when present, and walks legacy rows whose `cache_root_id` is null.
 */
export const root = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  let current = sessionID
  const seen = new Set<SessionSchema.ID>()
  while (!seen.has(current)) {
    seen.add(current)
    const row = yield* db
      .select({
        root: SessionTable.cache_root_id,
        parent: SessionTable.parent_id,
        fork: SessionTable.fork_session_id,
      })
      .from(SessionTable)
      .where(eq(SessionTable.id, current))
      .get()
      .pipe(Effect.orDie)
    if (!row) return current
    if (row.root) return row.root
    const next = row.parent ?? row.fork
    if (!next) return current
    current = next
  }
  return current
})

/** Resolves the cache-routing Session ID for `session`, skipping the database for root sessions. */
export const resolve = Effect.fnUntraced(function* (db: DatabaseService, session: Link) {
  const next = session.parentID ?? session.fork?.sessionID
  if (!next) return session.id
  const row = yield* db
    .select({
      root: SessionTable.cache_root_id,
      parent: SessionTable.parent_id,
      fork: SessionTable.fork_session_id,
    })
    .from(SessionTable)
    .where(eq(SessionTable.id, session.id))
    .get()
    .pipe(Effect.orDie)
  if (row?.root) return row.root
  return yield* root(db, row?.parent ?? row?.fork ?? next)
})

/** Walks `parentID ?? fork.sessionID` through a caller-supplied loader (used by hooks without `x-session-affinity`). */
export const walk = Effect.fnUntraced(function* (
  sessionID: SessionSchema.ID,
  load: (id: SessionSchema.ID) => Effect.Effect<Link | undefined>,
  initial?: Link,
) {
  let current = sessionID
  let session = initial
  const seen = new Set<SessionSchema.ID>()
  while (!seen.has(current)) {
    seen.add(current)
    const info = session ?? (yield* load(current))
    session = undefined
    if (!info) return current
    const next = info.parentID ?? info.fork?.sessionID
    if (!next) return current
    current = next
  }
  return current
})
