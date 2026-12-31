export * as EventFeed from "./event-feed"

import { Bus } from "@opencode/core/bus"
import { Event } from "@opencode/schema/event"
import { isOpenCodeEvent, type OpenCodeEvent } from "@opencode/protocol/groups/event"
import { Cause, Channel, Context, Duration, Effect, Exit, Fiber, Layer, Scheduler, Schema, Scope, Stream } from "effect"

export const SubscriberCapacity = 4_096

/** Default maximum queued UTF-8 bytes per subscriber before evicting with `SubscriberOverflowError`. */
export const SubscriberMaxBytes = 4 * 1024 * 1024

export const HeartbeatInterval: Duration.Input = "15 seconds"
export const HeartbeatFrame = ": heartbeat\n\n"

const encoder = new TextEncoder()
const HeartbeatBytes = encoder.encode(HeartbeatFrame)
const DoneExit: Exit.Exit<never, Error | Cause.Done> = Exit.fail(Cause.Done())

export interface EncodedFrame {
  readonly text: string
  readonly byteLength: number
  bytes: Uint8Array | undefined
}

const HeartbeatEncoded: EncodedFrame = {
  text: HeartbeatFrame,
  byteLength: HeartbeatBytes.byteLength,
  bytes: HeartbeatBytes,
}

export interface SubscribeOptions {
  readonly heartbeat?: boolean
}

export interface ExtensionChannel {
  /** Shared encoder reference per feed so extensions can reuse one encoded frame across streams on the same feed. */
  readonly encode: (event: OpenCodeEvent) => EncodedFrame | Effect.Effect<void>
  readonly offer: (frame: EncodedFrame) => void
}

export class SubscriberOverflowError extends Schema.TaggedError<SubscriberOverflowError>()(
  "EventFeed.SubscriberOverflow",
  {
    capacity: Schema.Int,
    maxBytes: Schema.optional(Schema.Int),
  },
) {
  override get message() {
    if (this.maxBytes !== undefined) return `Subscriber queue exceeded ${this.maxBytes} bytes`
    return `Subscriber queue exceeded ${this.capacity} frames`
  }
}

export class EncodingError extends Schema.TaggedError<EncodingError>()("EventFeed.EncodingError", {
  eventID: Event.ID,
  eventType: Schema.String,
  cause: Schema.Defect(),
}) {}

export type Error = SubscriberOverflowError | EncodingError

export interface Interface {
  /** Opens a stream of encoded events, with the random ID that addresses it, e.g. to subscribe it to more events. */
  readonly subscribe: (
    types?: ReadonlyArray<string>,
    options?: SubscribeOptions,
  ) => Effect.Effect<{ readonly id: string; readonly events: Stream.Stream<string, Error> }, never, Scope.Scope>
  /** Opens a stream of pre-encoded UTF-8 SSE frames shared across subscribers. */
  readonly subscribeBytes: (
    types?: ReadonlyArray<string>,
    options?: SubscribeOptions,
  ) => Effect.Effect<{ readonly id: string; readonly events: Stream.Stream<Uint8Array, Error> }, never, Scope.Scope>
}

/**
 * Adds events from outside the bus. `open` runs once for each stream, with its ID and a `send` that reaches that
 * stream, whatever its `types`, until the stream closes along with the scope `open` gets.
 */
export interface Extension {
  readonly open: (
    stream: string,
    send: (event: OpenCodeEvent) => Effect.Effect<void>,
    channel: ExtensionChannel,
  ) => Effect.Effect<void, never, Scope.Scope>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/server/EventFeed") {}

export function frame(event: OpenCodeEvent) {
  return `data: ${JSON.stringify(event)}\n\n`
}

export function frameBytes(event: OpenCodeEvent) {
  return encoder.encode(frame(event))
}

class EncodeFailure {
  constructor(readonly cause: unknown) {}
}

type PullExit<T> = Exit.Exit<readonly [T, ...Array<T>], Error | Cause.Done>

interface SubscriberBase {
  readonly types: ReadonlySet<string> | undefined
  readonly heartbeat: boolean
  bytes: number
  scheduled: boolean
  closed: Exit.Exit<never, Error | Cause.Done> | undefined
}

interface SubscriberQueue<T> extends SubscriberBase {
  items: Array<T>
  waiter: ((exit: PullExit<T>) => void) | undefined
}

interface TextSubscriber extends SubscriberQueue<string> {
  readonly kind: "text"
}

interface BytesSubscriber extends SubscriberQueue<Uint8Array> {
  readonly kind: "bytes"
}

type Subscriber = TextSubscriber | BytesSubscriber

function isNonEmpty<T>(items: Array<T>): items is [T, ...Array<T>] {
  return items.length > 0
}

export const make = Effect.fn("EventFeed.make")(function* (
  observe: (subscriber: Bus.Subscriber) => Effect.Effect<Bus.Unsubscribe>,
  options?: {
    readonly capacity?: number
    readonly maxBytes?: number
    readonly heartbeatInterval?: Duration.Input
    readonly encode?: (event: OpenCodeEvent) => string
    readonly extensions?: ReadonlyArray<Extension>
  },
) {
  const capacity = options?.capacity ?? SubscriberCapacity
  const maxBytes = options?.maxBytes ?? SubscriberMaxBytes
  const heartbeatInterval = options?.heartbeatInterval ?? HeartbeatInterval
  const render = options?.encode ?? frame
  const extensions = options?.extensions ?? []
  const feedScope = yield* Scope.Scope
  const feedContext = yield* Effect.context<never>()
  const scheduler = yield* Scheduler.Scheduler
  const dispatcher = scheduler.makeDispatcher()

  const subscribers = new Set<Subscriber>()
  const wildcards = new Set<Subscriber>()
  const byType = new Map<string, Set<Subscriber>>()
  const heartbeats = new Set<Subscriber>()
  let dirty: Array<Subscriber> = []
  let flushScheduled = false
  let byteSubscriberCount = 0
  let heartbeatTask: { active: boolean; fiber: Fiber.Fiber<void, never> | undefined } | undefined

  const flushSubscriber = <T>(sub: SubscriberQueue<T>) => {
    if (sub.waiter === undefined || !isNonEmpty(sub.items)) return
    const items = sub.items
    sub.items = []
    sub.bytes = 0
    const waiter = sub.waiter
    sub.waiter = undefined
    waiter(Exit.succeed(items))
  }

  const flush = () => {
    flushScheduled = false
    const batch = dirty
    dirty = []
    for (let i = 0; i < batch.length; i += 1) {
      const sub = batch[i]
      if (sub === undefined) continue
      sub.scheduled = false
      if (sub.kind === "bytes") {
        flushSubscriber(sub)
        continue
      }
      flushSubscriber(sub)
    }
  }

  const scheduleFlush = (sub: Subscriber) => {
    if (sub.scheduled) return
    sub.scheduled = true
    dirty.push(sub)
    if (flushScheduled) return
    flushScheduled = true
    dispatcher.scheduleTask(flush, 0)
  }

  const stopHeartbeat = () => {
    const current = heartbeatTask
    if (current === undefined) return
    heartbeatTask = undefined
    current.active = false
    current.fiber?.interruptUnsafe()
  }

  const remove = (sub: Subscriber) => {
    if (!subscribers.delete(sub)) return
    if (sub.kind === "bytes") byteSubscriberCount -= 1
    if (sub.heartbeat) {
      heartbeats.delete(sub)
      if (heartbeats.size === 0) stopHeartbeat()
    }
    if (sub.types === undefined) {
      wildcards.delete(sub)
      return
    }
    for (const type of sub.types) {
      const bucket = byType.get(type)
      if (!bucket) continue
      bucket.delete(sub)
      if (bucket.size === 0) byType.delete(type)
    }
  }

  const close = (sub: Subscriber, exit: Exit.Exit<never, Error | Cause.Done>) => {
    if (sub.closed !== undefined) return
    remove(sub)
    sub.items = []
    sub.bytes = 0
    sub.closed = exit
    if (sub.waiter === undefined) return
    const waiter = sub.waiter
    sub.waiter = undefined
    waiter(exit)
  }

  const fail = (error: Error) =>
    Effect.sync(() => {
      const exit = Exit.fail(error)
      const current = Array.from(subscribers)
      for (const sub of current) close(sub, exit)
    })

  const offerItem = <T extends string | Uint8Array>(
    sub: SubscriberQueue<T>,
    owner: Subscriber,
    item: T,
    byteLength: number,
  ) => {
    if (sub.closed !== undefined) return
    if (sub.waiter === undefined && sub.items.length > 0 && sub.bytes + byteLength > maxBytes) {
      close(owner, Exit.fail(new SubscriberOverflowError({ capacity, maxBytes })))
      return
    }
    if (sub.items.length >= capacity) {
      if (capacity <= 0 && sub.waiter !== undefined) {
        const waiter = sub.waiter
        sub.waiter = undefined
        waiter(Exit.succeed([item] as const))
        return
      }
      close(owner, Exit.fail(new SubscriberOverflowError({ capacity })))
      return
    }
    sub.items.push(item)
    sub.bytes += byteLength
    if (sub.waiter !== undefined) scheduleFlush(owner)
  }

  const offer = (sub: Subscriber, encoded: EncodedFrame) => {
    if (sub.kind === "bytes") {
      const bytes = (encoded.bytes ??= encoder.encode(encoded.text))
      offerItem(sub, sub, bytes, encoded.byteLength)
      return
    }
    offerItem(sub, sub, encoded.text, encoded.byteLength)
  }

  const startHeartbeat = Effect.uninterruptible(
    Effect.gen(function* () {
      if (heartbeatTask !== undefined) return
      const token: { active: boolean; fiber: Fiber.Fiber<void, never> | undefined } = {
        active: true,
        fiber: undefined,
      }
      heartbeatTask = token
      // Fork with the feed's creation context so the shared timer never retains a caller's request context.
      const fiber = yield* Effect.gen(function* () {
        while (token.active) {
          yield* Effect.sleep(heartbeatInterval)
          if (!token.active) return
          for (const sub of heartbeats) offer(sub, HeartbeatEncoded)
        }
      }).pipe(Effect.forkIn(feedScope, { startImmediately: true }), Effect.setContext(feedContext))
      if (!token.active || heartbeats.size === 0) {
        token.active = false
        if (heartbeatTask === token) heartbeatTask = undefined
        fiber.interruptUnsafe()
        return
      }
      token.fiber = fiber
    }),
  )

  const tryEncode = (event: OpenCodeEvent): EncodedFrame | EncodeFailure => {
    try {
      const text = render(event)
      if (byteSubscriberCount > 0) {
        const bytes = encoder.encode(text)
        return { text, byteLength: bytes.byteLength, bytes }
      }
      return { text, byteLength: Buffer.byteLength(text, "utf8"), bytes: undefined }
    } catch (cause) {
      return new EncodeFailure(cause)
    }
  }

  const encodeExtension = (event: OpenCodeEvent): EncodedFrame | Effect.Effect<void> => {
    const encoded = tryEncode(event)
    if (encoded instanceof EncodeFailure) {
      return Effect.logError("Failed to encode extension event", { type: event.type, cause: encoded.cause })
    }
    return encoded
  }

  const publish = (event: Event.Payload): Effect.Effect<void> =>
    Effect.suspend(() => {
      if (!isOpenCodeEvent(event)) return Effect.void
      const typed = byType.get(event.type)
      if (wildcards.size === 0 && (typed === undefined || typed.size === 0)) return Effect.void
      const encoded = tryEncode(event)
      if (encoded instanceof EncodeFailure) {
        const error = new EncodingError({ eventID: event.id, eventType: event.type, cause: encoded.cause })
        return Effect.logError("Failed to encode public event", {
          eventID: error.eventID,
          eventType: error.eventType,
          cause: error.cause,
        }).pipe(Effect.andThen(fail(error)))
      }
      for (const sub of wildcards) offer(sub, encoded)
      if (typed !== undefined) for (const sub of typed) offer(sub, encoded)
      return Effect.void
    })

  const register = (sub: Subscriber) => {
    subscribers.add(sub)
    if (sub.kind === "bytes") byteSubscriberCount += 1
    if (sub.heartbeat) heartbeats.add(sub)
    if (sub.types === undefined) {
      wildcards.add(sub)
      return
    }
    for (const type of sub.types) {
      const bucket = byType.get(type)
      if (bucket) {
        bucket.add(sub)
        continue
      }
      byType.set(type, new Set([sub]))
    }
  }

  const toStream = <T extends string | Uint8Array>(sub: SubscriberQueue<T>): Stream.Stream<T, Error> =>
    Stream.fromChannel(
      Channel.fromPull(
        Effect.succeed(
          Effect.suspend(() => {
            if (isNonEmpty(sub.items)) {
              const batch = sub.items
              sub.items = []
              sub.bytes = 0
              return Effect.succeed(batch)
            }
            if (sub.closed !== undefined) return sub.closed
            return Effect.callback<readonly [T, ...Array<T>], Error | Cause.Done>((resume) => {
              sub.waiter = resume
              return Effect.sync(() => {
                if (sub.waiter === resume) sub.waiter = undefined
              })
            })
          }),
        ),
      ),
    )

  const openSubscriber = <S extends Subscriber>(sub: S) =>
    Effect.gen(function* () {
      yield* Effect.acquireRelease(
        Effect.sync(() => {
          register(sub)
          return sub
        }),
        (current) => Effect.sync(() => close(current, DoneExit)),
      )
      if (sub.heartbeat) yield* startHeartbeat
      const id = crypto.randomUUID()
      if (extensions.length === 0) return id
      const channel: ExtensionChannel = {
        encode: encodeExtension,
        offer: (encoded) => offer(sub, encoded),
      }
      // An extension never fails the stream: an event it cannot encode is dropped, and a failed `open` only loses
      // that extension's events for this stream.
      const send = (event: OpenCodeEvent): Effect.Effect<void> =>
        Effect.suspend(() => {
          if (sub.closed !== undefined) return Effect.void
          const encoded = encodeExtension(event)
          if ("text" in encoded) {
            offer(sub, encoded)
            return Effect.void
          }
          return encoded
        })
      const scope = yield* Scope.Scope
      yield* Effect.forEach(
        extensions,
        (extension) =>
          Effect.gen(function* () {
            const child = yield* Scope.fork(scope)
            yield* extension.open(id, send, channel).pipe(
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
      return id
    })

  const unsubscribe = yield* observe(publish)
  yield* Effect.addFinalizer(() => Effect.sync(stopHeartbeat).pipe(Effect.andThen(unsubscribe)))

  return Service.of({
    subscribe: (types, subscribeOptions) =>
      Effect.gen(function* () {
        const sub: TextSubscriber = {
          kind: "text",
          types: types?.length ? new Set(types) : undefined,
          heartbeat: subscribeOptions?.heartbeat ?? false,
          items: [],
          bytes: 0,
          scheduled: false,
          waiter: undefined,
          closed: undefined,
        }
        const id = yield* openSubscriber(sub)
        return { id, events: toStream(sub) }
      }),
    subscribeBytes: (types, subscribeOptions) =>
      Effect.gen(function* () {
        const sub: BytesSubscriber = {
          kind: "bytes",
          types: types?.length ? new Set(types) : undefined,
          heartbeat: subscribeOptions?.heartbeat ?? false,
          items: [],
          bytes: 0,
          scheduled: false,
          waiter: undefined,
          closed: undefined,
        }
        const id = yield* openSubscriber(sub)
        return { id, events: toStream(sub) }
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