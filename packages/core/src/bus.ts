export * as Bus from "./bus.js"

import { Cause, Clock, Context, Effect, Layer, Option, PubSub, Schema, Stream } from "effect"
import { Event } from "@opencode/schema/event"
import type { EventLog } from "@opencode/schema/event-log"
import { and, asc, eq, gt, inArray, lte, sql } from "drizzle-orm"
import type { EffectDrizzleQueryError } from "drizzle-orm/effect-core/errors"
import { DatabaseBatch } from "./database/batch.js"
import { Database } from "./database/database.js"
import { EffectDrizzleSqlite } from "./database/drizzle.js"
import { DatabaseErrors } from "./database/errors.js"
import { EventSequenceTable, EventTable } from "./event/sql.js"
import type { Location } from "@opencode/schema/location"
import { KeyedMutex } from "./effect/keyed-mutex.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { isDeepStrictEqual } from "node:util"
import { isSqlError } from "effect/sql/SqlError"
import { Durable } from "@opencode/schema/durable-event-manifest"
import { SessionEvent } from "@opencode/schema/session-event"
import { SessionLegacy } from "@opencode/schema/session-legacy"
import type { SessionID } from "@opencode/schema/session-id"
import { AbsolutePath } from "@opencode/schema/schema"

export type Subscriber<D extends Event.Definition = Event.Definition> = (event: Event.Payload<D>) => Effect.Effect<void>
export type Unsubscribe = Effect.Effect<void>

export const latestSequence = Effect.fnUntraced(function* (
  db: Database.Interface["db"],
  aggregateID: string,
) {
  const row = yield* db
    .select({ seq: EventSequenceTable.seq })
    .from(EventSequenceTable)
    .where(eq(EventSequenceTable.aggregate_id, aggregateID))
    .get()
    .pipe(Effect.orDie)
  return row?.seq ?? -1
})

export const reserveSequence = Effect.fn("Bus.reserveSequence")(function* (
  db: Database.Interface["db"],
  aggregateID: string,
  seq: number,
) {
  yield* db
    .insert(EventSequenceTable)
    .values([{ aggregate_id: aggregateID, seq }])
    .onConflictDoUpdate({
      target: EventSequenceTable.aggregate_id,
      set: { seq: sql`max(${EventSequenceTable.seq}, ${seq})` },
    })
    .run()
    .pipe(Effect.orDie)
})

export type SerializedEvent = {
  readonly id: Event.ID
  readonly type: string
  readonly created?: number
  readonly seq: number
  readonly aggregateID: string
  readonly data: Record<string, unknown>
}

export class InvalidDurableEventError extends Schema.TaggedError<InvalidDurableEventError>()(
  "Bus.InvalidDurableEvent",
  {
    type: Schema.String,
    message: Schema.String,
  },
) {}

const envelope = (aggregateID: string, seq: number, version: number) => ({
  aggregateID,
  seq: Event.Seq.make(seq),
  version: Event.Version.make(version),
})

const requireAggregateID = (type: string, aggregate: string, data: unknown) => {
  const aggregateID = (data as Record<string, unknown>)[aggregate]
  if (typeof aggregateID === "string") return Effect.succeed(aggregateID)
  return Effect.die(new InvalidDurableEventError({ type, message: `Expected string aggregate field ${aggregate}` }))
}

type DataEncoder = (data: unknown) => Record<string, unknown>
type DataDecoder = (data: unknown) => unknown

const MaxSessionCacheSize = 4_096
const EventInsertBatchSize = 500
const noop = () => {}

const encoders = new WeakMap<Event.DurableDefinition, DataEncoder>()
const decoders = new WeakMap<Event.DurableDefinition, DataDecoder>()

const encoderFor = (definition: Event.DurableDefinition): DataEncoder => {
  const existing = encoders.get(definition)
  if (existing) return existing
  const encode = Schema.encodeUnknownSync(definition.data) as DataEncoder
  encoders.set(definition, encode)
  return encode
}

const decoderFor = (definition: Event.DurableDefinition): DataDecoder => {
  const existing = decoders.get(definition)
  if (existing) return existing
  const decode = Schema.decodeUnknownSync(definition.data)
  decoders.set(definition, decode)
  return decode
}

const isDuplicateEventError = (error: EffectDrizzleQueryError) => {
  if (DatabaseErrors.isUniqueViolation(error)) return true
  const cause = Cause.isCause(error.cause) ? Cause.squash(error.cause) : error.cause
  if (!isSqlError(cause) || cause.reason._tag !== "ConstraintError") return false
  const message = cause.reason.cause instanceof Error ? cause.reason.cause.message : ""
  return message.includes("SQLITE_CONSTRAINT_PRIMARYKEY") || message.includes("PRIMARY KEY constraint failed")
}

const chunkRows = <T>(rows: ReadonlyArray<T>, size: number): Array<Array<T>> => {
  if (rows.length <= size) return [[...rows]]
  return Array.from({ length: Math.ceil(rows.length / size) }, (_, index) =>
    rows.slice(index * size, (index + 1) * size),
  )
}

// Every stored event decodes through here, so payloads written in older shapes are upgraded in one place.
const decodeStoredData = (definition: Event.DurableDefinition, data: unknown) =>
  decoderFor(definition)(SessionLegacy.event(definition.type, data))

const decodeSerializedEvent = (event: SerializedEvent): Event.Payload => {
  const definition = Durable.get(event.type)
  if (!definition?.durable) {
    throw new InvalidDurableEventError({ type: event.type, message: `Unknown durable event type ${event.type}` })
  }
  return {
    id: event.id,
    created: event.created ?? 0,
    type: definition.type,
    durable: envelope(event.aggregateID, event.seq, definition.durable.version),
    data: decodeStoredData(definition, event.data),
  }
}

export const versionedType = Event.versionedType
export const durable = Event.durable
export const ephemeral = Event.ephemeral

export interface PublishOptions<E = never> {
  readonly id?: Event.ID
  readonly metadata?: Record<string, unknown>
  readonly location?: Location.Ref
  readonly global?: boolean
  /**
   * Local operational projection committed atomically with a new durable event. Not replayed or serialized.
   * A failure rolls back the transaction, publishes nothing and surfaces from `publish`.
   */
  readonly commit?: (seq: number) => Effect.Effect<void, E>
}

export type PublishInput<D extends Event.DurableDefinition = Event.DurableDefinition, E = never> = readonly [
  definition: D,
  data: Event.Data<D>,
  options?: PublishOptions<E>,
]

type AnyPublishInput = PublishInput<Event.DurableDefinition, unknown>

export type PublishResult<I extends readonly AnyPublishInput[]> = {
  readonly [K in keyof I]: I[K] extends PublishInput<infer D, unknown> ? Event.Payload<D> : never
}

export type PublishError<I extends readonly AnyPublishInput[]> = I[number][2] extends infer O
  ? O extends { readonly commit?: infer C }
    ? C extends (seq: number) => Effect.Effect<void, infer E>
      ? E
      : never
    : never
  : never

/** Marker/event union emitted by `log`. */
export type LogItem = Event.Payload | EventLog.Synced

export const isSynced = (item: LogItem): item is EventLog.Synced => item.type === "log.synced"

export type SubscribePayload<D extends readonly Event.Definition[]> = D[number] extends infer Item
  ? Item extends Event.Definition
    ? Event.Payload<Item>
    : never
  : never

export interface Subscribe {
  /**
   * Volatile live channel: every event published from now on, nothing before or
   * across a disconnect. Consumers that need reliability combine it with `log`.
   * With an ambient Location, delivery is restricted to that Location and global
   * events. Unlocated Session events use the Session's owner at publication time.
   * Session moves reach both the old and new Location, without changing the event.
   */
  (): Stream.Stream<Event.Payload>
  <D extends Event.Definition>(definition: D): Stream.Stream<Event.Payload<D>>
  <const D extends readonly [Event.Definition, ...Event.Definition[]]>(
    definitions: D,
  ): Stream.Stream<SubscribePayload<D>>
}

const isDefinition = (input: Event.Definition | readonly Event.Definition[]): input is Event.Definition =>
  !Array.isArray(input)

export interface Interface {
  readonly publish: <D extends Event.Definition, E = never>(
    definition: D,
    data: Event.Data<D>,
    options?: PublishOptions<E>,
  ) => Effect.Effect<Event.Payload<D>, E>
  readonly publishAll: <const I extends readonly [AnyPublishInput, ...AnyPublishInput[]]>(
    events: I,
  ) => Effect.Effect<PublishResult<I>, PublishError<I>>
  readonly subscribe: Subscribe
  /**
   * Durable, ordered per-aggregate log read. Forked aggregates may reserve an
   * inherited prefix before their first child-authored event. `follow: false`
   * completes at the end of the log; `follow: true` replays then transitions
   * to live. Both modes emit one `Synced` marker at the captured replay
   * watermark.
   */
  readonly log: (input: {
    readonly aggregateID: string
    readonly after?: number
    readonly follow?: boolean
  }) => Stream.Stream<LogItem>
  /** @deprecated Use `subscribe()` and consume the returned stream. */
  readonly listen: (listener: Subscriber) => Effect.Effect<Unsubscribe>
  /** Registers a projector run inside each event's commit; the returned effect unregisters it. */
  readonly project: <D extends Event.Definition>(definition: D, projector: Subscriber<D>) => Effect.Effect<Unsubscribe>
  readonly replay: (
    event: SerializedEvent,
    options?: { readonly publish?: boolean; readonly ownerID?: string; readonly strictOwner?: boolean },
  ) => Effect.Effect<void>
  readonly remove: (aggregateID: string) => Effect.Effect<void>
  readonly claim: (aggregateID: string, ownerID: string) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Bus") {}

interface Options {
  readonly beforeAggregateRead?: (aggregateID: string) => Effect.Effect<void>
  /** Maximum durable rows read per page while replaying or tailing an aggregate log. */
  readonly logReadPageSize?: number
  /** Retain durable event payloads for historical log reads and replay. */
  readonly persist?: boolean
}

export function configured(options?: Options) {
  return makeGlobalNode({
    service: Service,
    deps: [Database.node],
    layer: Layer.effect(
      Service,
      Effect.gen(function* () {
        // Deferred import: a static one would close the module cycle
        // bus → location → project → bus and hit the node bindings in TDZ.
        const { Location } = yield* Effect.promise(() => import("./location.js"))
        const { SessionTable } = yield* Effect.promise(() => import("./session/sql.js"))
        const pubsub = {
          live: yield* PubSub.unbounded<Event.Payload>(),
          durable: new Map<string, Set<PubSub.PubSub<void>>>(),
          typed: new Map<string, Set<PubSub.PubSub<Event.Payload>>>(),
          single: new Map<string, { readonly target: PubSub.PubSub<Event.Payload>; count: number }>(),
        }
        const projectors = new Map<string, Subscriber[]>()
        const listeners = new Array<Subscriber>()
        const durableLocks = KeyedMutex.makeUnsafe<string>()
        const database = yield* Database.Service
        const db = database.db
        const nativeTransactions = EffectDrizzleSqlite.managesTransactionsNatively(db.$client)
        const logReadPageSize = options?.logReadPageSize ?? 512
        const persist = options?.persist ?? false
        const sessions = new Map<SessionID, Location.Ref>()
        const getSessionRoute = (id: SessionID) => {
          const ref = sessions.get(id)
          if (ref === undefined) return undefined
          if (sessions.size > 1) {
            sessions.delete(id)
            sessions.set(id, ref)
          }
          return ref
        }
        const setSessionRoute = (id: SessionID, ref: Location.Ref) => {
          if (sessions.has(id)) sessions.delete(id)
          sessions.set(id, ref)
          if (sessions.size > MaxSessionCacheSize) {
            const oldest = sessions.keys().next().value
            if (oldest !== undefined) sessions.delete(oldest)
          }
        }
        // Keep routing separate from the public event, and retain its snapshot
        // while a slow subscriber drains events queued before a move or deletion.
        const routes = new WeakMap<Event.Payload, readonly Location.Ref[]>()

        const insertEventBatch = (
          batch: Array<typeof EventTable.$inferInsert>,
          eventType: (id: Event.ID) => string,
        ) =>
          db
            .insert(EventTable)
            .values(batch)
            .run()
            .pipe(
              Effect.catchIf(isDuplicateEventError, (error) =>
                Effect.gen(function* () {
                  const existing = new Map<Event.ID, { readonly aggregateID: string; readonly seq: number }>()
                  for (const idBatch of DatabaseBatch.batches(
                    batch.map((row) => row.id),
                    1,
                  )) {
                    const found = yield* db
                      .select({ id: EventTable.id, aggregateID: EventTable.aggregate_id, seq: EventTable.seq })
                      .from(EventTable)
                      .where(inArray(EventTable.id, idBatch))
                      .all()
                      .pipe(Effect.orDie)
                    for (const row of found) existing.set(row.id, { aggregateID: row.aggregateID, seq: row.seq })
                  }
                  for (const row of batch) {
                    const stored = existing.get(row.id)
                    if (stored)
                      return yield* Effect.die(
                        new InvalidDurableEventError({
                          type: eventType(row.id),
                          message: `Event ${row.id} already exists at aggregate ${stored.aggregateID} sequence ${stored.seq}`,
                        }),
                      )
                  }
                  return yield* Effect.die(error)
                }),
              ),
              Effect.orDie,
            )

        const insertEventRows = (
          rows: ReadonlyArray<typeof EventTable.$inferInsert>,
          eventType: (id: Event.ID) => string,
        ) => {
          const batches = nativeTransactions
            ? DatabaseBatch.insertBatches(EventTable, rows)
            : chunkRows(rows, EventInsertBatchSize)
          return Effect.forEach(batches, (batch) => insertEventBatch(batch, eventType), { discard: true })
        }

        const isSessionEvent = (event: Event.Payload): event is SessionEvent.Event =>
          Object.hasOwn(SessionEvent.All.cases, event.type)

        const prepareRoutes = Effect.fnUntraced(function* (events: readonly Event.Payload[]) {
          if (!events.some(isSessionEvent)) return noop
          const updates = new Map<SessionID, Location.Ref | undefined>()
          const resolved = new Map<Event.Payload, readonly Location.Ref[]>()
          for (const event of events) {
            if (!isSessionEvent(event)) continue
            const id = event.data.sessionID
            if (event.type === "session.created") {
              updates.set(id, event.data.location)
              resolved.set(event, [event.location ?? event.data.location])
              continue
            }
            if (event.location && event.type !== "session.forked" && event.type !== "session.moved") {
              if (event.type === "session.deleted") updates.set(id, undefined)
              continue
            }
            const owner = event.type === "session.forked" ? event.data.parentID : id
            let ref = updates.has(owner) ? updates.get(owner) : getSessionRoute(owner)
            if (!ref && !updates.has(owner)) {
              const row = yield* db
                .select({ directory: SessionTable.directory, workspaceID: SessionTable.workspace_id })
                .from(SessionTable)
                .where(eq(SessionTable.id, owner))
                .get()
                .pipe(Effect.orDie)
              ref = row
                ? { directory: AbsolutePath.make(row.directory), workspaceID: row.workspaceID ?? undefined }
                : undefined
              updates.set(owner, ref)
            }
            if (event.type === "session.moved") {
              // Both owners need the transition, even if the producer supplied
              // an envelope location. Later events use only the destination.
              updates.set(id, event.data.location)
              resolved.set(event, ref ? [ref, event.data.location] : [event.data.location])
              continue
            }
            if (event.type === "session.forked") updates.set(id, ref)
            resolved.set(event, event.location ? [event.location] : ref ? [ref] : [])
            if (event.type === "session.deleted") updates.set(id, undefined)
          }
          if (updates.size === 0 && resolved.size === 0) return noop
          // Apply only after the projection transaction commits. A failed move
          // must not redirect events away from the Session's actual location.
          return () => {
            for (const [id, ref] of updates) {
              if (ref) setSessionRoute(id, ref)
              else sessions.delete(id)
            }
            for (const [event, ref] of resolved) routes.set(event, ref)
          }
        })

        yield* Effect.addFinalizer(() =>
          Effect.gen(function* () {
            yield* PubSub.shutdown(pubsub.live)
            yield* Effect.forEach(
              pubsub.durable.values(),
              (pubsubs) => Effect.forEach(pubsubs, PubSub.shutdown, { discard: true }),
              { discard: true },
            )
            yield* Effect.forEach(
              pubsub.typed.values(),
              (subscribers) => Effect.forEach(subscribers, PubSub.shutdown, { discard: true }),
              { discard: true },
            )
          }),
        )

        function commitDurableEvent<E = never>(
          definition: Event.DurableDefinition,
          event: Event.Payload,
          input?: {
            readonly seq: number
            readonly aggregateID: string
            readonly ownerID?: string
            readonly strictOwner?: boolean
          },
          commit?: (seq: number) => Effect.Effect<void, E>,
        ) {
          return Effect.gen(function* () {
            const durable = definition.durable
            const aggregateID = yield* requireAggregateID(event.type, durable.aggregate, event.data)
            if (input && input.aggregateID !== aggregateID) {
              yield* Effect.die(
                new InvalidDurableEventError({
                  type: event.type,
                  message: `Aggregate mismatch: expected ${input.aggregateID}, got ${aggregateID}`,
                }),
              )
            }
            const typeKey = versionedType(definition.type, durable.version)
            const list = projectors.get(typeKey) ?? []
            return yield* Effect.uninterruptible(
              Effect.gen(function* () {
                const encode = () => encoderFor(definition)(event.data)
                const claimSeq = () => {
                  if (!input) {
                    return db
                      .insert(EventSequenceTable)
                      .values([{ aggregate_id: aggregateID, seq: 0 }])
                      .onConflictDoUpdate({
                        target: EventSequenceTable.aggregate_id,
                        set: { seq: sql`${EventSequenceTable.seq} + 1` },
                      })
                      .returning({ seq: EventSequenceTable.seq })
                      .get()
                      .pipe(
                        Effect.orDie,
                        Effect.map((row) => row!.seq),
                      )
                  }
                  return Effect.gen(function* () {
                    const row = yield* db
                      .select({ seq: EventSequenceTable.seq, ownerID: EventSequenceTable.owner_id })
                      .from(EventSequenceTable)
                      .where(eq(EventSequenceTable.aggregate_id, aggregateID))
                      .get()
                      .pipe(Effect.orDie)
                    const latest = row?.seq ?? -1
                    if (input.strictOwner && row?.ownerID && row.ownerID !== input.ownerID) {
                      yield* Effect.die(
                        new InvalidDurableEventError({
                          type: event.type,
                          message: `Replay owner mismatch for aggregate ${aggregateID}: expected ${row.ownerID}, got ${input.ownerID ?? "none"}`,
                        }),
                      )
                    }
                    if (input.seq <= latest) {
                      if (!persist) return
                      const stored = yield* db
                        .select()
                        .from(EventTable)
                        .where(and(eq(EventTable.aggregate_id, aggregateID), eq(EventTable.seq, input.seq)))
                        .get()
                        .pipe(Effect.orDie)
                      if (
                        stored?.id === event.id &&
                        stored.type === typeKey &&
                        stored.created === (event.created ?? 0) &&
                        // Rows written before a payload rename compare in their upgraded shape.
                        isDeepStrictEqual(SessionLegacy.event(definition.type, stored.data), encode())
                      ) {
                        if (input.ownerID && row?.ownerID == null) {
                          yield* db
                            .update(EventSequenceTable)
                            .set({ owner_id: input.ownerID })
                            .where(eq(EventSequenceTable.aggregate_id, aggregateID))
                            .run()
                            .pipe(Effect.orDie)
                        }
                        return
                      }
                      yield* Effect.die(
                        new InvalidDurableEventError({
                          type: event.type,
                          message: `Replay diverged at aggregate ${aggregateID} sequence ${input.seq}`,
                        }),
                      )
                    }
                    if (row?.ownerID && row.ownerID !== input.ownerID) return
                    if (input.seq !== latest + 1) {
                      yield* Effect.die(
                        new InvalidDurableEventError({
                          type: event.type,
                          message: `Sequence mismatch for aggregate ${aggregateID}: expected ${latest + 1}, got ${input.seq}`,
                        }),
                      )
                    }
                    yield* db
                      .insert(EventSequenceTable)
                      .values([{ aggregate_id: aggregateID, seq: input.seq, owner_id: input.ownerID }])
                      .onConflictDoUpdate({
                        target: EventSequenceTable.aggregate_id,
                        set: {
                          seq: sql`max(${EventSequenceTable.seq}, ${input.seq})`,
                          ...(input.ownerID && row?.ownerID == null ? { owner_id: input.ownerID } : {}),
                        },
                      })
                      .run()
                      .pipe(Effect.orDie)
                    return input.seq
                  })
                }
                const committed = yield* db
                  .transaction(
                    () =>
                      Effect.gen(function* () {
                        const seq = yield* claimSeq()
                        if (seq === undefined) return
                        if (persist) {
                          yield* insertEventBatch(
                            [
                              {
                                id: event.id,
                                aggregate_id: aggregateID,
                                seq,
                                created: event.created ?? 0,
                                type: typeKey,
                                data: encode(),
                              },
                            ],
                            () => event.type,
                          )
                        }
                        const committed = {
                          ...event,
                          durable: { aggregateID, seq, version: durable.version },
                        } as Event.Payload
                        const route = yield* prepareRoutes([committed])
                        for (const projector of list) {
                          yield* projector(committed)
                        }
                        if (commit) yield* commit(seq)
                        return { aggregateID, seq, event: committed, route }
                      }),
                    { behavior: "immediate" },
                  )
                  .pipe(Effect.catchIf(isSqlError, Effect.die))
                if (committed) {
                  committed.route()
                  const wakes = pubsub.durable.get(committed.aggregateID)
                  if (wakes)
                    yield* Effect.forEach(wakes, (wake) => PubSub.publish(wake, undefined), { discard: true })
                }
                return committed
              }),
            )
          })
        }

        function publishEvent<D extends Event.Definition, E>(
          definition: D,
          event: Event.Payload<D>,
          commit?: PublishOptions<E>["commit"],
        ) {
          return Effect.gen(function* () {
            if (!definition.durable && commit)
              return yield* Effect.die(
                new InvalidDurableEventError({
                  type: event.type,
                  message: "Local commit hooks require a durable event",
                }),
              )
            if (definition.durable) {
              const aggregateID = yield* requireAggregateID(event.type, definition.durable.aggregate, event.data)
              return yield* durableLocks.withLock(aggregateID)(
                Effect.gen(function* () {
                  const committed = yield* commitDurableEvent(definition, event as Event.Payload, undefined, commit)
                  if (!committed) return event
                  event = committed.event as Event.Payload<D>
                  yield* notify(event as Event.Payload, true)
                  return event
                }),
              )
            }
            const route = yield* prepareRoutes([event as Event.Payload])
            route()
            yield* notify(event as Event.Payload, false)
            return event
          })
        }

        const observe = (event: Event.Payload, observer: (event: Event.Payload) => Effect.Effect<void>) =>
          Effect.suspend(() => observer(event)).pipe(
            Effect.catchCauseIf(
              (cause) => !Cause.hasInterrupts(cause),
              (cause) => Effect.logError("Event listener failed", { eventID: event.id, eventType: event.type, cause }),
            ),
          )

        function notify(event: Event.Payload, isolateListeners: boolean) {
          return Effect.gen(function* () {
            if (listeners.length > 0)
              yield* Effect.forEach(
                listeners,
                (listener) => (isolateListeners ? observe(event, listener) : listener(event)),
                { discard: true },
              )
            // Type subscribers resume inline and may publish follow-up events, so live subscribers get this one first.
            yield* PubSub.publish(pubsub.live, event)
            const typed = pubsub.typed.get(event.type)
            if (typed)
              yield* Effect.forEach(typed, (subscriber) => PubSub.publish(subscriber, event), { discard: true })
          })
        }

        const makePayload = (
          definition: Event.Definition,
          data: unknown,
          options: PublishOptions<unknown> | undefined,
        ) =>
          Effect.gen(function* () {
            const serviceLocation = Option.getOrUndefined(yield* Effect.serviceOption(Location.Service))
            const location = options?.global
              ? undefined
              : (options?.location ??
                (serviceLocation
                  ? { directory: serviceLocation.directory, workspaceID: serviceLocation.workspaceID }
                  : undefined))
            return {
              id: options?.id ?? Event.ID.create(),
              created: yield* Clock.currentTimeMillis,
              ...(options?.metadata ? { metadata: options.metadata } : {}),
              type: definition.type,
              ...(location ? { location } : {}),
              data,
            } as Event.Payload
          })

        function publish<D extends Event.Definition, E = never>(
          definition: D,
          data: Event.Data<D>,
          options?: PublishOptions<E>,
        ) {
          return Effect.gen(function* () {
            const event = (yield* makePayload(definition, data, options)) as Event.Payload<D>
            return yield* publishEvent(definition, event, options?.commit)
          })
        }

        function publishAll<const I extends readonly [AnyPublishInput, ...AnyPublishInput[]]>(events: I) {
          return Effect.gen(function* () {
            const serviceLocation = Option.getOrUndefined(yield* Effect.serviceOption(Location.Service))
            const defaultLocation = serviceLocation
              ? { directory: serviceLocation.directory, workspaceID: serviceLocation.workspaceID }
              : undefined
            const created = yield* Clock.currentTimeMillis
            const payloads = yield* Effect.forEach(events, ([definition, data, options]) =>
              Effect.gen(function* () {
                const aggregateID = yield* requireAggregateID(definition.type, definition.durable.aggregate, data)
                const location = options?.global ? undefined : (options?.location ?? defaultLocation)
                const event = {
                  id: options?.id ?? Event.ID.create(),
                  created,
                  ...(options?.metadata ? { metadata: options.metadata } : {}),
                  type: definition.type,
                  ...(location ? { location } : {}),
                  data,
                } as Event.Payload
                return {
                  definition,
                  aggregateID,
                  // The tuple's own commit types are what PublishError<I> reads; the loop erases them to unknown.
                  commit: options?.commit as PublishOptions<PublishError<I>>["commit"],
                  event,
                }
              }),
            )
            const aggregateID = payloads[0].aggregateID
            if (payloads.some((item) => item.aggregateID !== aggregateID)) {
              return yield* Effect.die(
                new InvalidDurableEventError({
                  type: payloads[0].definition.type,
                  message: "Published events must belong to the same aggregate",
                }),
              )
            }
            return yield* durableLocks.withLock(aggregateID)(
              Effect.uninterruptible(
                Effect.gen(function* () {
                  const committed = yield* db
                    .transaction(
                      () =>
                        Effect.gen(function* () {
                          const seqRow = yield* db
                            .insert(EventSequenceTable)
                            .values([{ aggregate_id: aggregateID, seq: payloads.length - 1 }])
                            .onConflictDoUpdate({
                              target: EventSequenceTable.aggregate_id,
                              set: { seq: sql`${EventSequenceTable.seq} + ${payloads.length}` },
                            })
                            .returning({ seq: EventSequenceTable.seq })
                            .get()
                            .pipe(Effect.orDie)
                          const firstSeq = seqRow!.seq - payloads.length + 1
                          const queued = payloads.map((item, index) => ({
                            ...item.event,
                            durable: envelope(aggregateID, firstSeq + index, item.definition.durable.version),
                          }))
                          if (persist) {
                            const ids = new Set<Event.ID>()
                            const rows = new Array<typeof EventTable.$inferInsert>(payloads.length)
                            for (const [index, item] of payloads.entries()) {
                              if (ids.has(item.event.id))
                                yield* Effect.die(
                                  new InvalidDurableEventError({
                                    type: item.event.type,
                                    message: `Event ${item.event.id} appears more than once in the batch`,
                                  }),
                                )
                              ids.add(item.event.id)
                              const event = queued[index]
                              rows[index] = {
                                id: event.id,
                                aggregate_id: aggregateID,
                                seq: firstSeq + index,
                                created: event.created,
                                type: versionedType(item.definition.type, item.definition.durable.version),
                                data: encoderFor(item.definition)(item.event.data),
                              }
                            }
                            yield* insertEventRows(
                              rows,
                              (id) => payloads.find((item) => item.event.id === id)?.event.type ?? "",
                            )
                          }
                          const route = yield* prepareRoutes(queued)
                          for (const [index, item] of payloads.entries()) {
                            const event = queued[index]
                            const list = projectors.get(
                              versionedType(item.definition.type, item.definition.durable.version),
                            )
                            if (list) {
                              for (const projector of list) {
                                yield* projector(event)
                              }
                            }
                            if (item.commit) yield* item.commit(firstSeq + index)
                          }
                          return { events: queued, route }
                        }),
                      { behavior: "immediate" },
                    )
                    .pipe(Effect.catchIf(isSqlError, Effect.die))
                  committed.route()
                  const wakes = pubsub.durable.get(aggregateID)
                  if (wakes)
                    yield* Effect.forEach(wakes, (wake) => PubSub.publish(wake, undefined), { discard: true })
                  if (listeners.length === 0 && pubsub.typed.size === 0) {
                    yield* PubSub.publishAll(pubsub.live, committed.events)
                    return committed.events as PublishResult<I>
                  }
                  yield* Effect.forEach(committed.events, (event) => notify(event, true), { discard: true })
                  return committed.events as PublishResult<I>
                }),
              ),
            )
          })
        }

        function replay(
          event: SerializedEvent,
          options?: { readonly publish?: boolean; readonly ownerID?: string; readonly strictOwner?: boolean },
        ) {
          return Effect.gen(function* () {
            const definition = Durable.get(event.type)
            if (!definition?.durable)
              return yield* Effect.die(
                new InvalidDurableEventError({ type: event.type, message: `Unknown durable event type ${event.type}` }),
              )
            yield* durableLocks.withLock(event.aggregateID)(
              Effect.gen(function* () {
                const payload = {
                  id: event.id,
                  created: event.created ?? 0,
                  type: definition.type,
                  data: decodeStoredData(definition, event.data),
                } as Event.Payload
                const committed = yield* commitDurableEvent(definition, payload, {
                  seq: event.seq,
                  aggregateID: event.aggregateID,
                  ownerID: options?.ownerID,
                  strictOwner: options?.strictOwner,
                })
                if (committed && options?.publish) {
                  yield* notify(committed.event, true)
                }
              }),
            )
          })
        }

        function remove(aggregateID: string) {
          return db
            .transaction(() =>
              Effect.gen(function* () {
                yield* db.delete(EventSequenceTable).where(eq(EventSequenceTable.aggregate_id, aggregateID)).run()
                yield* db.delete(EventTable).where(eq(EventTable.aggregate_id, aggregateID)).run()
              }),
            )
            .pipe(
              Effect.tap(() => Effect.sync(() => sessions.delete(aggregateID as SessionID))),
              Effect.orDie,
            )
        }

        function claim(aggregateID: string, ownerID: string) {
          return db
            .update(EventSequenceTable)
            .set({ owner_id: ownerID })
            .where(eq(EventSequenceTable.aggregate_id, aggregateID))
            .run()
            .pipe(Effect.orDie)
        }

        const local = <A extends Event.Payload>(stream: Stream.Stream<A>) =>
          Stream.unwrap(
            Effect.serviceOption(Location.Service).pipe(
              Effect.map((location) =>
                Option.match(location, {
                  onNone: () => stream,
                  onSome: (location) => {
                    const matches = (ref: Location.Ref) =>
                      ref.directory === location.directory && ref.workspaceID === location.workspaceID
                    return stream.pipe(
                      Stream.filter((event) => {
                        const refs = routes.get(event)
                        if (refs) return refs.some(matches)
                        return !event.location || matches(event.location)
                      }),
                    )
                  },
                }),
              ),
            ),
          )

        function subscribe(): Stream.Stream<Event.Payload>
        function subscribe<D extends Event.Definition>(definition: D): Stream.Stream<Event.Payload<D>>
        function subscribe<const D extends readonly [Event.Definition, ...Event.Definition[]]>(
          definitions: D,
        ): Stream.Stream<SubscribePayload<D>>
        function subscribe(input?: Event.Definition | readonly Event.Definition[]): Stream.Stream<Event.Payload> {
          if (input === undefined) return streamLive()
          const types = new Set((isDefinition(input) ? [input] : input).map((definition) => definition.type))
          if (types.size === 1) {
            const [type] = types
            return local(
              Stream.unwrap(
                Effect.acquireRelease(
                  Effect.gen(function* () {
                    const existing = pubsub.single.get(type)
                    if (existing) {
                      existing.count++
                      return existing.target
                    }
                    const target = yield* PubSub.unbounded<Event.Payload>()
                    pubsub.single.set(type, { target, count: 1 })
                    pubsub.typed.set(type, (pubsub.typed.get(type) ?? new Set()).add(target))
                    return target
                  }),
                  (target) =>
                    Effect.gen(function* () {
                      const entry = pubsub.single.get(type)
                      if (!entry || entry.target !== target) return
                      entry.count--
                      if (entry.count > 0) return
                      pubsub.single.delete(type)
                      const subscribers = pubsub.typed.get(type)
                      subscribers?.delete(target)
                      if (subscribers?.size === 0) pubsub.typed.delete(type)
                      yield* PubSub.shutdown(target)
                    }),
                ).pipe(Effect.flatMap(PubSub.subscribe), Effect.map(Stream.fromSubscription)),
              ),
            )
          }
          // One PubSub per multi-type subscription, registered under each type, keeps publish order across types.
          return local(
            Stream.unwrap(
              Effect.acquireRelease(
                PubSub.unbounded<Event.Payload>().pipe(
                  Effect.tap((subscriber) =>
                    Effect.sync(() => {
                      for (const type of types)
                        pubsub.typed.set(type, (pubsub.typed.get(type) ?? new Set()).add(subscriber))
                    }),
                  ),
                ),
                (subscriber) =>
                  Effect.sync(() => {
                    for (const type of types) {
                      const subscribers = pubsub.typed.get(type)
                      subscribers?.delete(subscriber)
                      if (subscribers?.size === 0) pubsub.typed.delete(type)
                    }
                  }).pipe(Effect.andThen(PubSub.shutdown(subscriber))),
              ).pipe(Effect.flatMap(PubSub.subscribe), Effect.map(Stream.fromSubscription)),
            ),
          )
        }

        const streamLive = (): Stream.Stream<Event.Payload> => local(Stream.fromPubSub(pubsub.live))

        const readAfter = (
          aggregateID: string,
          after: number,
          input: { readonly through: number; readonly limit: number },
        ) =>
          (options?.beforeAggregateRead?.(aggregateID) ?? Effect.void).pipe(
            Effect.andThen(
              Effect.suspend(() => {
                const query = db
                  .select()
                  .from(EventTable)
                  .where(
                    and(
                      eq(EventTable.aggregate_id, aggregateID),
                      gt(EventTable.seq, after),
                      lte(EventTable.seq, input.through),
                    ),
                  )
                  .orderBy(asc(EventTable.seq))
                return query.limit(input.limit).all()
              }),
            ),
            Effect.orDie,
            // Skip types missing from the durable manifest instead of failing the
            // read: the aggregate may hold events this process cannot decode. The
            // raw tail seq keeps cursors advancing across the resulting gaps.
            Effect.map((rows) => ({
              seq: rows.at(-1)?.seq,
              events: rows.flatMap((event) => {
                if (!Durable.get(event.type)?.durable) return []
                return [
                  decodeSerializedEvent({
                    id: event.id,
                    created: event.created,
                    aggregateID: event.aggregate_id,
                    seq: event.seq,
                    type: event.type,
                    data: event.data,
                  }),
                ]
              }),
            })),
          )

        const subscribeDurable = (aggregateID: string) =>
          Effect.gen(function* () {
            const wake = yield* PubSub.sliding<void>(1)
            const subscription = yield* PubSub.subscribe(wake)
            yield* Effect.acquireRelease(
              Effect.sync(() => {
                const wakes = pubsub.durable.get(aggregateID) ?? new Set()
                wakes.add(wake)
                pubsub.durable.set(aggregateID, wakes)
              }),
              () =>
                Effect.sync(() => {
                  const wakes = pubsub.durable.get(aggregateID)
                  wakes?.delete(wake)
                  if (wakes?.size === 0) pubsub.durable.delete(aggregateID)
                }).pipe(Effect.andThen(PubSub.shutdown(wake))),
            )
            return subscription
          })

        const log = (input: {
          readonly aggregateID: string
          readonly after?: number
          readonly follow?: boolean
        }): Stream.Stream<LogItem> =>
          Stream.unwrap(
            Effect.gen(function* () {
              let sequence = input.after ?? -1
              const readThrough = (through: number): Stream.Stream<Event.Payload> =>
                Stream.paginate(sequence, (cursor) =>
                  readAfter(input.aggregateID, cursor, { through, limit: logReadPageSize }).pipe(
                    Effect.tap((page) =>
                      Effect.sync(() => {
                        sequence = page.seq ?? sequence
                      }),
                    ),
                    Effect.map(
                      (page) =>
                        [
                          page.events,
                          page.seq !== undefined && page.seq < through ? Option.some(page.seq) : Option.none<number>(),
                        ] as const,
                    ),
                  ),
                )
              // Subscribing before the historical read means events committed during
              // replay either appear in the read or arrive through a post-marker wake.
              const wakes = input.follow ? yield* subscribeDurable(input.aggregateID) : undefined
              const target = yield* latestSequence(db, input.aggregateID)
              const marker: EventLog.Synced = {
                type: "log.synced",
                aggregateID: input.aggregateID,
                ...(target >= 0 ? { seq: Event.Seq.make(target) } : {}),
              }
              const replay: Stream.Stream<LogItem> = readThrough(target).pipe(Stream.concat(Stream.make(marker)))
              if (!wakes) return replay
              const live: Stream.Stream<LogItem> = Stream.fromSubscription(wakes).pipe(
                Stream.mapEffect(() => latestSequence(db, input.aggregateID)),
                Stream.filter((target) => target > sequence),
                Stream.flatMap((target) => readThrough(target)),
              )
              return Stream.concat(replay, live)
            }),
          )

        const listen = (listener: Subscriber): Effect.Effect<Unsubscribe> =>
          Effect.sync(() => {
            listeners.push(listener)
            return Effect.sync(() => {
              const index = listeners.indexOf(listener)
              if (index >= 0) listeners.splice(index, 1)
            })
          })

        const project = <D extends Event.Definition>(definition: D, projector: Subscriber<D>): Effect.Effect<Unsubscribe> =>
          Effect.sync(() => {
            const key = definition.durable
              ? versionedType(definition.type, definition.durable.version)
              : definition.type
            const list = projectors.get(key) ?? []
            const registered: Subscriber = (event) => projector(event as Event.Payload<D>)
            list.push(registered)
            projectors.set(key, list)
            return Effect.sync(() => {
              const current = projectors.get(key)
              const index = current?.indexOf(registered) ?? -1
              if (index >= 0) current?.splice(index, 1)
            })
          })

        return Service.of({
          publish,
          publishAll,
          subscribe,
          log,
          listen,
          project,
          replay,
          remove,
          claim,
        })
      }),
    ),
  })
}

export const node = configured()
