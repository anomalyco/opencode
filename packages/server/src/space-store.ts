export * as SpaceStore from "./space-store"

import { SpaceRows } from "@opencode/core/space"
import { Database } from "@opencode/core/database/database"
import { KeyedMutex } from "@opencode/core/effect/keyed-mutex"
import { Space } from "@opencode/schema/space"
import { Event } from "@opencode/schema/event"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Clock, Context, Effect, Layer, Scope } from "effect"
import { EventFeed } from "./event-feed"

/** Rows one sync, or one subscribe's catch-up, reads at most across all its spaces. */
export const BatchSize = 500

/** Tombstone-creating deletes in a space between two checks of its tombstones against `SpaceRows.TombstoneLimit`. */
export const PurgeInterval = 64

/** Approximate catch-up payload bytes sent before yielding so an active SSE consumer can drain. */
const CatchUpYieldBytes = 1024 * 1024

export type Change = typeof Space.Event.Updated.Type | typeof Space.Event.Deleted.Type
export type Listener = (change: Change) => Effect.Effect<void>
type Send = (event: typeof Space.Event.Resync.Type | Change) => Effect.Effect<void>

export interface Interface {
  /**
   * Commits the changes in one transaction, as `SpaceRows.write` applies them, then sends each one that changed a row
   * in revision order. Returns each space's head after them, with its cursor, in the order the spaces first appear.
   */
  readonly write: (
    changes: ReadonlyArray<Space.Change>,
  ) => Effect.Effect<
    ReadonlyArray<{ readonly space: Space.Name; readonly revision: Space.Revision; readonly cursor: string }>
  >
  /** This database's epoch, created once and kept, so revisions from another server or database are never used. */
  readonly epoch: string
  /** Replaces the epoch: every client's next sync starts from a snapshot, e.g. after a database restore. */
  readonly resetEpoch: Effect.Effect<void>
  /**
   * One page per space after its cursor, in order, of `BatchSize` rows in total: a delta when this database issued the
   * cursor and still holds every deletion after it, else a snapshot; `next` continues it. Once the rows are used up,
   * the remaining spaces are not read and get no page.
   */
  readonly sync: (
    spaces: ReadonlyArray<{ readonly space: Space.Name; readonly cursor?: string }>,
  ) => Effect.Effect<ReadonlyArray<Space.Page>>
  /** Lets `subscribe` address an event stream by its ID while `send` reaches it, until the scope closes. */
  readonly attach: (
    stream: string,
    send: Send,
    channel?: EventFeed.ExtensionChannel,
  ) => Effect.Effect<void, never, Scope.Scope>
  /**
   * Sends each space's changes since its cursor to the stream as single updated and deleted events, then its live
   * changes, none missed or repeated. The spaces' catch-ups read `BatchSize` rows in total, in order: a space whose
   * changes do not fit what is left, every space after the rows are used up, and one with an unusable cursor get
   * `resync` instead. Replaces earlier subscriptions of those spaces on the stream; false when no such stream is
   * attached.
   */
  readonly subscribe: (
    stream: string,
    spaces: ReadonlyArray<{ readonly space: Space.Name; readonly cursor: string }>,
  ) => Effect.Effect<boolean>
  /** Stops sending those spaces to the stream, also mid catch-up; false when no such stream is attached. */
  readonly unsubscribe: (stream: string, spaces: ReadonlyArray<Space.Name>) => Effect.Effect<boolean>
  /**
   * Runs `listener` with every change before its write returns and before subscribed streams get it, in revision
   * order within a space. Changes never go through the bus, so plugins do not see them.
   */
  readonly listen: (listener: Listener) => Effect.Effect<Effect.Effect<void>>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/server/SpaceStore") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    // Without a stored epoch, this process's own one still keeps cursors safe: they only fall back to snapshots.
    let epoch = yield* SpaceRows.epoch(db).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not read the space epoch", { cause }).pipe(Effect.as(crypto.randomUUID())),
      ),
    )
    const listeners = new Array<Listener>()
    // Held per space from the commit until listeners have its changes, so they get each space in revision order.
    // Reads and other spaces never wait on it.
    const locks = KeyedMutex.makeUnsafe<Space.Name>()
    // Tombstone-creating deletes per space since its last purge check. A space missing here, as after a restart, is
    // checked on its next one, so between commits a space holds at most `PurgeInterval - 1` tombstones past the limit.
    const deletes = new Map<Space.Name, number>()
    const tombstoned = (space: Space.Name, count: number) =>
      Effect.suspend(() => {
        if (count === 0) return Effect.void
        const since = (deletes.get(space) ?? PurgeInterval - 1) + count
        if (since < PurgeInterval) return Effect.sync(() => deletes.set(space, since))
        // The deletes are committed already, so a failed purge must not keep listeners from hearing of them.
        return SpaceRows.purge(db, space).pipe(
          Effect.andThen(Effect.sync(() => deletes.set(space, 0))),
          Effect.catchCause((cause) => Effect.logWarning("Could not purge space tombstones", { space, cause })),
        )
      })

    // Each attached stream with its subscribed spaces, plus a reverse index so writes only visit streams subscribed to
    // the changed space. A subscription holds changes arriving during catch-up, then forwards those after `covered`.
    const streams = new Map<string, Attached>()
    const bySpace = new Map<Space.Name, Set<Attached>>()

    const index = (space: Space.Name, stream: Attached) => {
      const subscribed = bySpace.get(space)
      if (subscribed) {
        subscribed.add(stream)
        return
      }
      bySpace.set(space, new Set([stream]))
    }

    const unindex = (space: Space.Name, stream: Attached) => {
      const subscribed = bySpace.get(space)
      if (!subscribed) return
      subscribed.delete(stream)
      if (subscribed.size === 0) bySpace.delete(space)
    }

    const deliverSpace = (subscribed: ReadonlySet<Attached>, committed: Change): Effect.Effect<void> | undefined => {
      let cachedEncode: EventFeed.ExtensionChannel["encode"] | undefined
      let cachedFrame: EventFeed.EncodedFrame | undefined
      let cachedMap: Map<EventFeed.ExtensionChannel["encode"], EventFeed.EncodedFrame | undefined> | undefined
      let pendingEffects: Array<Effect.Effect<void>> | undefined

      for (const stream of subscribed) {
        const subscription = stream.spaces.get(committed.data.space)
        if (!subscription) continue
        if (subscription.pending) {
          subscription.pending.push(committed)
          continue
        }
        if (committed.data.revision <= subscription.covered) continue
        const channel = stream.channel
        if (!channel) {
          pendingEffects ??= []
          pendingEffects.push(stream.send(committed))
          continue
        }
        if (cachedEncode === channel.encode) {
          if (cachedFrame !== undefined) channel.offer(cachedFrame)
          continue
        }
        if (cachedEncode === undefined) {
          const encoded = channel.encode(committed)
          cachedEncode = channel.encode
          if (isEncodedFrame(encoded)) {
            cachedFrame = encoded
            channel.offer(encoded)
            continue
          }
          cachedFrame = undefined
          pendingEffects ??= []
          pendingEffects.push(encoded)
          continue
        }
        cachedMap ??= new Map([[cachedEncode, cachedFrame]])
        if (cachedMap.has(channel.encode)) {
          const frame = cachedMap.get(channel.encode)
          if (frame !== undefined) channel.offer(frame)
          continue
        }
        const encoded = channel.encode(committed)
        if (isEncodedFrame(encoded)) {
          cachedMap.set(channel.encode, encoded)
          channel.offer(encoded)
          continue
        }
        cachedMap.set(channel.encode, undefined)
        pendingEffects ??= []
        pendingEffects.push(encoded)
      }
      if (!pendingEffects) return undefined
      if (pendingEffects.length === 1) return pendingEffects[0]
      return Effect.forEach(pendingEffects, (effect) => effect, { discard: true })
    }

    // One page of at most `limit` rows. A snapshot reads live rows only, up to the head it started from, and its last
    // page reports that head; a key written meanwhile moves above it, and `next` continues with a delta from there.
    // A delta reads every row after its cursor, so a key rewritten meanwhile moves to a later page.
    const page = (space: Space.Name, cursor: string | undefined, limit: number) =>
      Effect.gen(function* () {
        const position = cursor === undefined ? undefined : parse(epoch, cursor)
        const from: SpaceRows.From =
          position?.head === undefined
            ? position
              ? { type: "delta", since: position.since, snapshot: true }
              : { type: "snapshot", since: 0 }
            : position.since > position.head
              ? { type: "snapshot", since: 0 }
              : { type: "snapshot", since: position.since, until: position.head }
        const read = yield* SpaceRows.read(db, space, from, limit + 1)
        const more = read.rows.length > limit
        const kept = read.rows.slice(0, limit)
        if (read.continued && from.type === "delta") {
          const revision = kept.at(-1)?.revision ?? from.since
          const delta: Space.Page = {
            type: "delta",
            space,
            epoch,
            revision,
            entries: entries(kept),
            deleted: deleted(kept),
            cursor: `${epoch}.${revision}`,
            next: more ? `${epoch}.${revision}` : undefined,
          }
          return delta
        }
        const since = read.continued ? from.since : 0
        const until = read.continued && from.type === "snapshot" ? (from.until ?? read.head) : read.head
        const revision = more ? (kept.at(-1)?.revision ?? since) : until
        const snapshot: Space.Page = {
          type: "snapshot",
          space,
          epoch,
          revision,
          entries: entries(kept),
          cursor: `${epoch}.${revision}`,
          next: more ? `${epoch}.${revision}.${until}` : read.head > until ? `${epoch}.${until}` : undefined,
        }
        return snapshot
      })

    // The changes since the subscription's cursor, one event per row in revision order, with the revision they cover
    // and the rows read; `resync` instead when they do not fit `budget` or the cursor is unusable.
    const catchUp = (space: Space.Name, cursor: string, budget: number) =>
      Effect.gen(function* () {
        const position = parse(epoch, cursor)
        const created = yield* Clock.currentTimeMillis
        const resync = (read: number) => ({
          covered: 0,
          read,
          events: [{ id: Event.ID.create(), created, type: Space.Event.Resync.type, data: { space } }],
        })
        if (budget === 0 || !position || position.head !== undefined) return resync(0)
        const read = yield* SpaceRows.read(
          db,
          space,
          { type: "delta", since: position.since, snapshot: false },
          budget + 1,
        )
        if (!read.continued || read.rows.length > budget) return resync(read.rows.length)
        return {
          covered: read.rows.at(-1)?.revision ?? position.since,
          read: read.rows.length,
          events: read.rows.map((row) => change(space, row, created)),
        }
      })

    return Service.of({
      write: Effect.fn("SpaceStore.write")(function* (changes) {
        // Every write takes its spaces' locks in the same order, so two writes never wait on each other.
        return yield* [...new Set(changes.map((change) => change.space))].toSorted().reduceRight(
          (effect, space) => locks.withLock(space)(effect),
          // A dropped request must not commit changes that listeners never hear about.
          Effect.uninterruptible(
            Effect.gen(function* () {
              const result = yield* SpaceRows.write(db, changes)
              let tombstones: Map<Space.Name, number> | undefined
              for (const row of result.written) {
                if (row.value !== null) continue
                tombstones ??= new Map()
                tombstones.set(row.space, (tombstones.get(row.space) ?? 0) + 1)
              }
              if (tombstones) {
                for (const [space, count] of tombstones) yield* tombstoned(space, count)
              }
              if (result.written.length > 0 && (listeners.length > 0 || bySpace.size > 0)) {
                const created = yield* Clock.currentTimeMillis
                for (const row of result.written) {
                  const committed = change(row.space, row, created)
                  if (listeners.length > 0) {
                    for (const listener of listeners) yield* listener(committed)
                  }
                  const subscribed = bySpace.get(row.space)
                  if (subscribed && subscribed.size > 0) {
                    const effect = deliverSpace(subscribed, committed)
                    if (effect) yield* effect
                  }
                }
              }
              return result.heads.map((head) => ({ ...head, cursor: `${epoch}.${head.revision}` }))
            }),
          ),
        )
      }),
      get epoch() {
        return epoch
      },
      resetEpoch: Effect.fn("SpaceStore.resetEpoch")(function* () {
        epoch = yield* SpaceRows.resetEpoch(db)
      })(),
      sync: Effect.fn("SpaceStore.sync")(function* (requests) {
        const pages = new Array<Space.Page>()
        let budget = BatchSize
        for (const request of requests) {
          if (budget === 0) break
          const next = yield* page(request.space, request.cursor, budget)
          budget -= next.entries.length + (next.type === "delta" ? next.deleted.length : 0)
          pages.push(next)
        }
        return pages
      }),
      attach: (id, send, channel) =>
        Effect.acquireRelease(
          Effect.sync(() => {
            const attached: Attached = { send, channel, spaces: new Map() }
            streams.set(id, attached)
            return attached
          }),
          (attached) =>
            Effect.sync(() => {
              streams.delete(id)
              for (const space of attached.spaces.keys()) unindex(space, attached)
              attached.spaces.clear()
            }),
        ).pipe(Effect.asVoid),
      subscribe: Effect.fn("SpaceStore.subscribe")(function* (id, requests) {
        const stream = streams.get(id)
        if (!stream) return false
        const subscriptions = requests.map((request) => {
          const subscription: Subscription = { covered: 0, pending: [] }
          stream.spaces.set(request.space, subscription)
          index(request.space, stream)
          return { request, subscription }
        })
        let budget = BatchSize
        let sentBytes = 0
        const sendEvent = (event: typeof Space.Event.Resync.Type | Change) => {
          sentBytes += eventBytes(event)
          if (sentBytes < CatchUpYieldBytes) return stream.send(event)
          sentBytes = 0
          return stream.send(event).pipe(Effect.andThen(Effect.yieldNow))
        }
        yield* Effect.forEach(
          subscriptions,
          ({ request, subscription }) =>
            Effect.gen(function* () {
              // A later subscribe of this space on the stream replaces this one and sends its own catch-up, so this
              // one stops sending as soon as it is replaced.
              const current = () => stream.spaces.get(request.space) === subscription
              const first = yield* catchUp(request.space, request.cursor, budget)
              budget = Math.max(0, budget - first.read)
              const pending = subscription.pending
              if (!pending) return
              subscription.covered = first.covered
              for (const event of first.events) if (current()) yield* sendEvent(event)
              // Changes arriving while these go out join the end, so the space stays in revision order.
              for (let head = 0; head < pending.length && current(); head += 1) {
                const queued = pending[head]
                if (queued && queued.data.revision > subscription.covered) yield* sendEvent(queued)
              }
              pending.length = 0
              subscription.pending = undefined
            }),
          { discard: true },
        ).pipe(
          // A subscribe that fails or is dropped before its catch-up goes out leaves nothing holding changes.
          Effect.ensuring(
            Effect.sync(() => {
              for (const entry of subscriptions) {
                if (entry.subscription.pending && stream.spaces.get(entry.request.space) === entry.subscription) {
                  stream.spaces.delete(entry.request.space)
                  unindex(entry.request.space, stream)
                }
              }
            }),
          ),
        )
        return true
      }),
      unsubscribe: (id, spaces) =>
        Effect.sync(() => {
          const stream = streams.get(id)
          if (!stream) return false
          for (const space of spaces) {
            if (stream.spaces.delete(space)) unindex(space, stream)
          }
          return true
        }),
      listen: (listener) =>
        Effect.sync(() => {
          listeners.push(listener)
          return Effect.sync(() => {
            const index = listeners.indexOf(listener)
            if (index >= 0) listeners.splice(index, 1)
          })
        }),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node] })

/** Attaches every event stream to the store, so `subscribe` can send space changes to it. */
export const extension = Effect.gen(function* () {
  const store = yield* Service
  return { open: (stream, send, channel) => store.attach(stream, send, channel) } satisfies EventFeed.Extension
})

interface Subscription {
  covered: Space.Revision
  pending: Array<Change> | undefined
}

interface Attached {
  readonly send: Send
  readonly channel: EventFeed.ExtensionChannel | undefined
  readonly spaces: Map<Space.Name, Subscription>
}

function isEncodedFrame(value: EventFeed.EncodedFrame | Effect.Effect<void>): value is EventFeed.EncodedFrame {
  return "text" in value
}

function eventBytes(event: typeof Space.Event.Resync.Type | Change) {
  if (event.type === Space.Event.Updated.type) {
    return Buffer.byteLength(event.data.key, "utf8") + Buffer.byteLength(event.data.value, "utf8") + 128
  }
  if (event.type === Space.Event.Deleted.type) return Buffer.byteLength(event.data.key, "utf8") + 128
  return 128
}

function change(
  space: Space.Name,
  row: { readonly key: Space.Key; readonly value: Space.Value | null; readonly revision: Space.Revision },
  created: number,
): Change {
  return row.value === null
    ? {
        id: Event.ID.create(),
        created,
        type: Space.Event.Deleted.type,
        data: { space, key: row.key, revision: row.revision },
      }
    : {
        id: Event.ID.create(),
        created,
        type: Space.Event.Updated.type,
        data: { space, key: row.key, value: row.value, revision: row.revision },
      }
}

function entries(rows: ReadonlyArray<{ readonly key: Space.Key; readonly value: Space.Value | null }>) {
  return rows.flatMap((row) => (row.value === null ? [] : [{ key: row.key, value: row.value }]))
}

function deleted(rows: ReadonlyArray<{ readonly key: Space.Key; readonly value: Space.Value | null }>) {
  return rows.flatMap((row) => (row.value === null ? [row.key] : []))
}

// `epoch.revision`, or `epoch.revision.head` while a snapshot goes out. A cursor from another epoch, or one that does
// not parse, is unusable.
function parse(epoch: string, cursor: string) {
  if (!cursor.startsWith(`${epoch}.`)) return undefined
  const parts = cursor.slice(epoch.length + 1).split(".")
  if (parts.length > 2 || !parts.every((part) => /^\d+$/u.test(part) && Number.isSafeInteger(Number(part))))
    return undefined
  return { since: Number(parts[0]), head: parts[1] === undefined ? undefined : Number(parts[1]) }
}