import { DateTime, Effect, Schema } from "effect"
import { sql } from "drizzle-orm"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import { AbsolutePath, RelativePath } from "../schema.js"
import type { Database } from "../database/database.js"
import { DatabaseBatch } from "../database/batch.js"
import { SessionCwdStore } from "./cwd-store.js"
import { SessionSchema } from "./schema.js"
import { SessionTable } from "./sql.js"
import { PersistedRevert } from "@opencode/schema/session-revert"
import { Money } from "@opencode/schema/money"

const decodeRevert = Schema.decodeUnknownSync(PersistedRevert)

type SubagentRollupRow = {
  rootID: string
  count: number
  cost: number
  input: number
  output: number
  reasoning: number
  cacheRead: number
  cacheWrite: number
}

// Roll up all descendant subagent sessions (arbitrary depth, cycle-safe via UNION) in a single SQLite CTE.
// Forks have parent_id = NULL and are never traversed, so forked histories are never double-counted.
export const subagentRollup = Effect.fn("SessionInfo.subagentRollup")(function* (
  db: Database.Interface["db"],
  sessionIDs: ReadonlyArray<SessionSchema.ID>,
) {
  const result = new Map<SessionSchema.ID, SessionSchema.SubagentUsage>()
  if (sessionIDs.length === 0) return result
  for (const batch of DatabaseBatch.batches([...new Set(sessionIDs)], 1)) {
    const placeholders = sql.join(
      batch.map((id) => sql`${id}`),
      sql`, `,
    )
    const rows = yield* db
      .all<SubagentRollupRow>(
        sql`
        WITH RECURSIVE tree(root_id, id) AS (
          SELECT parent_id, id FROM ${SessionTable} WHERE parent_id IN (${placeholders}) AND id != parent_id
          UNION
          SELECT t.root_id, s.id FROM ${SessionTable} s JOIN tree t ON s.parent_id = t.id WHERE s.id != t.root_id
        )
        SELECT
          t.root_id AS rootID,
          count(*) AS count,
          coalesce(sum(s.cost), 0) AS cost,
          coalesce(sum(s.tokens_input), 0) AS input,
          coalesce(sum(s.tokens_output), 0) AS output,
          coalesce(sum(s.tokens_reasoning), 0) AS reasoning,
          coalesce(sum(s.tokens_cache_read), 0) AS cacheRead,
          coalesce(sum(s.tokens_cache_write), 0) AS cacheWrite
        FROM tree t
        JOIN ${SessionTable} s ON s.id = t.id
        WHERE t.id != t.root_id
        GROUP BY t.root_id
      `,
      )
      .pipe(Effect.orDie)
    for (const row of rows) {
      if (row.count <= 0) continue
      result.set(SessionSchema.ID.make(row.rootID), {
        count: Math.max(0, Math.trunc(row.count)),
        cost: Money.USD.make(Math.max(0, row.cost)),
        tokens: {
          input: Math.max(0, row.input),
          output: Math.max(0, row.output),
          reasoning: Math.max(0, row.reasoning),
          cache: {
            read: Math.max(0, row.cacheRead),
            write: Math.max(0, row.cacheWrite),
          },
        },
      })
    }
  }
  return result
})

export function fromRow(
  row: typeof SessionTable.$inferSelect,
  subagents?: SessionSchema.SubagentUsage,
): SessionSchema.Info {
  return SessionSchema.Info.make({
    id: row.id,
    projectID: row.project_id,
    title: row.title ?? undefined,
    parentID: row.parent_id ?? undefined,
    fork:
      row.fork_session_id && row.fork_boundary
        ? {
            sessionID: row.fork_session_id,
            boundary: row.fork_boundary,
          }
        : undefined,
    agent: row.agent ?? undefined,
    model: row.model
      ? {
          id: Model.ID.make(row.model.id),
          providerID: Provider.ID.make(row.model.providerID),
          variant: Model.VariantID.make(row.model.variant ?? "default"),
        }
      : undefined,
    cost: Money.USD.make(row.cost),
    tokens: {
      input: row.tokens_input,
      output: row.tokens_output,
      reasoning: row.tokens_reasoning,
      cache: {
        read: row.tokens_cache_read,
        write: row.tokens_cache_write,
      },
    },
    experimental: subagents ? { subagents } : undefined,
    location: {
      directory: AbsolutePath.make(row.directory),
      workspaceID: row.workspace_id ?? undefined,
    },
    subpath: row.path ? RelativePath.make(row.path) : undefined,
    metadata: SessionCwdStore.readStored(row.metadata).metadata,
    permissions: row.permission ?? undefined,
    revert: row.revert ? decodeRevert(row.revert) : undefined,
    outcome: row.idle_outcome ?? undefined,
    time: {
      created: DateTime.makeUnsafe(row.time_created),
      updated: DateTime.makeUnsafe(row.time_updated),
      busy: row.time_busy === null ? undefined : DateTime.makeUnsafe(row.time_busy),
      idle: row.time_idle === null ? undefined : DateTime.makeUnsafe(row.time_idle),
      viewed: row.time_viewed === null ? undefined : DateTime.makeUnsafe(row.time_viewed),
      archived: row.time_archived === null ? undefined : DateTime.makeUnsafe(row.time_archived),
    },
  })
}
