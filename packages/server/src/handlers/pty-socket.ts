import { LocationLifecycle } from "@opencode/core/location-lifecycle"
import { Deferred, Duration, Effect, Option, Queue } from "effect"
import { Socket } from "effect/socket"

export type Outbound = string | Uint8Array | Socket.CloseEvent

const REVOKE_CLOSE_TIMEOUT = "200 millis"

// Outbound frames flow through one queue drained by a single writer so replay, live output, and the close
// frame keep their order. Either side closing ends the connection normally, and every exit detaches.
//
// With `keepalive`, its frame is written whenever nothing else was for `interval`. A reverse proxy drops a WebSocket
// that carries nothing for its read timeout (nginx's is 60 seconds by default), so a terminal whose program is quiet,
// such as a watcher, would otherwise be disconnected.
export function runPtySocket<R>(input: {
  readonly socket: Socket.Socket
  readonly outbox: Queue.Dequeue<Outbound>
  readonly onOpen?: Effect.Effect<void, never, R>
  readonly onMessage: (message: string | Uint8Array) => Effect.Effect<void, never, R>
  readonly detach: () => void
  readonly keepalive?: { readonly frame: string; readonly interval: Duration.Input }
  readonly revoked?: Deferred.Deferred<void>
}) {
  const keepalive = input.keepalive
  const take = keepalive
    ? Queue.take(input.outbox).pipe(
        Effect.timeoutOption(keepalive.interval),
        Effect.map(Option.getOrElse(() => keepalive.frame)),
      )
    : Queue.take(input.outbox)
  const closeRevoked = input.socket.writer.pipe(
    Effect.flatMap((writer) => writer.write(new Socket.CloseEvent(1008, "revoked"))),
    Effect.timeoutOption(REVOKE_CLOSE_TIMEOUT),
    Effect.ignore,
  )
  const drain = Effect.gen(function* () {
    const writer = yield* input.socket.writer
    while (true) {
      const item = yield* take
      yield* writer.write(item)
      if (item instanceof Socket.CloseEvent) return
    }
  })
  const read = Effect.gen(function* () {
    const reader = yield* input.socket.reader
    if (input.onOpen) yield* input.onOpen
    while (true) yield* Effect.forEach(yield* reader.pull, input.onMessage, { discard: true })
  })
  const loop = Effect.raceFirst(drain, read)
  const revoked = input.revoked
  const run = revoked
    ? Effect.gen(function* () {
        if (yield* Deferred.isDone(revoked)) {
          // Open the upgraded socket only long enough to send 1008 without running onOpen or reading frames.
          yield* input.socket.reader.pipe(
            Effect.andThen(closeRevoked),
            Effect.timeoutOption(REVOKE_CLOSE_TIMEOUT),
            Effect.ignore,
          )
          return
        }
        // Interrupt both read and drain immediately on revocation so a stalled outbox cannot keep the socket alive.
        const outcome = yield* Effect.raceFirst(
          loop.pipe(Effect.as("closed" as const)),
          Deferred.await(revoked).pipe(Effect.as("revoked" as const)),
        )
        if (outcome === "revoked") yield* closeRevoked
      })
    : loop
  return run.pipe(
    Effect.ensuring(Effect.sync(input.detach)),
    Effect.catchReason("SocketError", "SocketCloseError", () => Effect.void),
    Effect.orDie,
  )
}

// A socket borrows its Location for as long as it stays open. Its client reconnects right away when the socket
// closes, so it keeps the idle sweep from evicting the Location (eviction would only boot a fresh one). Any other
// shutdown (reload, VCS init, debug eviction) closes the socket with 1012, which releases the borrow so the
// Location's scope can close, and the client reconnects to the replacement.
export const holdLocation = Effect.fnUntraced(function* (outbox: Queue.Enqueue<Outbound>) {
  const lifecycle = yield* LocationLifecycle.Service
  yield* lifecycle.retain
  yield* lifecycle.awaitShutdown.pipe(
    Effect.andThen(Queue.offer(outbox, new Socket.CloseEvent(1012, "location shut down"))),
    Effect.forkChild,
  )
})
