export * as Task from "./task.js"

import { and, asc, eq } from "drizzle-orm"
import { Identifier } from "@opencode/schema/identifier"
import type { ProjectID } from "@opencode/schema/project-id"
import { Context, Effect, Layer, Schema } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Database } from "./database/database.js"
import type { SessionSchema } from "./session/schema.js"
import { TaskStatuses, TaskTable } from "./task/sql.js"

export const Status = Schema.Literals([...TaskStatuses])
export type Status = typeof Status.Type

export const Info = Schema.Struct({
  id: Schema.String.annotate({ description: "Task id" }),
  projectID: Schema.String.annotate({ description: "Project the task belongs to" }),
  sessionID: Schema.optionalKey(Schema.String).annotate({ description: "Session that created the task" }),
  subject: Schema.String.annotate({ description: "One-line summary of the task" }),
  description: Schema.optionalKey(Schema.String).annotate({ description: "Longer description" }),
  status: Status.annotate({ description: "Task status" }),
  owner: Schema.optionalKey(Schema.String).annotate({ description: "Session working the task" }),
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
}

export interface UpdateInput {
  readonly id: string
  readonly projectID?: ProjectID
  readonly subject?: string
  readonly description?: string
  readonly status?: Status
  readonly owner?: SessionSchema.ID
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

const toInfo = (row: typeof TaskTable.$inferSelect): Info => ({
  id: row.id,
  projectID: row.project_id,
  ...(row.session_id !== null && row.session_id !== undefined ? { sessionID: row.session_id } : {}),
  subject: row.subject,
  ...(row.description !== null && row.description !== undefined ? { description: row.description } : {}),
  status: row.status,
  ...(row.owner !== null && row.owner !== undefined ? { owner: row.owner } : {}),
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
          time_created: Date.now(),
          time_updated: Date.now(),
        }
        yield* db.insert(TaskTable).values(values).run().pipe(Effect.orDie)
        return toInfo(values)
      }),

    get: (input) => findRow(input.id, input.projectID).pipe(Effect.map(toInfo)),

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
        return rows.map(toInfo)
      }),

    update: (input) =>
      Effect.gen(function* () {
        const row = yield* findRow(input.id, input.projectID)
        const set: Partial<typeof TaskTable.$inferInsert> = {}
        if (input.subject !== undefined) set.subject = input.subject
        if (input.description !== undefined) set.description = input.description
        if (input.status !== undefined) set.status = input.status
        if (input.owner !== undefined) set.owner = input.owner
        if (Object.keys(set).length === 0) return toInfo(row)
        yield* db.update(TaskTable).set(set).where(eq(TaskTable.id, row.id)).run().pipe(Effect.orDie)
        const next = yield* db.select().from(TaskTable).where(eq(TaskTable.id, row.id)).get().pipe(Effect.orDie)
        return toInfo(next ?? row)
      }),
  })
})

const layer = Layer.effect(Service, make)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node] })