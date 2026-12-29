export * as Workspace from "./workspace.js"

import { CreateConflict, Info, NotFound, Workspace } from "@opencode/schema/workspace"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { eq } from "drizzle-orm"
import {
  Cause,
  Clock,
  Context,
  Deferred,
  Duration,
  Effect,
  Exit,
  Fiber,
  FiberSet,
  Layer,
  Option,
  Schedule,
  Schema,
  Scope,
  Semaphore,
} from "effect"
import { Database } from "./database/database.js"
import { KeyedMutex } from "./effect/keyed-mutex.js"
import { EnvironmentDriver } from "./environment/driver.js"
import { WorkspaceConnector } from "./environment/workspace-connector.js"
import { KV } from "./kv.js"
import { Identity } from "./machine/identity.js"
import { WorkspaceDriver } from "./workspace/driver.js"
import { WorkspaceProvider } from "./workspace/provider.js"
import { WorkspaceTable } from "./workspace/sql.js"

export const ID = Workspace.ID
export type ID = Workspace.ID

const isWorkspaceID = Schema.is(ID)

/** Disjoint from Machines.Name (which disallows underscores) and from "local". */
export const isID = (value: string): value is ID => isWorkspaceID(value)

const IDLE_PREFIX = "workspace.idle:"
const ALARM_RETRY_BASE_MS = 1_000
const ALARM_RETRY_MAX_ATTEMPTS = 4
const idleKey = (workspaceID: ID) => `${IDLE_PREFIX}${workspaceID}`
const parseDeadline = (value: KV.Value | undefined) =>
  typeof value === "number" && Number.isFinite(value) ? value : undefined

export type IdleDecision =
  | { readonly _tag: "Keep" }
  | { readonly _tag: "PushDeadline"; readonly dueAt: number }
  | { readonly _tag: "DropWarm"; readonly persistDueAt?: number }
  | { readonly _tag: "Due" }

export interface IdleDecisionInput {
  readonly now: number
  readonly idleThreshold: number
  readonly keepWarm: number
  readonly dueAt: number | undefined
  readonly active: number
  readonly lastActivity: number | undefined
}

export const decideIdle = (input: IdleDecisionInput): IdleDecision => {
  if (input.active > 0) {
    if (input.dueAt !== undefined && input.now >= input.dueAt) {
      return { _tag: "PushDeadline", dueAt: input.now + input.idleThreshold }
    }
    return { _tag: "Keep" }
  }

  const suspendAt =
    input.dueAt ?? (input.lastActivity !== undefined ? input.lastActivity + input.idleThreshold : undefined)
  if (suspendAt !== undefined && input.now >= suspendAt) return { _tag: "Due" }

  if (input.lastActivity !== undefined && input.now - input.lastActivity >= input.keepWarm) {
    return input.dueAt === undefined
      ? { _tag: "DropWarm", persistDueAt: input.lastActivity + input.idleThreshold }
      : { _tag: "DropWarm" }
  }

  return { _tag: "Keep" }
}

export type AlarmDecision =
  | { readonly _tag: "None" }
  | { readonly _tag: "Clear" }
  | { readonly _tag: "Arm"; readonly at: number }

export interface AlarmDecisionInput {
  readonly earliestIdleAt: number | undefined
  readonly earliestWarmDropAt: number | undefined
  readonly scheduledAt: number | undefined
  readonly force: boolean
}

export const decideAlarm = (input: AlarmDecisionInput): AlarmDecision => {
  const nextAt =
    input.earliestIdleAt === undefined
      ? input.earliestWarmDropAt
      : input.earliestWarmDropAt === undefined
        ? input.earliestIdleAt
        : Math.min(input.earliestIdleAt, input.earliestWarmDropAt)

  if (nextAt === undefined) {
    return input.force || input.scheduledAt !== undefined ? { _tag: "Clear" } : { _tag: "None" }
  }
  return input.force || nextAt !== input.scheduledAt ? { _tag: "Arm", at: nextAt } : { _tag: "None" }
}

export { CreateConflict, Info, NotFound }

export interface Interface {
  /** Instantly commits a logical workspace ID. No provider work happens here. */
  readonly create: (input: {
    readonly id?: ID
    readonly provider: string
  }) => Effect.Effect<ID, CreateConflict | WorkspaceProvider.ProviderNotFound>
  /**
   * Registers an already-provisioned workspace binding without calling `provider.create()`.
   *
   * Re-attaching an existing ID for the same provider replaces the stored binding (the caller owns
   * teardown of any previously bound resource), drops any cached connection, and clears any stale
   * idle deadline.
   */
  readonly attach: (input: {
    readonly id?: ID
    readonly provider: string
    readonly binding: WorkspaceProvider.Binding
  }) => Effect.Effect<ID, CreateConflict | WorkspaceProvider.ProviderNotFound>
  /** Starts or joins the shared attempt that makes the backing resource real, then returns it. */
  readonly provision: (
    workspaceID: ID,
  ) => Effect.Effect<Info, NotFound | WorkspaceProvider.Error | WorkspaceProvider.ProviderNotFound>
  /** Returns a lazy driver at once; each operation wakes the workspace and fails on its own if that fails. */
  readonly connect: (workspaceID: ID) => Effect.Effect<EnvironmentDriver.Driver>
  /** Whether a logical workspace row exists; never wakes or provisions the backing resource. */
  readonly exists: (workspaceID: ID) => Effect.Effect<boolean>
  /** Whether the workspace currently holds a live connection in memory; never wakes or provisions it. */
  readonly connected: (workspaceID: ID) => Effect.Effect<boolean>
  /**
   * Suspends any workspaces past `idleThreshold` (closing warm connections past `keepWarm`),
   * re-arms `onIdleScheduled` for the next pending deadline, and returns the IDs suspended in this pass.
   */
  readonly suspendIdle: () => Effect.Effect<ReadonlyArray<ID>>
  /** Makes the workspace absent; reports whether this call destroyed an existing workspace. */
  readonly destroy: (
    workspaceID: ID,
  ) => Effect.Effect<Workspace.DestroyResult, WorkspaceProvider.Error | WorkspaceProvider.ProviderNotFound>
}

export interface Options {
  readonly idleThreshold?: Duration.Input
  /**
   * How long to keep an open connection warm after its last active operation completes.
   * Set to `0` on serverless runtimes (such as Cloudflare Durable Objects) to close connections
   * immediately when idle so the isolate can hibernate at zero idle cost. Intermediate values
   * between `0` and `idleThreshold` are enforced on each `suspendIdle` pass (periodic poll or alarm).
   * Defaults to `idleThreshold`.
   */
  readonly keepWarm?: Duration.Input
  /**
   * Background idle-poll interval, or `null` to disable background polling (e.g. Durable Objects driven by `alarm()`).
   * Defaults to 1 minute.
   */
  readonly pollInterval?: Duration.Input | null
  /** Called with the earliest pending idle-suspend epoch timestamp whenever deadlines change (e.g. `storage.setAlarm`). */
  readonly onIdleScheduled?: (atMs: number) => Effect.Effect<void, unknown>
  /** Called when no idle-suspend deadlines remain so any previously armed external timer can be cleared (e.g. `storage.deleteAlarm`). */
  readonly onIdleCleared?: () => Effect.Effect<void, unknown>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Workspace") {}

interface Connection {
  readonly provider: WorkspaceProvider.Interface
  readonly environment: EnvironmentDriver.Driver
  /** Mutated only while holding `locks.withLock(workspaceID)`. */
  lastActivity: number
  /** Mutated only while holding `locks.withLock(workspaceID)`. */
  active: number
  readonly scope: Scope.Closeable
}

type ReadinessError = NotFound | WorkspaceProvider.Error | WorkspaceProvider.ProviderNotFound

export const configured = (options: Options = {}) =>
  makeGlobalNode({
    service: Service,
    layer: layer(options),
    deps: [Database.node, KV.node, Identity.node, WorkspaceProvider.node],
  })

const layer = (options: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const kv = yield* KV.Service
      const hostIdentity = yield* Identity.Service
      // Workspace providers receive only publicKey + sign; the raw private seed never crosses this boundary.
      const signer: WorkspaceProvider.HostIdentity = {
        publicKey: hostIdentity.publicKey,
        sign: hostIdentity.sign,
      }
      const providers = yield* WorkspaceProvider.RegistryService
      const legacy = Option.getOrUndefined(yield* Effect.serviceOption(WorkspaceDriver.RegistryService))
      const registry: WorkspaceProvider.Registry = legacy
        ? {
            get: (provider) =>
              providers
                .get(provider)
                .pipe(
                  Effect.catchTag("WorkspaceDriver.ProviderNotFound", () =>
                    Effect.map(legacy.get(provider), WorkspaceDriver.toProvider),
                  ),
                ),
          }
        : providers
      const lifetime = yield* Scope.Scope
      const connections = new Map<ID, Connection>()
      // Remember the last resolved home per workspace so `wrk_...:~/...` stays stable across idle drops and `keepWarm: 0`.
      const homes = new Map<ID, string>()
      // Per-connection invalidation signal fences detached `saveBinding` closures against re-attach/destroy.
      const generations = new Map<ID, Deferred.Deferred<void>>()
      // In-memory index of durable `workspace.idle:*` deadlines, hydrated once at startup and updated only after KV writes succeed.
      const deadlines = new Map<ID, number>()
      // Destroy cancels the racing provision body by settling the deferred.
      const attempts = new Map<ID, Deferred.Deferred<Info, ReadinessError>>()
      const locks = KeyedMutex.makeUnsafe<ID>()
      // Lock order: locks(workspaceID) -> idleAlarmSemaphore -> db semaphore.
      const idleAlarmSemaphore = Semaphore.makeUnsafe(1)
      const fork = yield* FiberSet.makeRuntime<never, void, never>()
      const idleThreshold = Duration.toMillis(options.idleThreshold ?? Duration.minutes(20))
      const keepWarm = options.keepWarm === undefined ? idleThreshold : Duration.toMillis(options.keepWarm)
      // Mutated only while holding `idleAlarmSemaphore`.
      let scheduledIdleAt: number | undefined
      let alarmRetryFiber: Fiber.Fiber<void, never> | undefined

      const find = (workspaceID: ID) =>
        db.select().from(WorkspaceTable).where(eq(WorkspaceTable.id, workspaceID)).get().pipe(Effect.orDie)

      const load = Effect.fn("Workspace.load")(function* (workspaceID: ID) {
        const row = yield* find(workspaceID)
        if (!row) return yield* new NotFound({ workspaceID })
        return row
      })

      const assertProvider = (workspaceID: ID, provider: string, existingProvider: string) =>
        existingProvider === provider
          ? Effect.void
          : Effect.fail(new CreateConflict({ workspaceID, provider, existingProvider }))

      const insertRow = (workspaceID: ID, provider: string, binding: WorkspaceProvider.Binding | null, now: number) =>
        db
          .insert(WorkspaceTable)
          .values({ id: workspaceID, provider, binding, created_at: now, last_used_at: now })
          .onConflictDoNothing()
          .returning({ id: WorkspaceTable.id })
          .get()
          .pipe(
            Effect.map((inserted) => inserted !== undefined),
            Effect.orDie,
          )

      const saveBinding = (workspaceID: ID, binding: WorkspaceProvider.Binding) =>
        db.update(WorkspaceTable).set({ binding }).where(eq(WorkspaceTable.id, workspaceID)).run().pipe(Effect.orDie)

      const touch = (workspaceID: ID, lastUsedAt: number) =>
        db
          .update(WorkspaceTable)
          .set({ last_used_at: lastUsedAt })
          .where(eq(WorkspaceTable.id, workspaceID))
          .run()
          .pipe(Effect.orDie)

      const closeScope = (scope: Scope.Closeable) =>
        Scope.close(scope, Exit.void).pipe(
          Effect.catchCause((cause) => Effect.logError("workspace connection close failed", cause)),
        )

      const invalidateGeneration = (workspaceID: ID, expected?: Deferred.Deferred<void>) => {
        const current = generations.get(workspaceID)
        if (!current || (expected !== undefined && current !== expected)) return
        generations.delete(workspaceID)
        Deferred.doneUnsafe(current, Exit.void)
      }

      const dropConnection = (workspaceID: ID) =>
        Effect.suspend(() => {
          invalidateGeneration(workspaceID)
          const connection = connections.get(workspaceID)
          if (!connection) return Effect.void
          connections.delete(workspaceID)
          return closeScope(connection.scope)
        })

      const info = (row: typeof WorkspaceTable.$inferSelect, binding: WorkspaceProvider.Binding) =>
        new Info({
          id: row.id,
          provider: row.provider,
          binding,
          createdAt: row.created_at,
          lastUsedAt: row.last_used_at,
        })

      const listPendingIdle = () =>
        Effect.map(KV.scanAll(kv, IDLE_PREFIX, 1000), (entries) =>
          entries.flatMap((entry) => {
            const id = entry.key.slice(IDLE_PREFIX.length)
            const dueAt = parseDeadline(entry.value)
            return isID(id) && dueAt !== undefined ? [{ id, dueAt }] : []
          }),
        )

      const setIdle = (workspaceID: ID, dueAt: number) =>
        Effect.uninterruptible(
          kv.set(idleKey(workspaceID), dueAt).pipe(
            Effect.tap(() =>
              Effect.sync(() => {
                deadlines.set(workspaceID, dueAt)
              }),
            ),
          ),
        )

      const clearIdle = (workspaceID: ID) =>
        Effect.uninterruptible(
          kv.remove(idleKey(workspaceID)).pipe(
            Effect.tap(() =>
              Effect.sync(() => {
                deadlines.delete(workspaceID)
              }),
            ),
          ),
        )

      const earliestIdleAt = () => {
        let earliest: number | undefined
        for (const dueAt of deadlines.values()) {
          earliest = earliest === undefined ? dueAt : Math.min(earliest, dueAt)
        }
        return earliest
      }

      const earliestWarmDropAt = () => {
        if (keepWarm <= 0 || keepWarm >= idleThreshold) return undefined
        let earliest: number | undefined
        for (const connection of connections.values()) {
          if (connection.active > 0) continue
          const dropAt = connection.lastActivity + keepWarm
          earliest = earliest === undefined ? dropAt : Math.min(earliest, dropAt)
        }
        return earliest
      }

      const cancelAlarmRetry = () => {
        const fiber = alarmRetryFiber
        if (!fiber) return Effect.void
        alarmRetryFiber = undefined
        return Fiber.interrupt(fiber)
      }

      const scheduleNextIdle = (force = false, retryAttempt = 0): Effect.Effect<void> => {
        if (!options.onIdleScheduled && !options.onIdleCleared) return Effect.void
        return idleAlarmSemaphore.withPermits(1)(
          Effect.gen(function* () {
            if (retryAttempt === 0) yield* cancelAlarmRetry()
            if (retryAttempt > 0) alarmRetryFiber = undefined

            const decision = decideAlarm({
              earliestIdleAt: earliestIdleAt(),
              earliestWarmDropAt: earliestWarmDropAt(),
              scheduledAt: scheduledIdleAt,
              force,
            })

            if (decision._tag === "None") return

            if (decision._tag === "Clear") {
              if (!options.onIdleCleared) {
                scheduledIdleAt = undefined
                return
              }
              yield* options.onIdleCleared().pipe(
                Effect.tap(() =>
                  Effect.sync(() => {
                    scheduledIdleAt = undefined
                  }),
                ),
                Effect.catchCause((cause) =>
                  Cause.hasInterruptsOnly(cause)
                    ? Effect.interrupt
                    : Effect.logError("workspace idle clearing failed", cause),
                ),
              )
              return
            }

            if (!options.onIdleScheduled) return
            yield* options.onIdleScheduled(decision.at).pipe(
              Effect.tap(() =>
                Effect.sync(() => {
                  scheduledIdleAt = decision.at
                }),
              ),
              Effect.catchCause((cause) => {
                if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt
                scheduledIdleAt = undefined
                return Effect.logError("workspace idle scheduling failed", cause).pipe(
                  Effect.andThen(
                    retryAttempt < ALARM_RETRY_MAX_ATTEMPTS
                      ? Effect.forkIn(
                          Effect.interruptible(
                            Effect.sleep(Duration.millis(ALARM_RETRY_BASE_MS * 2 ** retryAttempt)).pipe(
                              Effect.andThen(scheduleNextIdle(false, retryAttempt + 1)),
                            ),
                          ),
                          lifetime,
                          { startImmediately: true },
                        ).pipe(
                          Effect.tap((fiber) =>
                            Effect.sync(() => {
                              alarmRetryFiber = fiber
                            }),
                          ),
                          Effect.asVoid,
                        )
                      : Effect.void,
                  ),
                )
              }),
            )
          }),
        )
      }

      const provision = Effect.fn("Workspace.provision")((workspaceID: ID) =>
        Effect.suspend(() => {
          const existing = attempts.get(workspaceID)
          if (existing) return Deferred.await(existing)

          const attempt = Deferred.makeUnsafe<Info, ReadinessError>()
          attempts.set(workspaceID, attempt)
          fork(
            locks
              .withLock(workspaceID)(
                Effect.gen(function* () {
                  const row = yield* load(workspaceID)
                  if (row.binding) return info(row, row.binding)
                  const provider = yield* registry.get(row.provider)
                  const result = yield* provider.create({ workspaceID, hostIdentity: signer })
                  yield* saveBinding(workspaceID, result.binding)
                  return info(row, result.binding)
                }),
              )
              .pipe(
                Effect.raceFirst(Deferred.await(attempt)),
                Effect.onExit((exit) =>
                  Effect.sync(() => {
                    if (attempts.get(workspaceID) === attempt) attempts.delete(workspaceID)
                    Deferred.doneUnsafe(attempt, exit)
                  }),
                ),
                Effect.exit,
                Effect.asVoid,
              ),
          )
          return Deferred.await(attempt)
        }),
      )

      const open = Effect.fn("Workspace.open")(function* (workspaceID: ID) {
        const existing = connections.get(workspaceID)
        if (existing) {
          existing.lastActivity = yield* Clock.currentTimeMillis
          existing.active += 1
          return existing
        }

        const row = yield* load(workspaceID)
        // Unbound (fresh create, or destroy+create raced while waiting): caller provisions outside the lock.
        const binding = row.binding
        if (!binding) return undefined
        const provider = yield* registry.get(row.provider)
        const scope = yield* Scope.fork(lifetime)
        const closed = Deferred.makeUnsafe<void>()
        generations.set(workspaceID, closed)
        let connecting = true
        return yield* Effect.gen(function* () {
          const environment = yield* provider
            .connect({
              workspaceID,
              binding,
              saveBinding: (next) => {
                const write = Effect.suspend(() =>
                  generations.get(workspaceID) === closed ? saveBinding(workspaceID, next) : Effect.void,
                )
                // Check generation before taking the non-reentrant lock so stale saves (including scope finalizers
                // running under locks(workspaceID)) return immediately without deadlocking; race lock acquisition
                // against generation invalidation so an in-flight save awaited by close() cannot deadlock either.
                // While open() is still running, this fiber already holds locks(workspaceID).
                return Effect.suspend(() => {
                  if (generations.get(workspaceID) !== closed) return Effect.void
                  if (connecting) return write
                  return Effect.raceFirst(locks.withLock(workspaceID)(write), Deferred.await(closed))
                })
              },
              hostIdentity: signer,
            })
            .pipe(
              Effect.provideService(Scope.Scope, scope),
              Effect.onError((cause) =>
                Effect.sync(() => {
                  invalidateGeneration(workspaceID, closed)
                }).pipe(Effect.andThen(Scope.close(scope, Exit.failCause(cause)))),
              ),
            )
          const now = yield* Clock.currentTimeMillis
          // Start with `active: 1` for the acquiring caller so `scheduleNextIdle()` below does not arm a premature
          // `keepWarm` drop alarm while the first operation is still running.
          const connection: Connection = {
            provider,
            environment,
            lastActivity: now,
            active: 1,
            scope,
          }
          connections.set(workspaceID, connection)
          yield* Effect.gen(function* () {
            if (!(provider.options && "home" in provider.options) && environment.options?.home) {
              const resolved = yield* environment.options.home.pipe(Effect.catchCause(() => Effect.undefined))
              if (resolved !== undefined) homes.set(workspaceID, resolved)
            }
            yield* touch(workspaceID, now)
            // Arm a durable idle deadline on open so even a hard crash/eviction mid-operation suspends the sandbox later.
            yield* setIdle(workspaceID, now + idleThreshold)
            yield* scheduleNextIdle()
          }).pipe(Effect.onError(() => dropConnection(workspaceID)))
          return connection
        }).pipe(
          Effect.ensuring(
            Effect.sync(() => {
              connecting = false
            }),
          ),
        )
      })

      const suspendIdle = Effect.fn("Workspace.suspendIdle")(function* () {
        const now = yield* Clock.currentTimeMillis
        const candidates = new Set<ID>([...connections.keys(), ...deadlines.keys()])

        const results = yield* Effect.forEach(
          candidates,
          (workspaceID) =>
            locks.withLock(workspaceID)(
              Effect.gen(function* () {
                const connection = connections.get(workspaceID)
                const decision = decideIdle({
                  now,
                  idleThreshold,
                  keepWarm,
                  dueAt: deadlines.get(workspaceID),
                  active: connection?.active ?? 0,
                  lastActivity: connection?.lastActivity,
                })

                if (decision._tag === "Keep") return undefined

                if (decision._tag === "PushDeadline") {
                  yield* setIdle(workspaceID, decision.dueAt)
                  return undefined
                }

                if (decision._tag === "DropWarm") {
                  if (decision.persistDueAt !== undefined) yield* setIdle(workspaceID, decision.persistDueAt)
                  yield* dropConnection(workspaceID)
                  if (connection) yield* touch(workspaceID, connection.lastActivity)
                  return undefined
                }

                const row = yield* find(workspaceID)
                if (!row || !row.binding) {
                  yield* dropConnection(workspaceID)
                  yield* clearIdle(workspaceID)
                  return undefined
                }

                const provider = connection?.provider ?? (yield* registry.get(row.provider))
                let suspending = true
                // Deliberate: a racing spawn blocks, then wakes cleanly. Unlocking mid-suspend could reattach a sandbox being terminated.
                yield* provider
                  .suspendForIdle({
                    workspaceID,
                    binding: row.binding,
                    saveBinding: (binding) =>
                      Effect.suspend(() => (suspending ? saveBinding(workspaceID, binding) : Effect.void)),
                  })
                  .pipe(
                    Effect.ensuring(
                      Effect.sync(() => {
                        suspending = false
                      }),
                    ),
                  )
                yield* dropConnection(workspaceID)
                yield* touch(workspaceID, connection?.lastActivity ?? row.last_used_at)
                yield* clearIdle(workspaceID)
                return workspaceID
              }).pipe(
                Effect.catchCause((cause) =>
                  Cause.hasInterruptsOnly(cause)
                    ? Effect.interrupt
                    : Effect.logError("workspace idle suspension failed", cause).pipe(
                        // Evict any cached connection so a broken or half-suspended handle is not reused.
                        Effect.andThen(dropConnection(workspaceID)),
                        // Back off so a broken/missing provider never spams retries on every poll or scheduled wake.
                        Effect.andThen(
                          Effect.flatMap(Clock.currentTimeMillis, (failedAt) =>
                            setIdle(workspaceID, failedAt + idleThreshold),
                          ),
                        ),
                        Effect.as(undefined),
                      ),
                ),
              ),
            ),
          { concurrency: "unbounded" },
        )

        // Force re-arm because firing a one-shot external timer consumes its scheduled slot.
        yield* scheduleNextIdle(true)
        return results.filter((id): id is ID => id !== undefined)
      })

      // Hydrate the in-memory idle deadline index once before serving requests or scheduling alarms.
      for (const entry of yield* listPendingIdle()) {
        deadlines.set(entry.id, entry.dueAt)
      }

      // Re-arm any persisted idle deadlines at startup in case a prior schedule call failed or the isolate restarted.
      yield* scheduleNextIdle()

      if (options.pollInterval !== null) {
        yield* suspendIdle().pipe(
          Effect.asVoid,
          Effect.repeat(Schedule.spaced(options.pollInterval ?? Duration.minutes(1))),
          Effect.forkScoped,
        )
      }

      return Service.of({
        create: Effect.fn("Workspace.create")(function* (input) {
          const workspaceID = input.id ?? ID.create()
          return yield* locks.withLock(workspaceID)(
            Effect.gen(function* () {
              const existing = yield* find(workspaceID)
              if (existing) {
                yield* assertProvider(workspaceID, input.provider, existing.provider)
                return workspaceID
              }
              yield* registry.get(input.provider)
              if (yield* insertRow(workspaceID, input.provider, null, yield* Clock.currentTimeMillis))
                return workspaceID
              const row = yield* load(workspaceID).pipe(Effect.orDie)
              yield* assertProvider(workspaceID, input.provider, row.provider)
              return workspaceID
            }),
          )
        }),
        attach: Effect.fn("Workspace.attach")(function* (input) {
          yield* registry.get(input.provider)
          const workspaceID = input.id ?? ID.create()
          return yield* locks.withLock(workspaceID)(
            Effect.gen(function* () {
              const now = yield* Clock.currentTimeMillis
              if (yield* insertRow(workspaceID, input.provider, input.binding, now)) return workspaceID

              const existing = yield* load(workspaceID).pipe(Effect.orDie)
              yield* assertProvider(workspaceID, input.provider, existing.provider)
              homes.delete(workspaceID)
              invalidateGeneration(workspaceID)
              const old = connections.get(workspaceID)
              if (old) {
                connections.delete(workspaceID)
                // If an op is still running on the old binding, let its last release close the old scope cleanly.
                if (old.active === 0) yield* closeScope(old.scope)
              }
              yield* db
                .update(WorkspaceTable)
                .set({ binding: input.binding, last_used_at: now })
                .where(eq(WorkspaceTable.id, workspaceID))
                .run()
                .pipe(Effect.orDie)
              yield* clearIdle(workspaceID)
              yield* scheduleNextIdle(true)
              return workspaceID
            }),
          )
        }),
        provision,
        connect: Effect.fn("Workspace.connect")(function* (workspaceID) {
          const row = yield* find(workspaceID)
          const providerOptions = row
            ? yield* registry.get(row.provider).pipe(
                Effect.map((provider) => provider.options),
                Effect.catchTag("WorkspaceDriver.ProviderNotFound", () => Effect.undefined),
              )
            : undefined
          const home =
            providerOptions !== undefined && "home" in providerOptions
              ? providerOptions.home
              : Effect.suspend(() => {
                  const live = connections.get(workspaceID)?.environment.options?.home
                  if (live) {
                    return live.pipe(
                      Effect.tap((value) =>
                        Effect.sync(() => {
                          if (value !== undefined) homes.set(workspaceID, value)
                        }),
                      ),
                    )
                  }
                  const cached = homes.get(workspaceID)
                  return cached !== undefined ? Effect.succeed(cached) : Effect.undefined
                })
          const acquire = Effect.acquireRelease(
            Effect.gen(function* () {
              while (true) {
                const connection = yield* locks.withLock(workspaceID)(open(workspaceID))
                if (connection) return connection
                // Provision takes the same lock. Release it first, then recheck in case destroy/create raced again.
                yield* provision(workspaceID)
              }
            }),
            (connection) =>
              locks.withLock(workspaceID)(
                Effect.gen(function* () {
                  connection.active -= 1
                  const now = yield* Clock.currentTimeMillis
                  connection.lastActivity = now
                  if (connection.active > 0) return
                  // Connection was detached by re-attach or destroy while this op ran: close only its own scope.
                  if (connections.get(workspaceID) !== connection) return yield* closeScope(connection.scope)
                  yield* touch(workspaceID, now)
                  yield* setIdle(workspaceID, now + idleThreshold)
                  if (keepWarm === 0) yield* dropConnection(workspaceID)
                  yield* scheduleNextIdle()
                }),
              ),
          )
          return EnvironmentDriver.lazy(
            Effect.map(acquire, (connection) => connection.environment),
            {
              module: "Workspace",
              spawnDescription: `Failed to wake workspace ${workspaceID}`,
              options: { ...providerOptions, home },
            },
          )
        }),
        exists: Effect.fn("Workspace.exists")(function* (workspaceID) {
          return (yield* find(workspaceID)) !== undefined
        }),
        connected: (workspaceID) => Effect.sync(() => connections.has(workspaceID)),
        suspendIdle,
        destroy: Effect.fn("Workspace.destroy")(function* (workspaceID) {
          // Settling the shared attempt cancels its racing provision body and fails
          // waiters with NotFound before teardown commits. Accepted tradeoffs: if the
          // locked teardown below fails, those waiters saw NotFound for a workspace
          // that still exists (the next provision retries it), and a provision racing
          // this window may briefly succeed before teardown destroys its fresh binding.
          const attempt = attempts.get(workspaceID)
          if (attempt) {
            attempts.delete(workspaceID)
            Deferred.doneUnsafe(attempt, Exit.fail(new NotFound({ workspaceID })))
          }
          return yield* locks.withLock(workspaceID)(
            Effect.gen(function* () {
              const row = yield* find(workspaceID)
              if (!row) return { destroyed: false }
              homes.delete(workspaceID)
              yield* dropConnection(workspaceID)
              // Null binding still reaches the driver: an interrupted or crashed
              // provision may have created a resource that was never persisted. A
              // provider missing from the registry cannot block deleting a
              // never-provisioned row.
              yield* registry.get(row.provider).pipe(
                Effect.flatMap((provider) => provider.destroy({ workspaceID, binding: row.binding })),
                Effect.catchTag("WorkspaceDriver.ProviderNotFound", (error) =>
                  row.binding ? Effect.fail(error) : Effect.void,
                ),
              )
              yield* db.delete(WorkspaceTable).where(eq(WorkspaceTable.id, workspaceID)).run().pipe(Effect.orDie)
              yield* clearIdle(workspaceID)
              yield* scheduleNextIdle(true)
              return { destroyed: true }
            }),
          )
        }),
      })
    }),
  )

export const node = configured()

/** Connects workspace placements through the host's workspace registry. */
export const connectorNode = makeGlobalNode({
  service: WorkspaceConnector.Service,
  layer: Layer.effect(
    WorkspaceConnector.Service,
    Effect.map(Service, (workspaces) =>
      WorkspaceConnector.Service.of({ connect: workspaces.connect, connected: workspaces.connected }),
    ),
  ),
  deps: [node],
})

// TODO(workspace-plan): add the boot janitor and ~23h safety snapshot rotation in a later PR.
// TODO(workspace-plan): make cold wake interruptible with a re-pin loop against janitor races.
// TODO(workspace-plan): consider extracting a keyed shared-attempt helper (join/cancel, drop-on-settle) beside
// KeyedMutex at end-of-series consolidation; filesystem/search.ts and session/run-coordinator.ts hand-roll the same
// shape. Audited stdlib alternatives (rc.111): RcMap fails twice (refcount release cancels in-flight work when the
// last waiter leaves, and one finalizer path cannot express idle-suspend vs destroy); Cache interrupts the shared
// lookup when the last consumer leaves and cannot fail waiters with NotFound on invalidation; Semaphore is
// single-key. Revisit if Effect adds a keyed join/cancel primitive.
