export * as WorkerClient from "./worker-client.js"

import { Cause, Deferred, Effect, Queue, Sink, Stream } from "effect"
import { Environment } from "../environment/index.js"
import type { Workspace } from "../workspace.js"
import { Machine } from "./index.js"
import { Link } from "./link.js"
import type { ToWorker } from "./wire.js"

const HELLO_DEADLINE = "10 seconds"

/** Encodes a single UTF-8 JSON payload with a 4-byte big-endian uint32 length prefix. */
export const encodeStdioFrame = (payload: Uint8Array) => Link.encodeFrame(payload, Link.MAX_MESSAGE)

/** O(N) incremental parser for 4-byte big-endian uint32 length-prefixed JSON frames. */
export const createStdioFrameDecoder = () => Link.createFrameDecoder(Link.MAX_MESSAGE)

const decodeStdioFrames = (stdout: Stream.Stream<Uint8Array, unknown>): Stream.Stream<Uint8Array, Link.Refused> =>
  Stream.suspend(() => {
    const decoder = createStdioFrameDecoder()
    return stdout.pipe(
      Stream.mapError(() => new Link.Refused()),
      Stream.flatMap((chunk) => Stream.fromArrayEffect(Effect.fromResult(decoder.push(chunk)))),
      Stream.concat(Stream.suspend(() => (decoder.hasPartial() ? Stream.fail(new Link.Refused()) : Stream.empty))),
    )
  })

/**
 * Adapts a live `Machine.Connection` into a scoped `Environment.Driver`, reusing the worker wire protocol's
 * 8 symlink-safe file operations and streaming process spawner for any pipe-mode or stream target.
 *
 * Pass an existing `machine` to keep running processes tracked across reconnects (closing the scope ends only
 * this connection); omit it for a single-connection driver whose scope owns and closes the machine.
 */
export const fromConnection = Effect.fn("WorkerClient.fromConnection")(function* (
  id: Environment.ID,
  connection: Machine.Connection,
  existing?: Machine.Interface,
) {
  const machine = existing ?? Machine.make(id)
  if (!existing) {
    yield* Effect.addFinalizer(() =>
      Effect.sync(() => machine.close(new Machine.NotSent({ machine: id, offline: { _tag: "Disconnected" } }))),
    )
  }
  yield* Effect.forkScoped(machine.connect(connection), { startImmediately: true })
  return {
    spawner: machine.environment.spawner,
    spawnToFile: machine.environment.spawnToFile,
    overrides: machine.environment.files,
    // The machine this connection's hello describes. Home follows the machine's newest connection, failing offline.
    options: { ...Machine.rules(connection.hello), home: machine.environment.home },
  } satisfies Environment.Driver
})

export interface StdioPipe {
  readonly stdin: Sink.Sink<void, Uint8Array, unknown, unknown>
  readonly stdout: Stream.Stream<Uint8Array, unknown>
}

/**
 * Pipe mode: speaks 4-byte big-endian length-prefixed `wire.ts` JSON frames over an already-authenticated
 * duplex byte stream (such as container `exec`) and returns a scoped `Environment.Driver`.
 */
export const stdio = Effect.fn("WorkerClient.stdio")(function* (
  id: Environment.ID | Workspace.ID,
  io: StdioPipe,
  existing?: Machine.Interface,
) {
  const environmentID = Environment.ID.make(id)
  const pull = yield* Stream.toPull(decodeStdioFrames(io.stdout))
  const first = yield* pull.pipe(
    Effect.flatMap((batch) => {
      const parsed = Link.parseHello(batch[0])
      if (parsed._tag === "Accepted") return Effect.succeed({ hello: parsed.hello, rest: batch.slice(1) })
      return Link.logRefusal(environmentID, parsed.reason).pipe(Effect.andThen(Effect.fail(new Link.Refused())))
    }),
    Effect.timeout(HELLO_DEADLINE),
    Effect.catchCause(() => Effect.fail(new Link.Refused())),
  )

  const outbox = yield* Queue.unbounded<ToWorker, Cause.Done>()
  const ended = yield* Deferred.make<void>()
  const end = Effect.andThen(Deferred.succeed(ended, undefined), Queue.end(outbox))
  yield* Effect.addFinalizer(() => end)

  const outbound = Stream.fromQueue(outbox).pipe(
    Stream.mapEffect((message) =>
      Effect.flatMap(Link.workerCodec.encode(message), (bytes) => Effect.fromResult(encodeStdioFrame(bytes))),
    ),
  )
  yield* Effect.forkScoped(Stream.run(outbound, io.stdin).pipe(Effect.ignore, Effect.ensuring(end)), {
    startImmediately: true,
  })

  const messages = Stream.suspend(() =>
    Deferred.isDoneUnsafe(ended)
      ? Stream.empty
      : Stream.fromPull(Effect.succeed(pull)).pipe(
          Stream.prepend(first.rest),
          Stream.mapEffect((bytes) =>
            Deferred.isDoneUnsafe(ended) ? Effect.fail(new Link.Refused()) : Link.workerCodec.decode(bytes),
          ),
          Stream.interruptWhen(Deferred.await(ended)),
          Stream.ignore,
          Stream.ensuring(end),
        ),
  )

  return yield* fromConnection(
    environmentID,
    {
      hello: first.hello,
      send: (message) => {
        Queue.offerUnsafe(outbox, message)
      },
      messages,
    },
    existing,
  )
})
