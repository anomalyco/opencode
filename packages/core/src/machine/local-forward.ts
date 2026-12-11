export * as LocalForward from "./local-forward.js"

import type { Server, Socket } from "node:net"
import { Effect, Exit, FiberSet, Schema, Stream } from "effect"
import { Mux } from "./mux.js"

/** The only address a forward from this server listens on: a port forwarded to a machine is never reachable off-host. */
export const HOST = "127.0.0.1"

/** This server could not listen on the port: it is taken, not allowed, or the runtime has no TCP listener (workerd). */
export class ListenFailed extends Schema.TaggedError<ListenFailed>()("Machine.ListenFailed", {
  port: Schema.Int,
  reason: Schema.String,
}) {
  override get message() {
    return `This server cannot listen on ${HOST}:${this.port}: ${this.reason}`
  }
}

const reasonOf = (error: unknown) => {
  const code = typeof error === "object" && error !== null && "code" in error ? error.code : undefined
  if (code === "EADDRINUSE") return "the port is already in use"
  if (code === "EACCES" || code === "EPERM") return "not allowed to listen on the port"
  return error instanceof Error ? error.message : String(error)
}

const closed = () => new Error("Connection closed")

/** The socket's next chunk, `undefined` once the client half-closes. The socket stays paused between reads. */
const read = (socket: Socket) =>
  Effect.callback<Uint8Array | undefined, Error>((resume) => {
    if (socket.readableEnded) return resume(Effect.succeed(undefined))
    if (socket.destroyed) return resume(Effect.fail(closed()))
    const cleanup = () => {
      socket.off("data", onData)
      socket.off("end", onEnd)
      socket.off("close", onClose)
    }
    const onData = (chunk: Buffer) => {
      socket.pause()
      cleanup()
      resume(Effect.succeed(chunk))
    }
    const onEnd = () => {
      cleanup()
      resume(Effect.succeed(undefined))
    }
    const onClose = () => {
      cleanup()
      resume(Effect.fail(closed()))
    }
    socket.on("data", onData)
    socket.once("end", onEnd)
    socket.once("close", onClose)
    socket.resume()
    return Effect.sync(cleanup)
  })

/** Writes a chunk, waiting for the socket to drain when its buffer is full. */
const write = (socket: Socket, chunk: Uint8Array) => {
  if (socket.destroyed) return Effect.fail(closed())
  if (socket.write(chunk)) return Effect.void
  return Effect.callback<void, Error>((resume) => {
    const cleanup = () => {
      socket.off("drain", onDrain)
      socket.off("close", onClose)
    }
    const onDrain = () => {
      cleanup()
      resume(Effect.void)
    }
    const onClose = () => {
      cleanup()
      resume(Effect.fail(closed()))
    }
    socket.once("drain", onDrain)
    socket.once("close", onClose)
    return Effect.sync(cleanup)
  })
}

/** Half-closes the socket once what was written is flushed. */
const end = (socket: Socket) =>
  Effect.callback<void>((resume) => {
    if (socket.destroyed || socket.writableFinished) return resume(Effect.void)
    socket.once("close", () => resume(Effect.void))
    socket.end(() => resume(Effect.void))
  })

/**
 * Pipes one accepted connection over its channel. Each direction holds at most one chunk: the socket is read again only
 * once the channel took the last chunk (`send` waits while the channel's queue is over its window), and the channel's
 * chunks, whose taking returns the peer's credit, are taken only once the socket drained. A FIN either way half-closes
 * the other side; a failure on either side resets the channel, and the caller closes the socket. Either end of a
 * `forward` channel can use it, so it is also the TypeScript reference for the worker's side.
 */
export const pipe = (socket: Socket, channel: Mux.Channel) =>
  Effect.all(
    [
      Effect.gen(function* () {
        while (true) {
          const chunk = yield* read(socket)
          if (chunk === undefined) return yield* channel.finish()
          yield* channel.send(chunk)
        }
      }),
      channel.chunks.pipe(
        Stream.runForEach((chunk) => write(socket, chunk)),
        Effect.andThen(end(socket)),
      ),
    ],
    { concurrency: "unbounded", discard: true },
  ).pipe(
    Effect.onExit((exit) =>
      Effect.sync(() => {
        if (Exit.isSuccess(exit)) return
        if (Exit.hasInterrupts(exit)) return channel.reset(Mux.ResetCode.Cancel, "Forward ended")
        channel.reset(Mux.ResetCode.IoError, "Connection failed")
      }),
    ),
  )

/**
 * Listens on `127.0.0.1:<port>` for the life of the current scope, opening one channel per accepted connection with
 * `open`, which reports its own failures. A connection whose channel cannot be opened, such as one the worker refuses,
 * is reset at once. Closing the scope stops listening and resets every connection and its channel.
 */
export const listen = Effect.fn("LocalForward.listen")(function* <E>(
  port: number,
  open: () => Effect.Effect<Mux.Channel, E>,
) {
  const unavailable = (error: unknown) => new ListenFailed({ port, reason: reasonOf(error) })
  // Imported here, not at the top: workerd bundles this module and has no TCP listener.
  const net = yield* Effect.tryPromise({ try: () => import("node:net"), catch: unavailable })
  const fork = yield* FiberSet.makeRuntime<never, void, never>()
  const sockets = new Set<Socket>()
  const server: Server = yield* Effect.try({
    try: () => net.createServer({ allowHalfOpen: true, pauseOnConnect: true }),
    catch: unavailable,
  })
  yield* Effect.acquireRelease(
    Effect.callback<void, ListenFailed>((resume) => {
      const onError = (error: Error) => resume(Effect.fail(unavailable(error)))
      server.once("error", onError)
      server.listen({ host: HOST, port, exclusive: true }, () => {
        server.off("error", onError)
        resume(Effect.void)
      })
    }),
    () =>
      Effect.callback<void>((resume) => {
        server.close(() => resume(Effect.void))
        // Reset, not closed: a FIN would tell a client cut off mid-transfer that it got everything.
        for (const socket of sockets) socket.resetAndDestroy()
      }),
  )
  server.on("connection", (socket: Socket) => {
    sockets.add(socket)
    socket.once("close", () => sockets.delete(socket))
    // A socket error surfaces as a failed read or write; unheard, it would crash the process.
    socket.on("error", () => {})
    fork(
      open().pipe(
        Effect.flatMap((channel) =>
          pipe(socket, channel).pipe(
            Effect.tapCause((cause) => Effect.logDebug(`Forwarded connection on port ${port} ended`, cause)),
          ),
        ),
        // Only a connection both sides finished closes cleanly. One that failed, was cut, or whose channel could not
        // open is reset, so its client sees an error rather than a complete reply.
        Effect.onExit((exit) =>
          Effect.sync(() => (Exit.isSuccess(exit) ? socket.destroy() : socket.resetAndDestroy())),
        ),
        Effect.ignore,
      ),
    )
  })
  // A listener that fails once up is logged rather than left to crash the process.
  server.on("error", (error) => fork(Effect.logWarning(`Forward listener on port ${port} failed`, error)))
})
