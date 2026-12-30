export * as SessionBackground from "./background.js"

import type { Kind, Status } from "@opencode/schema/job"
import { ShellPersistent } from "@opencode/schema/shell-persistent"
import { sql } from "drizzle-orm"
import { DateTime, Effect } from "effect"
import { CodeModeAgents } from "../codemode/agents.js"
import type { Database } from "../database/database.js"
import type { Job } from "../job.js"
import type { OutstandingItem } from "../job/recovery.js"
import { SessionSchema } from "./schema.js"
import { SessionSide } from "./side.js"
import { SessionInboxTable, SessionTable } from "./sql.js"

export type Lookup = {
  readonly get: (
    sessionID: SessionSchema.ID,
  ) => Effect.Effect<
    { readonly parentID?: SessionSchema.ID; readonly agent?: string; readonly title?: string } | undefined
  >
}

export type { OutstandingItem }

type ListFilter = {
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
 * Persistent shells are included here because stopping a subagent must stop everything
 * it owns; report holding filters them out in `blocking`.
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
  const owned = yield* Effect.filter(
    yield* jobs.runningBackground,
    (recovery) =>
      descends(store, parents, recovery.kind === "subagent" ? recovery.parentSessionID : recovery.sessionID, sessionID),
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

type BlockingItem =
  | { readonly kind: "job"; readonly id?: string; readonly recovery: Job.Recovery }
  | {
      readonly kind: "inbox"
      readonly sessionID: SessionSchema.ID
      readonly itemType: "user" | "synthetic"
      readonly delivery: "steer" | "queue"
    }
  | { readonly kind: "active"; readonly sessionID: SessionSchema.ID }

type PendingInboxSource = {
  readonly list: (sessionID: SessionSchema.ID) => Effect.Effect<
    ReadonlyArray<{
      readonly type: string
      readonly delivery: string
      readonly time: { readonly created: DateTime.DateTime }
    }>
  >
  readonly children: (sessionID: SessionSchema.ID) => Effect.Effect<ReadonlyArray<SessionSchema.ID>>
}

const pendingInTree = Effect.fnUntraced(function* (
  sessionID: SessionSchema.ID,
  source: PendingInboxSource,
): Effect.fn.Return<ReadonlyArray<PendingInbox>> {
  const queue = [sessionID]
  const seen = new Set<SessionSchema.ID>()
  const rows: Array<{ readonly item: PendingInbox; readonly order: number; readonly index: number }> = []
  let index = 0
  while (queue.length > 0) {
    const current = queue.shift()!
    if (seen.has(current)) continue
    seen.add(current)
    const pending = yield* source.list(current)
    for (const row of pending) {
      if (row.type !== "user" && row.type !== "synthetic") continue
      if (row.delivery !== "steer" && row.delivery !== "queue") continue
      rows.push({
        item: {
          sessionID: current,
          type: row.type,
          delivery: row.delivery,
        },
        order: DateTime.toEpochMillis(row.time.created),
        index: index++,
      })
    }
    const children = yield* source.children(current)
    for (const child of children) if (!seen.has(child)) queue.push(child)
  }
  return rows
    .toSorted((a, b) => a.order - b.order || a.index - b.index)
    .map((entry) => entry.item)
})

/** Pending promotable inbox prompts in a Session's subtree, oldest first. */
export const pendingInbox = Effect.fn("SessionBackground.pendingInbox")(function* (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
) {
  // Walk the subtree in one query (UNION matches the visited set and guards cycles) and join
  // session_inbox directly so large subtrees stay under SQLite's bound-parameter limit.
  // Exclude side threads in the recursive branch, matching SessionStore.list.
  const rows = yield* db
    .all<{ sessionID: SessionSchema.ID; type: string; delivery: string }>(sql`
      WITH RECURSIVE subtree(id) AS (
        SELECT ${sessionID}
        UNION
        SELECT child.id
        FROM ${SessionTable} AS child
        JOIN subtree ON child.parent_id = subtree.id
        WHERE child.fork_session_id IS NULL
          OR child.metadata IS NULL
          OR json_type(child.metadata, ${SessionSide.METADATA_PATH}) IS NOT 'true'
      )
      SELECT i.session_id AS sessionID, i.type AS type, i.delivery AS delivery
      FROM ${SessionInboxTable} AS i
      JOIN subtree ON i.session_id = subtree.id
      WHERE i.type IN ('user', 'synthetic')
        AND i.delivery IN ('steer', 'queue')
      ORDER BY i.enqueued_seq ASC
    `)
    .pipe(Effect.orDie)
  return rows.flatMap((row): PendingInbox[] => {
    if (row.type !== "user" && row.type !== "synthetic") return []
    if (row.delivery !== "steer" && row.delivery !== "queue") return []
    return [{ sessionID: row.sessionID, type: row.type, delivery: row.delivery }]
  })
})

/** Pending promotable inbox prompts in a Session's subtree through caller-provided session lookups. */
export const pendingInboxTree = Effect.fn("SessionBackground.pendingInboxTree")(function* (
  sessionID: SessionSchema.ID,
  source: {
    readonly inbox: (sessionID: SessionSchema.ID) => Effect.Effect<
      ReadonlyArray<{
        readonly type: string
        readonly delivery: string
        readonly time: { readonly created: DateTime.DateTime }
      }>
    >
    readonly children: (sessionID: SessionSchema.ID) => Effect.Effect<ReadonlyArray<SessionSchema.ID>>
  },
) {
  return yield* pendingInTree(sessionID, { list: source.inbox, children: source.children })
})

type BlockingDeps = {
  readonly jobs: Pick<Job.Interface, "unacknowledgedBackground"> & { readonly get?: Job.Interface["get"] }
  readonly store: Lookup
  readonly active?: ReadonlySet<SessionSchema.ID> | Effect.Effect<ReadonlySet<SessionSchema.ID>>
  readonly pending?: (sessionID: SessionSchema.ID) => Effect.Effect<ReadonlyArray<PendingInbox>>
}

/**
 * Unfinished non-persistent work owned by a Session or its descendants, in the order:
 * unacknowledged background jobs (!consumed), pending promotable inbox prompts, then
 * active non-stopping descendants. Persistent shell jobs are skipped at every level.
 * An effect `active` is evaluated after pending inbox rows so a concurrent settle and
 * promotion cannot be missed by an older snapshot.
 */
export const blocking = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, deps: BlockingDeps) {
  const parents = new Map<SessionSchema.ID, SessionSchema.ID | null>()
  const owned = yield* Effect.filter(
    yield* deps.jobs.unacknowledgedBackground,
    ({ recovery }) =>
      recovery.kind === "shell" && ShellPersistent.isMarked(recovery)
        ? Effect.succeed(false)
        : descends(
            deps.store,
            parents,
            recovery.kind === "subagent" ? recovery.parentSessionID : recovery.sessionID,
            sessionID,
          ),
  )
  const items: BlockingItem[] = owned.map(({ id, recovery }) => ({ kind: "job" as const, id, recovery }))
  if (deps.pending) {
    const pendingItems = yield* deps.pending(sessionID)
    for (const item of pendingItems) {
      items.push({
        kind: "inbox",
        sessionID: item.sessionID,
        itemType: item.type,
        delivery: item.delivery,
      })
    }
  }
  const active =
    deps.active === undefined ? undefined : Effect.isEffect(deps.active) ? yield* deps.active : deps.active
  if (active && active.size > 0) {
    for (const activeID of active) {
      if (activeID === sessionID || CodeModeAgents.isStopping(activeID)) continue
      const tracked = deps.jobs.get ? yield* deps.jobs.get(activeID) : undefined
      if (tracked?.status === "cancelled") continue
      if (!(yield* descends(deps.store, parents, activeID, sessionID))) continue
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
