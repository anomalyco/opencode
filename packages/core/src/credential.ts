export * as Credential from "./credential.js"

import { and, asc, desc, eq, isNotNull, isNull, or, type SQL } from "drizzle-orm"
import { Cause, Clock, Context, Duration, Effect, Fiber, Layer, Schema } from "effect"
import { Credential } from "@opencode/schema/credential"
import { CredentialLegacy } from "@opencode/schema/credential-legacy"
import { Integration } from "@opencode/schema/integration"
import { Database } from "./database/database.js"
import { Bus } from "./bus.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { EffectFlock } from "@opencode/util/effect-flock"
import { CredentialTable } from "./credential/sql.js"
import type { ProjectSchema } from "./project/schema.js"
import { ProjectTable } from "./project/sql.js"
import { ErrorSummary } from "./util/error-summary.js"

export const ID = Credential.ID
export type ID = Credential.ID

export const OAuth = Credential.OAuth
export type OAuth = Credential.OAuth

export const Key = Credential.Key
export type Key = Credential.Key

export const External = Credential.External
export type External = Credential.External

export const Value = Credential.Value
export type Value = Credential.Value

export const StoredValue = Credential.StoredValue
export type StoredValue = Credential.StoredValue

export const SecretName = Credential.SecretName
export type SecretName = Credential.SecretName

export const SecretScope = Credential.SecretScope
export type SecretScope = Credential.SecretScope

export const SecretValue = Credential.SecretValue
export type SecretValue = Credential.SecretValue

export const SecretSummary = Credential.SecretSummary
export type SecretSummary = Credential.SecretSummary

export const SecretSetInput = Credential.SecretSetInput
export type SecretSetInput = Credential.SecretSetInput

export const SecretRemoveInput = Credential.SecretRemoveInput
export type SecretRemoveInput = Credential.SecretRemoveInput

export const Event = Credential.Event

export class InvalidError extends Schema.TaggedError<InvalidError>()("Credential.InvalidError", {
  message: Schema.String,
  field: Schema.optionalKey(Schema.String),
}) {}

/** Whether an access token is due for a refresh. `expires` 0 means the issuer gave no lifetime. */
export const expiring = (value: OAuth, now: number, margin: Duration.Input = Duration.minutes(5)) =>
  value.expires !== 0 && value.expires <= now + Duration.toMillis(margin)

/**
 * The credential a refused refresh leaves: still selected, so no other account takes over, but unusable until a new
 * sign-in replaces it.
 */
export const invalidated = (credential: OAuth): OAuth => ({
  ...credential,
  access: "",
  refresh: "",
  expires: 0,
  metadata: { ...credential.metadata, rejected: true },
})

/** Whether a refused refresh left this credential unusable; see {@link invalidated}. */
export const isInvalidated = (value: Value) => value.type === "oauth" && value.metadata?.rejected === true

export class Info extends Schema.Class<Info>("Credential.Info")({
  id: ID,
  integrationID: Integration.ID,
  label: Schema.String,
  value: Value,
}) {}

export interface Interface {
  /** Returns every stored credential. */
  readonly all: () => Effect.Effect<Info[]>
  /** Returns stored credentials belonging to one integration. */
  readonly list: (integrationID: Integration.ID) => Effect.Effect<Info[]>
  /** Returns one stored credential by ID. */
  readonly get: (id: ID) => Effect.Effect<Info | undefined>
  /**
   * Refreshes a stored OAuth credential and saves the result. Every process and Location sharing the database
   * refreshes a credential one at a time, and concurrent callers share the running refresh, including its
   * failure. The row is read again under the lock: if `stale` is false, another caller already refreshed it and
   * that row is returned. If the row changes while `refresh` runs, the stored row wins. Resolves undefined when
   * the credential is gone. A caller fails after 30 seconds, but a refresh that answers later is still saved.
   */
  readonly refresh: (
    id: ID,
    input: {
      readonly stale: (current: OAuth, now: number) => boolean
      readonly refresh: (current: OAuth) => Effect.Effect<OAuth, unknown>
    },
  ) => Effect.Effect<OAuth | undefined, unknown>
  /**
   * Creates a credential for an integration and returns the new record. The new credential becomes the
   * integration's selection unless `activate` is false and the integration already has a credential.
   */
  readonly create: (input: {
    readonly id?: ID
    readonly integrationID: Integration.ID
    readonly value: Value
    readonly label?: string
    readonly activate?: boolean
  }) => Effect.Effect<Info>
  /** Selects a stored credential for its integration. */
  readonly activate: (id: ID) => Effect.Effect<void>
  /** Updates the label or secret value of a stored credential. */
  readonly update: (id: ID, updates: Partial<Pick<Info, "label" | "value">>) => Effect.Effect<void>
  /** Removes a stored credential. */
  readonly remove: (id: ID) => Effect.Effect<void>
  /** Lists write-only automation secret metadata. */
  readonly secrets: (input?: { readonly projectID?: ProjectSchema.ID; readonly scope?: SecretScope }) => Effect.Effect<SecretSummary[]>
  /** Creates or rotates a named automation secret without returning its value. */
  readonly setSecret: (input: SecretSetInput) => Effect.Effect<SecretSummary, InvalidError>
  /** Removes a named automation secret. */
  readonly removeSecret: (input: SecretRemoveInput) => Effect.Effect<void, InvalidError>
  /** Resolves a secret at execution time, with project scope overriding global scope. */
  readonly resolveSecret: (projectID: ProjectSchema.ID, name: SecretName) => Effect.Effect<SecretValue | undefined>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Credential") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    const bus = yield* Bus.Service
    const flock = yield* EffectFlock.Service
    const scope = yield* Effect.scope
    const pending = new Map<ID, Fiber.Fiber<OAuth | undefined, unknown>>()
    // Rows written before v2.1 may carry the old key credential shape.
    const decode = Schema.decodeUnknownSync(CredentialLegacy.StoredValue)
    const decodeSecret = Schema.decodeUnknownSync(Credential.SecretValue)
    const stored = (row: typeof CredentialTable.$inferSelect) => {
      if (!row.integration_id) return
      const value = decode(row.value)
      if (value.type === "secret") return
      return new Info({
        id: row.id,
        integrationID: row.integration_id,
        label: row.label,
        value,
      })
    }
    const storedRows = (rows: ReadonlyArray<typeof CredentialTable.$inferSelect>) =>
      rows.flatMap((row) => {
        const credential = stored(row)
        return credential ? [credential] : []
      })
    const rows = (where?: SQL) =>
      db
        .select()
        .from(CredentialTable)
        .where(where)
        .orderBy(asc(CredentialTable.active), asc(CredentialTable.time_created), asc(CredentialTable.id))
        .all()
        .pipe(Effect.orDie, Effect.map(storedRows))
    type Transaction = Parameters<Parameters<typeof db.transaction>[0]>[0]
    const currentActive = (tx: Transaction, integrationID: Integration.ID) =>
      tx
        .select({ id: CredentialTable.id, active: CredentialTable.active })
        .from(CredentialTable)
        .where(eq(CredentialTable.integration_id, integrationID))
        .orderBy(desc(CredentialTable.active), desc(CredentialTable.time_created), desc(CredentialTable.id))
        .get()
    const deactivateAll = (tx: Transaction, integrationID: Integration.ID) =>
      tx.update(CredentialTable).set({ active: false }).where(eq(CredentialTable.integration_id, integrationID)).run()
    const switchActive = (tx: Transaction, integrationID: Integration.ID, id: ID) =>
      Effect.gen(function* () {
        yield* deactivateAll(tx, integrationID)
        yield* tx.update(CredentialTable).set({ active: true }).where(eq(CredentialTable.id, id)).run()
      })
    const logFailure =
      (message: string, fields: Record<string, unknown>) =>
      <A, E, R>(effect: Effect.Effect<A, E, R>) =>
        effect.pipe(
          Effect.onError((cause) =>
            Effect.logError(message, { ...fields, errors: ErrorSummary.from(Cause.squash(cause)) }),
          ),
          Effect.orDie,
        )

    const lock = (id: ID, operation: Effect.Effect<OAuth | undefined, unknown>) =>
      Effect.uninterruptibleMask((restore) =>
        Effect.gen(function* () {
          // A caller waits at most 30 seconds; the refresh itself keeps running and saves its result.
          const join = (fiber: Fiber.Fiber<OAuth | undefined, unknown>) =>
            restore(Fiber.join(fiber).pipe(Effect.timeout("30 seconds")))
          const current = pending.get(id)
          if (current) return yield* join(current)
          // The global scope owns the operation, not the first Session or Location waiting for it.
          // The file lock extends this to other processes sharing the database.
          const fiber = yield* operation.pipe(
            flock.withLock(`credential-refresh:${id}`),
            Effect.ensuring(Effect.sync(() => pending.delete(id))),
            Effect.forkIn(scope),
          )
          pending.set(id, fiber)
          return yield* join(fiber)
        }),
      )

    const scopeKey = (scope: SecretScope, projectID: ProjectSchema.ID | undefined) =>
      scope === "global" ? "global" : `project:${projectID}`

    const validateScope = (scope: SecretScope, projectID: ProjectSchema.ID | undefined) => {
      if (scope === "project" && !projectID)
        return Effect.fail(
          new InvalidError({ field: "projectID", message: "projectID is required for project-scoped secrets" }),
        )
      if (scope === "global" && projectID !== undefined)
        return Effect.fail(
          new InvalidError({ field: "projectID", message: "projectID must be omitted for global secrets" }),
        )
      return Effect.void
    }

    const summary = (row: typeof CredentialTable.$inferSelect): SecretSummary => ({
      id: row.id,
      name: row.name!,
      scope: row.scope!,
      ...(row.project_id ? { projectID: row.project_id } : {}),
      timeCreated: row.time_created,
      timeUpdated: row.time_updated,
    })

    const listCondition = (input?: { readonly projectID?: ProjectSchema.ID; readonly scope?: SecretScope }) => {
      if (input?.scope === "global")
        return and(isNotNull(CredentialTable.name), eq(CredentialTable.scope, "global"))
      if (input?.scope === "project" && input.projectID)
        return and(
          isNotNull(CredentialTable.name),
          eq(CredentialTable.scope, "project"),
          eq(CredentialTable.project_id, input.projectID),
        )
      if (input?.scope === "project")
        return and(isNotNull(CredentialTable.name), eq(CredentialTable.scope, "project"))
      if (input?.projectID)
        return and(
          isNotNull(CredentialTable.name),
          or(
            and(eq(CredentialTable.scope, "global"), isNull(CredentialTable.project_id)),
            and(eq(CredentialTable.scope, "project"), eq(CredentialTable.project_id, input.projectID)),
          ),
        )
      return isNotNull(CredentialTable.name)
    }

    const secrets = Effect.fn("Credential.secrets")(function* (
      input?: { readonly projectID?: ProjectSchema.ID; readonly scope?: SecretScope },
    ) {
      const rows = yield* db
        .select()
        .from(CredentialTable)
        .where(listCondition(input))
        .orderBy(asc(CredentialTable.name), asc(CredentialTable.scope), asc(CredentialTable.time_created))
        .all()
        .pipe(Effect.orDie)
      return rows.map(summary)
    })

    const setSecret = Effect.fn("Credential.setSecret")(function* (input: SecretSetInput) {
      yield* validateScope(input.scope, input.projectID)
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

      const now = yield* Clock.currentTimeMillis
      const projectID = input.scope === "project" ? (input.projectID ?? null) : null
      const row = yield* db
        .insert(CredentialTable)
        .values({
          id: ID.create(),
          name: input.name,
          scope: input.scope,
          scope_key: scopeKey(input.scope, input.projectID),
          project_id: projectID,
          label: input.name,
          value: { type: "secret", value: input.value },
          time_created: now,
          time_updated: now,
        })
        .onConflictDoUpdate({
          target: [CredentialTable.scope_key, CredentialTable.name],
          set: { value: { type: "secret", value: input.value }, time_updated: now },
        })
        .returning()
        .get()
        .pipe(Effect.orDie)
      yield* Effect.logInfo("automation secret stored", {
        name: row.name,
        scope: row.scope,
        ...(row.project_id ? { projectID: row.project_id } : {}),
      })
      return summary(row)
    })

    const removeSecret = Effect.fn("Credential.removeSecret")(function* (input: SecretRemoveInput) {
      yield* validateScope(input.scope, input.projectID)
      const deleted = yield* db
        .delete(CredentialTable)
        .where(and(eq(CredentialTable.scope_key, scopeKey(input.scope, input.projectID)), eq(CredentialTable.name, input.name)))
        .returning({ name: CredentialTable.name, scope: CredentialTable.scope, project_id: CredentialTable.project_id })
        .get()
        .pipe(Effect.orDie)
      if (!deleted) return
      yield* Effect.logInfo("automation secret removed", {
        name: deleted.name,
        scope: deleted.scope,
        ...(deleted.project_id ? { projectID: deleted.project_id } : {}),
      })
    })

    const resolveSecret = Effect.fn("Credential.resolveSecret")(function* (projectID: ProjectSchema.ID, name: SecretName) {
      const rows = yield* db
        .select({ scope: CredentialTable.scope, value: CredentialTable.value })
        .from(CredentialTable)
        .where(
          and(
            eq(CredentialTable.name, name),
            or(
              and(eq(CredentialTable.scope, "global"), isNull(CredentialTable.project_id)),
              and(eq(CredentialTable.scope, "project"), eq(CredentialTable.project_id, projectID)),
            ),
          ),
        )
        .all()
        .pipe(Effect.orDie)
      const row = rows.find((row) => row.scope === "project") ?? rows.find((row) => row.scope === "global")
      return row ? decodeSecret(row.value) : undefined
    })

    const service: Interface = Service.of({
      secrets,
      setSecret,
      removeSecret,
      resolveSecret,
      refresh: Effect.fn("Credential.refresh")((id, input) =>
        lock(
          id,
          Effect.gen(function* () {
            const current = yield* service.get(id)
            if (current?.value.type !== "oauth") return undefined
            if (!input.stale(current.value, yield* Clock.currentTimeMillis)) {
              yield* Effect.logInfo("credential refresh skipped", { credentialID: id, reason: "already_refreshed" })
              return current.value
            }
            // Callers stop waiting after 30 seconds, but the refresh runs on: its request may already have reached a
            // server that rotates refresh tokens, so its result must still be saved. This longer bound only frees the
            // lock when the token endpoint never answers.
            const value = yield* input.refresh(current.value).pipe(Effect.timeout("5 minutes"))
            const latest = yield* service.get(id)
            if (latest?.value.type !== "oauth") return undefined
            if (latest.value.access !== current.value.access || latest.value.refresh !== current.value.refresh) {
              yield* Effect.logWarning("credential refresh discarded", {
                credentialID: id,
                reason: "changed_meanwhile",
              })
              return latest.value
            }
            yield* service.update(id, { value })
            // A routine renewal changes nothing clients show, but one that leaves no token, such as a refresh the
            // issuer refused, turns the connection into one that needs a new sign-in.
            if (!value.access && !value.refresh && (current.value.access || current.value.refresh))
              yield* bus.publish(
                Event.Updated,
                { integrationID: current.integrationID, credentialID: id },
                { global: true },
              )
            return value
          }),
        ),
      ),
      all: () => rows(),
      list: Effect.fn("Credential.list")((integrationID) => rows(eq(CredentialTable.integration_id, integrationID))),
      get: Effect.fn("Credential.get")(function* (id) {
        const row = yield* db.select().from(CredentialTable).where(eq(CredentialTable.id, id)).get().pipe(Effect.orDie)
        return row ? stored(row) : undefined
      }),
      create: Effect.fn("Credential.create")(function* (input) {
        const credential = new Info({
          id: input.id ?? ID.create(),
          integrationID: input.integrationID,
          label: input.label ?? "default",
          value: input.value,
        })
        const activated = yield* db
          .transaction((tx) =>
            Effect.gen(function* () {
              const current = yield* currentActive(tx, credential.integrationID)
              const activate = input.activate !== false || !current
              if (activate) yield* deactivateAll(tx, credential.integrationID)
              // Legacy rows have no active flag and the newest one is selected, so pin it before inserting a newer row.
              if (!activate && current && !current.active)
                yield* tx.update(CredentialTable).set({ active: true }).where(eq(CredentialTable.id, current.id)).run()
              yield* tx
                .insert(CredentialTable)
                .values({
                  id: credential.id,
                  integration_id: credential.integrationID,
                  label: credential.label,
                  value: credential.value,
                  active: activate,
                })
                .run()
              return activate
            }),
          )
          .pipe(
            logFailure("credential create failed", {
              credentialID: credential.id,
              integrationID: credential.integrationID,
            }),
          )
        yield* Effect.logInfo("credential created", {
          credentialID: credential.id,
          integrationID: credential.integrationID,
          type: credential.value.type,
          active: activated,
        })
        yield* bus.publish(
          Event.Updated,
          { integrationID: credential.integrationID, credentialID: credential.id },
          { global: true },
        )
        if (activated)
          yield* bus.publish(
            Event.Switched,
            { integrationID: credential.integrationID, credentialID: credential.id },
            { global: true },
          )
        return credential
      }),
      activate: Effect.fn("Credential.activate")(function* (id) {
        const integrationID = yield* db
          .transaction((tx) =>
            Effect.gen(function* () {
              const credential = yield* tx.select().from(CredentialTable).where(eq(CredentialTable.id, id)).get()
              if (!credential?.integration_id) return
              const active = yield* currentActive(tx, credential.integration_id)
              if (active?.id === id) return
              yield* switchActive(tx, credential.integration_id, id)
              return credential.integration_id
            }),
          )
          .pipe(logFailure("credential activate failed", { credentialID: id }))
        if (integrationID) {
          yield* Effect.logInfo("credential activated", { integrationID, credentialID: id })
          yield* bus.publish(Event.Switched, { integrationID, credentialID: id }, { global: true })
        }
      }),
      update: Effect.fn("Credential.update")(function* (id, updates) {
        if (updates.label === undefined && updates.value === undefined) return
        const credential = yield* db
          .select({ integrationID: CredentialTable.integration_id, label: CredentialTable.label })
          .from(CredentialTable)
          .where(eq(CredentialTable.id, id))
          .get()
          .pipe(logFailure("credential update lookup failed", { credentialID: id }))
        if (!credential?.integrationID) {
          yield* Effect.logWarning("credential update skipped", { credentialID: id, reason: "credential_missing" })
          return
        }
        if (updates.label === credential.label && updates.value === undefined) return
        const updated = yield* db
          .update(CredentialTable)
          .set({ label: updates.label, value: updates.value })
          .where(eq(CredentialTable.id, id))
          .returning({ id: CredentialTable.id })
          .get()
          .pipe(logFailure("credential update failed", { credentialID: id, integrationID: credential.integrationID }))
        if (!updated) {
          yield* Effect.logWarning("credential update skipped", { credentialID: id, reason: "credential_removed" })
          return
        }
        yield* Effect.logInfo("credential updated", {
          credentialID: id,
          integrationID: credential.integrationID,
          valueChanged: updates.value !== undefined,
          labelChanged: updates.label !== undefined && updates.label !== credential.label,
        })
        if (updates.label !== undefined && updates.label !== credential.label)
          yield* bus.publish(
            Event.Updated,
            { integrationID: credential.integrationID, credentialID: id },
            { global: true },
          )
      }),
      remove: Effect.fn("Credential.remove")(function* (id) {
        const removed = yield* db
          .transaction((tx) =>
            Effect.gen(function* () {
              const credential = yield* tx.select().from(CredentialTable).where(eq(CredentialTable.id, id)).get()
              if (!credential) return
              const active = credential.integration_id ? yield* currentActive(tx, credential.integration_id) : undefined
              yield* tx.delete(CredentialTable).where(eq(CredentialTable.id, id)).run()
              if (!credential.integration_id || active?.id !== id)
                return { switched: false as const, integrationID: credential.integration_id }
              const replacement = yield* tx
                .select({ id: CredentialTable.id })
                .from(CredentialTable)
                .where(eq(CredentialTable.integration_id, credential.integration_id))
                .orderBy(desc(CredentialTable.time_created), desc(CredentialTable.id))
                .get()
              if (replacement) yield* switchActive(tx, credential.integration_id, replacement.id)
              return {
                switched: true as const,
                integrationID: credential.integration_id,
                credentialID: replacement?.id ?? null,
              }
            }),
          )
          .pipe(logFailure("credential remove failed", { credentialID: id }))
        if (!removed) return
        yield* Effect.logInfo("credential removed", {
          credentialID: id,
          integrationID: removed.integrationID,
          active: removed.switched,
          ...(removed.switched ? { replacementID: removed.credentialID } : {}),
        })
        if (removed.integrationID)
          yield* bus.publish(
            Event.Updated,
            { integrationID: removed.integrationID, credentialID: id },
            { global: true },
          )
        if (removed.switched)
          yield* bus.publish(
            Event.Switched,
            { integrationID: removed.integrationID, credentialID: removed.credentialID },
            { global: true },
          )
      }),
    })
    return service
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node, Bus.node, EffectFlock.node] })
