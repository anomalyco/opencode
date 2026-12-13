export * as Task from "./task.js"

import { and, asc, eq, inArray, or } from "drizzle-orm"
import { Identifier } from "@opencode/schema/identifier"
import type { ProjectID } from "@opencode/schema/project-id"
import { Context, Effect, Layer, Schema } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Database } from "./database/database.js"
import type { SessionSchema } from "./session/schema.js"
import { TaskDependencyTable, TaskMetadata, TaskStatuses, TaskTable } from "./task/sql.js"

export const Status = Schema.Literals([...TaskStatuses])
export type Status = typeof Status.Type

/** The status values task.update accepts: the stored three plus the write-only "deleted" removal. */
export const UpdateStatus = Schema.Union([Status, Schema.Literal("deleted")])
export type UpdateStatus = typeof UpdateStatus.Type

export const Info = Schema.Struct({
  id: Schema.String.annotate({ description: "Task id" }),
  projectID: Schema.String.annotate({ description: "Project the task belongs to" }),
  sessionID: Schema.optionalKey(Schema.String).annotate({ description: "Session that created the task" }),
  subject: Schema.String.annotate({ description: "One-line summary of the task" }),
  description: Schema.optionalKey(Schema.String).annotate({ description: "Longer description" }),
  status: Status.annotate({ description: "Task status" }),
  owner: Schema.optionalKey(Schema.String).annotate({ description: "Session working the task" }),
  activeForm: Schema.optionalKey(Schema.String).annotate({
    description: "Present-continuous form shown while the task is in_progress",
  }),
  metadata: Schema.optionalKey(Schema.Record(Schema.String, Schema.Json)).annotate({
    description: "Arbitrary JSON metadata attached to the task",
  }),
  blockedBy: Schema.Array(Schema.String).annotate({
    description: "Tasks that must complete before this one can start (open blockers only)",
  }),
  blocks: Schema.Array(Schema.String).annotate({
    description: "Tasks waiting on this one to complete",
  }),
  time: Schema.Struct({
    created: Schema.Number.annotate({ description: "Creation time in milliseconds since the Unix epoch" }),
    updated: Schema.Number.annotate({ description: "Last update time in milliseconds since the Unix epoch" }),
  }),
})
export type Info = typeof Info.Type

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("@opencode/Task/NotFoundError", {
  taskID: Schema.String,
}) {}

export interface CreateInput {
  readonly projectID: ProjectID
  readonly sessionID?: SessionSchema.ID
  readonly subject: string
  readonly description?: string
  readonly status?: Status
  readonly owner?: SessionSchema.ID
  readonly activeForm?: string
  readonly metadata?: TaskMetadata
}

export interface UpdateInput {
  readonly id: string
  readonly projectID?: ProjectID
  readonly subject?: string
  readonly description?: string
  /** "deleted" is write-only: it permanently removes the task instead of storing a status. */
  readonly status?: UpdateStatus
  readonly owner?: SessionSchema.ID
  readonly activeForm?: string
  /** Merged key-by-key onto the stored map; a null value deletes the key. */
  readonly metadata?: TaskMetadata
  /** Dependency edges to add: tasks that cannot start until this one completes. */
  readonly addBlocks?: ReadonlyArray<string>
  /** Dependency edges to add: tasks that must complete before this one can start. */
  readonly addBlockedBy?: ReadonlyArray<string>
}

export interface ListInput {
  readonly projectID?: ProjectID
  readonly status?: Status
  readonly limit?: number
}

export interface Interface {
  readonly create: (input: CreateInput) => Effect.Effect<Info>
  readonly get: (input: { readonly id: string; readonly projectID?: ProjectID }) => Effect.Effect<Info, NotFoundError>
  readonly list: (input?: ListInput) => Effect.Effect<ReadonlyArray<Info>>
  readonly update: (input: UpdateInput) => Effect.Effect<Info, NotFoundError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Task") {}

const DEFAULT_LIMIT = 50
const MAX_LIMIT = 200

type Deps = { readonly blockedBy: ReadonlyArray<string>; readonly blocks: ReadonlyArray<string> }

const toInfo = (row: typeof TaskTable.$inferSelect, deps?: Deps): Info => ({
  id: row.id,
  projectID: row.project_id,
  ...(row.session_id !== null && row.session_id !== undefined ? { sessionID: row.session_id } : {}),
  subject: row.subject,
  ...(row.description !== null && row.description !== undefined ? { description: row.description } : {}),
  status: row.status,
  ...(row.owner !== null && row.owner !== undefined ? { owner: row.owner } : {}),
  ...(row.active_form !== null && row.active_form !== undefined ? { activeForm: row.active_form } : {}),
  ...(row.metadata !== null && row.metadata !== undefined ? { metadata: row.metadata } : {}),
  blockedBy: deps?.blockedBy ?? [],
  blocks: deps?.blocks ?? [],
  time: { created: row.time_created, updated: row.time_updated },
})

const make = Effect.gen(function* () {
  const db = (yield* Database.Service).db

  const findRow = (id: string, projectID?: ProjectID) =>
    db
      .select()
      .from(TaskTable)
      .where(eq(TaskTable.id, id))
      .get()
      .pipe(
        Effect.orDie,
        Effect.flatMap((row) =>
          row === undefined || (projectID !== undefined && row.project_id !== projectID)
            ? Effect.fail(new NotFoundError({ taskID: id }))
            : Effect.succeed(row),
        ),
      )

  /**
   * Derives both dependency directions for the given tasks from the edge table. An edge counts only
   * while its OTHER endpoint is not completed, so completing a task removes it from its dependents'
   * blockedBy and reopening puts it back; arrays are sorted for determinism.
   */
  const dependenciesFor = (ids: ReadonlyArray<string>) =>
    Effect.gen(function* () {
      const result: Record<string, { blockedBy: string[]; blocks: string[] }> = {}
      for (const id of ids) result[id] = { blockedBy: [], blocks: [] }
      if (ids.length === 0) return result
      const edges = yield* db
        .select()
        .from(TaskDependencyTable)
        .where(or(inArray(TaskDependencyTable.blocked_id, ids), inArray(TaskDependencyTable.blocking_id, ids)))
        .all()
        .pipe(Effect.orDie)
      if (edges.length === 0) return result
      const endpointIds = [...new Set(edges.flatMap((edge) => [edge.blocked_id, edge.blocking_id]))]
      const rows = yield* db
        .select({ id: TaskTable.id, status: TaskTable.status })
        .from(TaskTable)
        .where(inArray(TaskTable.id, endpointIds))
        .all()
        .pipe(Effect.orDie)
      const statuses = new Map(rows.map((row) => [row.id, row.status]))
      for (const edge of edges) {
        const blocked = result[edge.blocked_id]
        const blocking = result[edge.blocking_id]
        if (blocked !== undefined && statuses.get(edge.blocking_id) !== "completed")
          blocked.blockedBy.push(edge.blocking_id)
        if (blocking !== undefined && statuses.get(edge.blocked_id) !== "completed")
          blocking.blocks.push(edge.blocked_id)
      }
      for (const entry of Object.values(result)) {
        entry.blockedBy.sort()
        entry.blocks.sort()
      }
      return result
    })

  return Service.of({
    create: (input) =>
      Effect.gen(function* () {
        const values = {
          id: Identifier.ascending(),
          project_id: input.projectID,
          session_id: input.sessionID ?? null,
          subject: input.subject,
          description: input.description ?? null,
          status: input.status ?? ("pending" as Status),
          owner: input.owner ?? null,
          active_form: input.activeForm ?? null,
          metadata: input.metadata ?? null,
          time_created: Date.now(),
          time_updated: Date.now(),
        }
        yield* db.insert(TaskTable).values(values).run().pipe(Effect.orDie)
        return toInfo(values)
      }),

    get: (input) =>
      Effect.gen(function* () {
        const row = yield* findRow(input.id, input.projectID)
        const deps = yield* dependenciesFor([row.id])
        return toInfo(row, deps[row.id])
      }),

    list: (input) =>
      Effect.gen(function* () {
        const conditions = []
        if (input?.projectID !== undefined) conditions.push(eq(TaskTable.project_id, input.projectID))
        if (input?.status !== undefined) conditions.push(eq(TaskTable.status, input.status))
        const limit = Math.min(input?.limit ?? DEFAULT_LIMIT, MAX_LIMIT)
        const rows = yield* db
          .select()
          .from(TaskTable)
          .where(conditions.length > 0 ? and(...conditions) : undefined)
          .orderBy(asc(TaskTable.time_created))
          .limit(limit)
          .all()
          .pipe(Effect.orDie)
        if (rows.length === 0) return []
        const deps = yield* dependenciesFor(rows.map((row) => row.id))
        return rows.map((row) => toInfo(row, deps[row.id]))
      }),

    update: (input) =>
      Effect.gen(function* () {
        const row = yield* findRow(input.id, input.projectID)
        if (input.status === "deleted") {
          // Write-only removal: the row and every edge touching it go, so dependents unblock.
          yield* db
            .delete(TaskDependencyTable)
            .where(or(eq(TaskDependencyTable.blocked_id, row.id), eq(TaskDependencyTable.blocking_id, row.id)))
            .run()
            .pipe(Effect.orDie)
          yield* db.delete(TaskTable).where(eq(TaskTable.id, row.id)).run().pipe(Effect.orDie)
          return toInfo(row)
        }
        const set: Partial<typeof TaskTable.$inferInsert> = {}
        if (input.subject !== undefined) set.subject = input.subject
        if (input.description !== undefined) set.description = input.description
        if (input.status !== undefined) set.status = input.status
        if (input.owner !== undefined) set.owner = input.owner
        if (input.activeForm !== undefined) set.active_form = input.activeForm
        if (input.metadata !== undefined) {
          // Merge, never replace: a null value deletes the key, absent keys are untouched.
          const merged: Record<string, Schema.Json> = { ...(row.metadata ?? {}) }
          let changed = false
          for (const [key, value] of Object.entries(input.metadata)) {
            if (value === null) {
              if (Object.hasOwn(merged, key)) {
                delete merged[key]
                changed = true
              }
            } else if (merged[key] !== value) {
              merged[key] = value
              changed = true
            }
          }
          if (changed) set.metadata = merged
        }
        const edges: Array<{ blocked_id: string; blocking_id: string }> = []
        for (const target of input.addBlockedBy ?? [])
          if (target !== row.id) edges.push({ blocked_id: row.id, blocking_id: target })
        for (const target of input.addBlocks ?? [])
          if (target !== row.id) edges.push({ blocked_id: target, blocking_id: row.id })
        const distinct = [...new Map(edges.map((edge) => [`${edge.blocked_id}\u0000${edge.blocking_id}`, edge])).values()]
        if (distinct.length > 0) {
          // Fail closed: every endpoint must exist in the task's own project; the whole update fails otherwise.
          const endpointIds = [...new Set(distinct.flatMap((edge) => [edge.blocked_id, edge.blocking_id]))]
          const found = yield* db
            .select({ id: TaskTable.id })
            .from(TaskTable)
            .where(and(inArray(TaskTable.id, endpointIds), eq(TaskTable.project_id, row.project_id)))
            .all()
            .pipe(Effect.orDie)
          const ids = new Set(found.map((task) => task.id))
          for (const id of endpointIds)
            if (!ids.has(id)) return yield* Effect.fail(new NotFoundError({ taskID: id }))
          // The composite primary key makes re-adding an existing edge a silent no-op.
          yield* db.insert(TaskDependencyTable).values(distinct).onConflictDoNothing().run().pipe(Effect.orDie)
        }
        // Dependency-only edits do not touch the task row, so time_updated stands.
        if (Object.keys(set).length === 0 && distinct.length === 0) {
          const deps = yield* dependenciesFor([row.id])
          return toInfo(row, deps[row.id])
        }
        if (Object.keys(set).length > 0) {
          yield* db.update(TaskTable).set(set).where(eq(TaskTable.id, row.id)).run().pipe(Effect.orDie)
        }
        const next = yield* db.select().from(TaskTable).where(eq(TaskTable.id, row.id)).get().pipe(Effect.orDie)
        const deps = yield* dependenciesFor([row.id])
        return toInfo(next ?? row, deps[row.id])
      }),
  })
})

const layer = Layer.effect(Service, make)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node] })