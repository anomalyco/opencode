export * as SessionBackground from "./background.js"

import type { Kind, Status } from "@opencode/schema/job"
import { ShellPersistent } from "@opencode/schema/shell-persistent"
import { sql } from "drizzle-orm"
import { Effect } from "effect"
import { CodeModeAgents } from "../codemode/agents.js"
import type { Database } from "../database/database.js"
import type { Job } from "../job.js"
import type { OutstandingItem } from "../job/recovery.js"
import { SessionSchema } from "./schema.js"

export type Lookup = {
  readonly get: (
    sessionID: SessionSchema.ID,
  ) => Effect.Effect<
    { readonly parentID?: SessionSchema.ID; readonly agent?: string; readonly title?: string } | undefined
  >
}

export type { OutstandingItem }

export type ListFilter = {
  readonly sessionID?: SessionSchema.ID
  readonly kind?: Kind
  readonly status?: Status
  readonly descendants?: boolean
}

/**
 * Background jobs still running for a Session or any of its descendants. A child's own
 * background shell counts even after the child reported to its parent: its notice wakes
 * the child again, so the child's work is not finished.
 *
 * `active` adds executions that hold a claim right now, such as a subagent mid-turn
 * whose Job record already settled. Only descendants are added, and a child already
 * represented by a running background job is not repeated.
 */
export const outstanding = Effect.fnUntraced(function* (
  jobs: Pick<Job.Interface, "runningBackground"> & { readonly get?: Job.Interface["get"] },
  store: Lookup,
  sessionID: SessionSchema.ID,
  active?: ReadonlySet<SessionSchema.ID>,
) {
  const parents = new Map<SessionSchema.ID, SessionSchema.ID | null>()
  const owned = yield* Effect.filter(yield* jobs.runningBackground, (recovery) =>
    recovery.kind === "shell" && ShellPersistent.isMarked(recovery)
      ? Effect.succeed(false)
      : descends(store, parents, recovery.kind === "subagent" ? recovery.parentSessionID : recovery.sessionID, sessionID),
  )
  const items: OutstandingItem[] = owned.map((recovery) => {
    if (recovery.kind === "codemode") return recovery
    if (recovery.kind === "shell")
      return {
        kind: "shell" as const,
        sessionID: recovery.sessionID,
        shellID: recovery.shellID,
        command: recovery.command,
      }
    if (recovery.kind === "image")
      return { kind: "image" as const, sessionID: recovery.sessionID, path: recovery.path, model: recovery.model }
    if (recovery.kind === "video") return { kind: "video" as const, sessionID: recovery.sessionID, path: recovery.path }
    return {
      kind: "subagent" as const,
      sessionID: recovery.parentSessionID,
      childSessionID: recovery.childSessionID,
      agent: recovery.agent,
      description: recovery.description,
    }
  })
  if (!active || active.size === 0) return items
  const children = new Set(items.flatMap((item) => (item.kind === "subagent" ? [item.childSessionID] : [])))
  for (const activeID of active) {
    if (activeID === sessionID || children.has(activeID)) continue
    // A cancelled child may still be draining while it cleans up.
    const tracked = jobs.get ? yield* jobs.get(activeID) : undefined
    if (tracked?.status === "cancelled") continue
    if (!(yield* descends(store, parents, activeID, sessionID))) continue
    const info = yield* store.get(activeID)
    if (!info?.parentID) continue
    items.push({
      kind: "subagent",
      sessionID: info.parentID,
      childSessionID: activeID,
      agent: info.agent ?? "subagent",
      description: info.title ?? "Subagent",
    })
  }
  return items
})

export type PendingInbox = {
  readonly sessionID: SessionSchema.ID
  readonly type: "user" | "synthetic"
  readonly delivery: "steer" | "queue"
}

export type BlockingItem =
  | { readonly kind: "job"; readonly recovery: Job.Recovery }
  | {
      readonly kind: "inbox"
      readonly sessionID: SessionSchema.ID
      readonly itemType: "user" | "synthetic"
      readonly delivery: "steer" | "queue"
    }
  | { readonly kind: "active"; readonly sessionID: SessionSchema.ID }

/** Pending promotable inbox prompts in a Session's subtree, oldest first. */
export const pendingInbox = Effect.fn("SessionBackground.pendingInbox")(function* (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
) {
  const rows = yield* db
    .all<{ sessionID: string; type: string; delivery: string }>(
      sql`
        WITH RECURSIVE subtree(id) AS (
          SELECT id FROM session_v2 WHERE id = ${sessionID}
          UNION ALL
          SELECT s.id FROM session_v2 s JOIN subtree t ON s.parent_id = t.id
        )
        SELECT i.session_id AS sessionID, i.type AS type, i.delivery AS delivery
        FROM session_inbox i JOIN subtree t ON i.session_id = t.id
        WHERE i.type IN ('user', 'synthetic')
        ORDER BY i.enqueued_seq
      `,
    )
    .pipe(Effect.orDie)
  return rows.map(
    (row): PendingInbox => ({
      sessionID: SessionSchema.ID.make(row.sessionID),
      type: row.type === "user" ? "user" : "synthetic",
      delivery: row.delivery === "steer" ? "steer" : "queue",
    }),
  )
})

/**
 * Unfinished non-persistent work owned by a Session or its descendants, in the order:
 * unacknowledged background jobs (!consumed), pending promotable inbox prompts, then
 * active non-stopping descendants. Persistent shell jobs are skipped at every level.
 */
export const blocking = Effect.fnUntraced(function* (
  jobs: Pick<Job.Interface, "unacknowledgedBackground"> & {
    readonly runningBackground?: Effect.Effect<readonly Job.Recovery[]>
    readonly get?: Job.Interface["get"]
  },
  store: Lookup,
  sessionID: SessionSchema.ID,
  active?: ReadonlySet<SessionSchema.ID>,
  pending?: (sessionID: SessionSchema.ID) => Effect.Effect<ReadonlyArray<PendingInbox>>,
) {
  const parents = new Map<SessionSchema.ID, SessionSchema.ID | null>()
  const owned = yield* Effect.filter(
    yield* jobs.unacknowledgedBackground,
    (recovery) =>
      recovery.kind === "shell" && ShellPersistent.isMarked(recovery)
        ? Effect.succeed(false)
        : descends(store, parents, recovery.kind === "subagent" ? recovery.parentSessionID : recovery.sessionID, sessionID),
  )
  const items: BlockingItem[] = owned.map((recovery) => ({ kind: "job" as const, recovery }))
  if (pending) {
    const pendingItems = yield* pending(sessionID)
    for (const item of pendingItems) {
      items.push({
        kind: "inbox",
        sessionID: item.sessionID,
        itemType: item.type,
        delivery: item.delivery,
      })
    }
  }
  if (active && active.size > 0) {
    for (const activeID of active) {
      if (activeID === sessionID || CodeModeAgents.isStopping(activeID)) continue
      const tracked = jobs.get ? yield* jobs.get(activeID) : undefined
      if (tracked?.status === "cancelled") continue
      if (!(yield* descends(store, parents, activeID, sessionID))) continue
      items.push({ kind: "active", sessionID: activeID })
    }
  }
  return items
})

/** Active and unconsumed background jobs matching the requested Session, kind, status, and descendant scope. */
export const list = Effect.fn("SessionBackground.list")(function* (
  jobs: Pick<Job.Interface, "backgroundJobs">,
  store: Lookup,
  filter: ListFilter = {},
) {
  const items = (yield* jobs.backgroundJobs).filter(
    (item) =>
      (filter.kind === undefined || item.kind === filter.kind) &&
      (filter.status === undefined || item.status === filter.status),
  )
  if (filter.sessionID === undefined) return items
  const sessionID = filter.sessionID
  if (!filter.descendants) return items.filter((item) => item.sessionID === sessionID)
  const parents = new Map<SessionSchema.ID, SessionSchema.ID | null>()
  return yield* Effect.filter(items, (item) => descends(store, parents, item.sessionID, sessionID))
})

const descends = Effect.fnUntraced(function* (
  store: Lookup,
  parents: Map<SessionSchema.ID, SessionSchema.ID | null>,
  from: SessionSchema.ID,
  ancestor: SessionSchema.ID,
) {
  const seen = new Set<SessionSchema.ID>()
  let current: SessionSchema.ID | undefined = from
  while (current !== undefined && !seen.has(current)) {
    if (current === ancestor) return true
    seen.add(current)
    const cached = parents.get(current)
    if (cached !== undefined) {
      current = cached ?? undefined
      continue
    }
    const parentID = (yield* store.get(current))?.parentID
    parents.set(current, parentID ?? null)
    current = parentID
  }
  return false
})
