export * as EventFeed from "./event-feed"

import { Bus } from "@opencode/core/bus"
import { Event } from "@opencode/schema/event"
import { ToolProgress } from "@opencode/schema/tool-progress"
import { isOpenCodeEvent, type OpenCodeEvent } from "@opencode/protocol/groups/event"
import { Context, Effect, Exit, Latch, Layer, Schema, Scope, Stream } from "effect"
import { renderBounded } from "./event-compact"

export const SubscriberCapacity = 4_096
/** Maximum buffered SSE bytes per subscriber before that slow subscriber is disconnected to resync. */
export const SubscriberMaxBytes = 4 * 1024 * 1024
/** Maximum serialized UTF-8 byte length of a single SSE frame on /api/event. */
export const MaxEventBytes = 256 * 1024

export type ProgressMode = "full" | "patch"

export interface SubscribeOptions {
  readonly types?: ReadonlyArray<string>
  readonly progress?: ProgressMode
}

export class SubscriberOverflowError extends Schema.TaggedError<SubscriberOverflowError>()(
  "EventFeed.SubscriberOverflow",
  {
    capacity: Schema.Int,
    bufferedBytes: Schema.optional(Schema.Int),
    maxBufferedBytes: Schema.optional(Schema.Int),
  },
) {}

export class EncodingError extends Schema.TaggedError<EncodingError>()("EventFeed.EncodingError", {
  eventID: Event.ID,
  eventType: Schema.String,
  cause: Schema.Defect(),
}) {}

export type Error = SubscriberOverflowError | EncodingError

export interface Interface {
  /** Opens a stream of encoded events, with the random ID that addresses it, e.g. to subscribe it to more events. */
  readonly subscribe: (
    options?: ReadonlyArray<string> | SubscribeOptions,
  ) => Effect.Effect<{ readonly id: string; readonly events: Stream.Stream<string, Error> }, never, Scope.Scope>
}

/**
 * Adds events from outside the bus. `open` runs once for each stream, with its ID and a `send` that reaches that
 * stream, whatever its `types`, until the stream closes along with the scope `open` gets.
 */
export interface Extension {
  readonly open: (
    stream: string,
    send: (event: OpenCodeEvent) => Effect.Effect<void>,
  ) => Effect.Effect<void, never, Scope.Scope>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/server/EventFeed") {}

export function frame(event: OpenCodeEvent) {
  return `data: ${JSON.stringify(event)}\n\n`
}

/**
 * Resync notice written right before closing an overflowing SSE stream.
 * Clients that inspect `_tag` (iOS/Android) fail and resync immediately; other clients ignore the frame and
 * reconnect/resync on stream EOF.
 */
export function overflowFrame(error: SubscriberOverflowError) {
  return `data: ${JSON.stringify({ _tag: error._tag, reason: "overflow", resync: true })}\n\n`
}

type JsonRecord = Record<string, unknown>

const isRecord = (value: unknown): value is JsonRecord =>
  typeof value === "object" && value !== null && !Array.isArray(value)

function toolCallKey(event: OpenCodeEvent): string | undefined {
  const data = event.data as JsonRecord
  if (
    typeof data.sessionID !== "string" ||
    typeof data.assistantMessageID !== "string" ||
    typeof data.id !== "string"
  ) {
    return
  }
  return `${data.sessionID}:${data.assistantMessageID}:${data.id}`
}

/**
 * Key for ephemeral events where a newer event completely supersedes any older unsent event of the same key
 * waiting in a slow subscriber's queue.
 */
export function coalesceKey(event: OpenCodeEvent): string | undefined {
  if (event.type === "session.tool.progress") {
    const key = toolCallKey(event)
    return key ? `tool.progress:${key}` : undefined
  }
  if (event.type === "session.usage.updated") {
    const data = event.data as JsonRecord
    return typeof data.sessionID === "string" ? `session.usage:${data.sessionID}` : undefined
  }
  if (event.type === "session.status") {
    const data = event.data as JsonRecord
    return typeof data.sessionID === "string" ? `session.status:${data.sessionID}` : undefined
  }
  if (event.type === "vcs.branch.updated") {
    const directory = event.location?.directory ?? ""
    const workspace = event.location?.workspaceID ?? ""
    return `vcs.branch:${directory}:${workspace}`
  }
  return
}

function supersededProgressKey(event: OpenCodeEvent): string | undefined {
  if (event.type !== "session.tool.success" && event.type !== "session.tool.failed") return
  const key = toolCallKey(event)
  return key ? `tool.progress:${key}` : undefined
}

interface QueueEntry {
  event: OpenCodeEvent
  encoded: string
  bytes: number
  compacted: boolean
  readonly key: string | undefined
  dropped: boolean
}

const MAX_TRACKED_PROGRESS_CALLS = 128

interface SubscriberState {
  readonly types: ReadonlySet<string> | undefined
  readonly progress: ProgressMode
  readonly enqueue: (event: OpenCodeEvent, encoded: string, bytes: number, compacted: boolean) => boolean
  readonly fail: (error: Error) => void
  readonly shutdown: () => void
  readonly events: Stream.Stream<string, Error>
}

function makeSubscriber(options: {
  readonly types: ReadonlySet<string> | undefined
  readonly progress: ProgressMode
  readonly capacity: number
  readonly maxBufferedBytes: number
  readonly maxEventBytes: number
  readonly render: (event: OpenCodeEvent) => string
  readonly onOverflow: (subscriber: SubscriberState) => void
}): SubscriberState {
  let queue: Array<QueueEntry> = []
  let head = 0
  let size = 0
  let bufferedBytes = 0
  const byKey = new Map<string, QueueEntry>()
  const progressSnapshots = options.progress === "patch" ? new Map<string, ToolProgress.ProgressSnapshot>() : undefined
  const latch = Latch.makeUnsafe(false)
  let closed = false
  let failure: Error | undefined

  const clearBuffers = () => {
    queue = []
    head = 0
    size = 0
    bufferedBytes = 0
    byKey.clear()
    progressSnapshots?.clear()
  }

  const evictKey = (key: string) => {
    const existing = byKey.get(key)
    if (!existing) return
    byKey.delete(key)
    existing.dropped = true
    size -= 1
    bufferedBytes -= existing.bytes
  }

  const fail = (error: Error) => {
    if (closed) return
    closed = true
    failure = error
    clearBuffers()
    latch.openUnsafe()
  }

  const shutdown = () => {
    if (closed) return
    closed = true
    clearBuffers()
    latch.openUnsafe()
  }

  const enqueue = (event: OpenCodeEvent, encoded: string, bytes: number, compacted: boolean): boolean => {
    if (closed) return false

    const superseded = supersededProgressKey(event)
    if (superseded !== undefined) evictKey(superseded)

    const key = coalesceKey(event)
    if (key !== undefined) {
      const existing = byKey.get(key)
      if (existing !== undefined) {
        const nextBytes = bufferedBytes - existing.bytes + bytes
        if (size > 1 && nextBytes > options.maxBufferedBytes) {
          options.onOverflow(subscriber)
          fail(
            new SubscriberOverflowError({
              capacity: options.capacity,
              bufferedBytes: nextBytes,
              maxBufferedBytes: options.maxBufferedBytes,
            }),
          )
          return false
        }
        existing.event = event
        existing.encoded = encoded
        existing.bytes = bytes
        existing.compacted = compacted
        bufferedBytes = nextBytes
        return true
      }
    }

    const nextBytes = bufferedBytes + bytes
    if (size >= options.capacity || (size > 0 && nextBytes > options.maxBufferedBytes)) {
      options.onOverflow(subscriber)
      fail(
        new SubscriberOverflowError({
          capacity: options.capacity,
          bufferedBytes: nextBytes,
          maxBufferedBytes: options.maxBufferedBytes,
        }),
      )
      return false
    }

    const entry: QueueEntry = { event, encoded, bytes, compacted, key, dropped: false }
    queue.push(entry)
    size += 1
    bufferedBytes = nextBytes
    if (key !== undefined) byKey.set(key, entry)
    latch.openUnsafe()
    return true
  }

  const shiftEntry = (): QueueEntry | undefined => {
    while (head < queue.length) {
      const entry = queue[head++]!
      if (entry.dropped) continue
      size -= 1
      bufferedBytes -= entry.bytes
      if (entry.key !== undefined && byKey.get(entry.key) === entry) byKey.delete(entry.key)
      if (head === queue.length) {
        queue = []
        head = 0
      } else if (head > 64 && head * 2 >= queue.length) {
        queue = queue.slice(head)
        head = 0
      }
      return entry
    }
    queue = []
    head = 0
    return
  }

  const formatForSubscriber = (entry: QueueEntry): string | undefined => {
    if (!progressSnapshots) return entry.encoded

    if (entry.event.type === "session.tool.success" || entry.event.type === "session.tool.failed") {
      const key = toolCallKey(entry.event)
      if (key !== undefined) progressSnapshots.delete(key)
      return entry.encoded
    }

    if (entry.event.type !== "session.tool.progress") return entry.encoded

    const key = toolCallKey(entry.event)
    const data = entry.event.data as JsonRecord
    if (key === undefined || !isRecord(data.metadata)) return entry.encoded

    const metadata = data.metadata as Record<string, Schema.Json>
    const previous = progressSnapshots.get(key)
    if (previous !== undefined) {
      const diffed = ToolProgress.diffMetadata(previous, metadata)
      if (diffed !== undefined) {
        progressSnapshots.delete(key)
        progressSnapshots.set(key, diffed.snapshot)
        const patched = { ...entry.event, data: { ...data, metadata: diffed.metadata } } as OpenCodeEvent
        const bounded = renderBounded(patched, options.render, options.maxEventBytes)
        if (bounded !== undefined) return bounded.encoded
      }
    }

    if (entry.compacted) {
      progressSnapshots.delete(key)
      return entry.encoded
    }

    const snapshot = ToolProgress.snapshotMetadata(metadata)
    if (snapshot !== undefined) {
      progressSnapshots.delete(key)
      progressSnapshots.set(key, snapshot)
      if (progressSnapshots.size > MAX_TRACKED_PROGRESS_CALLS) {
        const oldest = progressSnapshots.keys().next().value
        if (oldest !== undefined) progressSnapshots.delete(oldest)
      }
    }
    return entry.encoded
  }

  const take = (): Effect.Effect<string | undefined, Error> =>
    Effect.gen(function* () {
      while (true) {
        const entry = shiftEntry()
        if (entry !== undefined) {
          const formatted = formatForSubscriber(entry)
          if (formatted !== undefined) return formatted
          continue
        }
        if (failure !== undefined) return yield* Effect.fail(failure)
        if (closed) return undefined
        latch.closeUnsafe()
        if (size > 0 || closed || failure !== undefined) continue
        yield* latch.await
      }
    })

  const events: Stream.Stream<string, Error> = Stream.unfold(undefined, () =>
    take().pipe(Effect.map((item) => (item === undefined ? undefined : ([item, undefined] as const)))),
  )

  const subscriber: SubscriberState = {
    types: options.types,
    progress: options.progress,
    enqueue,
    fail,
    shutdown,
    events,
  }
  return subscriber
}

function normalizeSubscribeOptions(options?: ReadonlyArray<string> | SubscribeOptions): SubscribeOptions {
  if (options === undefined) return {}
  if (Array.isArray(options)) return { types: options }
  return options as SubscribeOptions
}

export const make = Effect.fn("EventFeed.make")(function* (
  observe: (subscriber: Bus.Subscriber) => Effect.Effect<Bus.Unsubscribe>,
  options?: {
    readonly capacity?: number
    readonly maxBufferedBytes?: number
    readonly maxEventBytes?: number
    readonly encode?: (event: OpenCodeEvent) => string
    readonly extensions?: ReadonlyArray<Extension>
  },
) {
  const capacity = options?.capacity ?? SubscriberCapacity
  const maxBufferedBytes = options?.maxBufferedBytes ?? SubscriberMaxBytes
  const maxEventBytes = options?.maxEventBytes ?? MaxEventBytes
  const render = options?.encode ?? frame
  const subscribers = new Set<SubscriberState>()

  const failAll = (error: Error) =>
    Effect.sync(() => {
      const current = Array.from(subscribers)
      subscribers.clear()
      for (const subscriber of current) subscriber.fail(error)
    })

  const removeSubscriber = (subscriber: SubscriberState) => {
    subscribers.delete(subscriber)
  }

  const publish = Effect.fnUntraced(function* (event: Event.Payload) {
    if (!isOpenCodeEvent(event)) return
    let rendered: { readonly encoded: string; readonly bytes: number; readonly compacted: boolean } | undefined
    for (const subscriber of Array.from(subscribers)) {
      if (subscriber.types && !subscriber.types.has(event.type)) continue
      if (rendered === undefined) {
        const result = yield* Effect.try({
          try: () => renderBounded(event, render, maxEventBytes),
          catch: (cause) => new EncodingError({ eventID: event.id, eventType: event.type, cause }),
        }).pipe(
          Effect.catch((error) =>
            Effect.logError("Failed to encode public event", {
              eventID: error.eventID,
              eventType: error.eventType,
              cause: error.cause,
            }).pipe(Effect.andThen(failAll(error)), Effect.as(null)),
          ),
        )
        if (result === null) return
        if (result === undefined) {
          yield* Effect.logWarning("Dropped oversized public event exceeding frame limit", {
            eventID: event.id,
            eventType: event.type,
            maxEventBytes,
          })
          return
        }
        if (result.compacted) {
          yield* Effect.logWarning("Compacted oversized public event for live stream", {
            eventID: event.id,
            eventType: event.type,
            originalBytes: result.originalBytes,
            compactedBytes: result.bytes,
            maxEventBytes,
          })
        }
        rendered = { encoded: result.encoded, bytes: result.bytes, compacted: result.compacted }
      }
      subscriber.enqueue(event, rendered.encoded, rendered.bytes, rendered.compacted)
    }
  })

  const unsubscribe = yield* observe(publish)
  yield* Effect.addFinalizer(() => unsubscribe)

  return Service.of({
    subscribe: (input) =>
      Effect.gen(function* () {
        const normalized = normalizeSubscribeOptions(input)
        const subscriber = yield* Effect.acquireRelease(
          Effect.sync(() => {
            const sub = makeSubscriber({
              types: normalized.types?.length ? new Set(normalized.types) : undefined,
              progress: normalized.progress ?? "full",
              capacity,
              maxBufferedBytes,
              maxEventBytes,
              render,
              onOverflow: removeSubscriber,
            })
            subscribers.add(sub)
            return sub
          }),
          (sub) =>
            Effect.sync(() => {
              subscribers.delete(sub)
              sub.shutdown()
            }),
        )
        const id = crypto.randomUUID()
        // An extension never fails the stream: an event it cannot encode is dropped, and a failed `open` only loses
        // that extension's events for this stream.
        const send = (event: OpenCodeEvent) =>
          Effect.suspend(() => {
            if (!subscribers.has(subscriber)) return Effect.void
            return Effect.try(() => renderBounded(event, render, maxEventBytes)).pipe(
              Effect.flatMap((result) =>
                result === undefined
                  ? Effect.logWarning("Dropped oversized extension event exceeding frame limit", {
                      type: event.type,
                      maxEventBytes,
                    })
                  : Effect.sync(() => {
                      subscriber.enqueue(event, result.encoded, result.bytes, result.compacted)
                    }),
              ),
              Effect.catchCause((cause) =>
                Effect.logError("Failed to encode extension event", { type: event.type, cause }),
              ),
            )
          })
        const scope = yield* Scope.Scope
        yield* Effect.forEach(
          options?.extensions ?? [],
          (extension) =>
            Effect.gen(function* () {
              const child = yield* Scope.fork(scope)
              yield* extension.open(id, send).pipe(
                Scope.provide(child),
                Effect.catchCause((cause) =>
                  Effect.logError("Event stream extension failed", { cause }).pipe(
                    Effect.andThen(Scope.close(child, Exit.void)),
                  ),
                ),
              )
            }),
          { discard: true },
        )
        return { id, events: subscriber.events }
      }),
  })
})

export const layer = <R>(...extensions: ReadonlyArray<Effect.Effect<Extension, never, R>>) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const bus = yield* Bus.Service
      return yield* make(bus.listen, { extensions: yield* Effect.all(extensions) })
    }),
  )
