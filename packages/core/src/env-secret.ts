export * as EnvSecret from "./env-secret.js"

import { and, asc, eq, isNull, or } from "drizzle-orm"
import { Context, Effect, Layer, Schema } from "effect"
import { EnvSecret } from "@opencode/schema/env-secret"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Bus } from "./bus.js"
import { Database } from "./database/database.js"
import { EnvSecretTable } from "./env-secret/sql.js"
import type { ProjectSchema } from "./project/schema.js"
import { ProjectTable } from "./project/sql.js"

export const ID = EnvSecret.ID
export type ID = EnvSecret.ID

export const Name = EnvSecret.Name
export type Name = EnvSecret.Name

export const Scope = EnvSecret.Scope
export type Scope = EnvSecret.Scope

export const Summary = EnvSecret.Summary
export type Summary = EnvSecret.Summary

export const SetInput = EnvSecret.SetInput
export type SetInput = EnvSecret.SetInput

export const RemoveInput = EnvSecret.RemoveInput
export type RemoveInput = EnvSecret.RemoveInput


export const Event = EnvSecret.Event

export class InvalidError extends Schema.TaggedError<InvalidError>()("EnvSecret.InvalidError", {
  message: Schema.String,
  field: Schema.optionalKey(Schema.String),
}) {}

export interface ListInput {
  readonly projectID?: ProjectSchema.ID
  readonly scope?: Scope
}

export interface Interface {
  /** Returns write-only metadata summaries for stored secrets. Never exposes secret values. */
  readonly list: (input?: ListInput) => Effect.Effect<Summary[]>
  /** Creates or rotates a stored secret and emits an update event. Never logs the value. */
  readonly set: (input: SetInput) => Effect.Effect<Summary, InvalidError>
  /** Removes a stored secret if present and emits an update event. */
  readonly remove: (input: RemoveInput) => Effect.Effect<void, InvalidError>
  /**
   * Internal-only runtime resolver for shell injection and output scrubbing.
   * Project-scoped secrets override global secrets of the same name.
   */
  readonly resolve: (projectID: ProjectSchema.ID) => Effect.Effect<Record<string, string>>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/EnvSecret") {}

const scopeKey = (scope: Scope, projectID: ProjectSchema.ID | undefined) =>
  scope === "global" ? "global" : `project:${projectID}`

const toSummary = (row: typeof EnvSecretTable.$inferSelect): Summary => ({
  id: row.id,
  name: row.name,
  scope: row.scope,
  ...(row.project_id ? { projectID: row.project_id } : {}),
  timeCreated: row.time_created,
  timeUpdated: row.time_updated,
})

const validateScope = (scope: Scope, projectID: ProjectSchema.ID | undefined) => {
  if (scope === "project" && !projectID)
    return Effect.fail(new InvalidError({ field: "projectID", message: "projectID is required for project-scoped secrets" }))
  if (scope === "global" && projectID !== undefined)
    return Effect.fail(new InvalidError({ field: "projectID", message: "projectID must be omitted for global secrets" }))
  return Effect.void
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    const bus = yield* Bus.Service

    const list = Effect.fn("EnvSecret.list")(function* (input?: ListInput) {
      const where =
        input?.scope === "global"
          ? eq(EnvSecretTable.scope, "global")
          : input?.scope === "project" && input.projectID
            ? and(eq(EnvSecretTable.scope, "project"), eq(EnvSecretTable.project_id, input.projectID))
            : input?.scope === "project"
              ? eq(EnvSecretTable.scope, "project")
              : input?.projectID
                ? or(
                    and(eq(EnvSecretTable.scope, "global"), isNull(EnvSecretTable.project_id)),
                    and(eq(EnvSecretTable.scope, "project"), eq(EnvSecretTable.project_id, input.projectID)),
                  )
                : undefined

      const rows = yield* db
        .select()
        .from(EnvSecretTable)
        .where(where)
        .orderBy(asc(EnvSecretTable.name), asc(EnvSecretTable.scope), asc(EnvSecretTable.time_created))
        .all()
        .pipe(Effect.orDie)

      return rows.map(toSummary)
    })

    const set = Effect.fn("EnvSecret.set")(function* (input: SetInput) {
      yield* validateScope(input.scope, input.projectID)
      if (input.value.length === 0)
        return yield* new InvalidError({ field: "value", message: "Secret value cannot be empty" })

      if (input.scope === "project" && input.projectID) {
        const project = yield* db
          .select({ id: ProjectTable.id })
          .from(ProjectTable)
          .where(eq(ProjectTable.id, input.projectID))
          .get()
          .pipe(Effect.orDie)
        if (!project)
          return yield* new InvalidError({ field: "projectID", message: `Unknown project: ${input.projectID}` })
      }

      const key = scopeKey(input.scope, input.projectID)
      const now = Date.now()
      const projectID = input.scope === "project" ? (input.projectID ?? null) : null
      const row = yield* db
        .insert(EnvSecretTable)
        .values({
          id: ID.create(),
          name: input.name,
          scope: input.scope,
          scope_key: key,
          project_id: projectID,
          value: input.value,
          time_created: now,
          time_updated: now,
        })
        .onConflictDoUpdate({
          target: [EnvSecretTable.scope_key, EnvSecretTable.name],
          set: {
            value: input.value,
            time_updated: now,
          },
        })
        .returning()
        .get()
        .pipe(Effect.orDie)

      yield* Effect.logInfo("env secret stored", {
        name: row.name,
        scope: row.scope,
        ...(row.project_id ? { projectID: row.project_id } : {}),
      })
      yield* bus.publish(
        Event.Updated,
        {
          name: row.name,
          scope: row.scope,
          ...(row.project_id ? { projectID: row.project_id } : {}),
        },
        { global: true },
      )
      return toSummary(row)
    })

    const remove = Effect.fn("EnvSecret.remove")(function* (input: RemoveInput) {
      yield* validateScope(input.scope, input.projectID)
      const key = scopeKey(input.scope, input.projectID)
      const deleted = yield* db
        .delete(EnvSecretTable)
        .where(and(eq(EnvSecretTable.scope_key, key), eq(EnvSecretTable.name, input.name)))
        .returning({ name: EnvSecretTable.name, scope: EnvSecretTable.scope, project_id: EnvSecretTable.project_id })
        .get()
        .pipe(Effect.orDie)

      if (!deleted) return
      yield* Effect.logInfo("env secret removed", {
        name: deleted.name,
        scope: deleted.scope,
        ...(deleted.project_id ? { projectID: deleted.project_id } : {}),
      })
      yield* bus.publish(
        Event.Updated,
        {
          name: deleted.name,
          scope: deleted.scope,
          ...(deleted.project_id ? { projectID: deleted.project_id } : {}),
        },
        { global: true },
      )
    })

    const resolve = Effect.fn("EnvSecret.resolve")(function* (projectID: ProjectSchema.ID) {
      const rows = yield* db
        .select({
          name: EnvSecretTable.name,
          scope: EnvSecretTable.scope,
          value: EnvSecretTable.value,
        })
        .from(EnvSecretTable)
        .where(
          or(
            and(eq(EnvSecretTable.scope, "global"), isNull(EnvSecretTable.project_id)),
            and(eq(EnvSecretTable.scope, "project"), eq(EnvSecretTable.project_id, projectID)),
          ),
        )
        .all()
        .pipe(Effect.orDie)

      const resolved: Record<string, string> = {}
      for (const row of rows) {
        if (row.scope === "global") resolved[row.name] = row.value
      }
      for (const row of rows) {
        if (row.scope === "project") resolved[row.name] = row.value
      }
      return resolved
    })

    return Service.of({ list, set, remove, resolve })
  }),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [Database.node, Bus.node],
})