export * as Photon from "./photon.js"

import { Effect, Exit, Schema, Semaphore } from "effect"
import type { Worker } from "node:worker_threads"
import type { FileSystem } from "../filesystem.js"
import { DecodeError, ResizerUnavailableError, SizeError, type Limits } from "../image.js"
import { PhotonNormalize } from "./photon-normalize.js"
import type { Reply, Request } from "./photon-worker.js"

// The worker holds photon's wasm heap (hundreds of MB after a large image);
// terminating it when idle returns that memory to the OS.
const WORKER_IDLE_MILLIS = 10_000

export class WorkerUnavailableError extends Schema.TaggedError<WorkerUnavailableError>()(
  "Image.Photon.WorkerUnavailableError",
  { cause: Schema.Defect() },
) {}

// Resolves once the worker has loaded photon. Anything else (no worker_threads,
// a bundle without the worker entry, photon failing to load) means the worker
// is unavailable, and a worker that never got ready is terminated.
export const spawnWorker = (url?: URL) =>
  Effect.tryPromise({
    try: async (signal) => {
      const { Worker } = await import("node:worker_threads")
      const worker = new Worker(url ?? new URL("./photon-worker.js", import.meta.url))
      // Only fires on interruption, which discards the worker even if it just got ready.
      const abort = () => void worker.terminate()
      if (signal.aborted) abort()
      signal.addEventListener("abort", abort, { once: true })
      try {
        await new Promise<void>((resolve, reject) => {
          worker.once("message", () => resolve())
          worker.once("error", reject)
          worker.once("exit", (code) => reject(new Error(`photon worker exited with code ${code}`)))
        })
      } catch (cause) {
        void worker.terminate()
        throw cause
      }
      return worker
    },
    catch: (cause) => new WorkerUnavailableError({ cause }),
  })

// A panic or an unreadable reply fails the request the way an in-process
// photon throw would. The worker is only ref'd while a request is pending.
const request = <A>(worker: Worker, message: Request, accept: (reply: Reply) => A | undefined) =>
  Effect.callback<A>((resume) => {
    const settle = (effect: Effect.Effect<A>) => {
      cleanup()
      resume(effect)
    }
    const reply = (reply: Reply) => {
      const result = accept(reply)
      if (result === undefined) return settle(Effect.die(new Error(`unexpected photon reply ${reply._tag}`)))
      settle(Effect.succeed(result))
    }
    const error = (error: Error) => settle(Effect.die(new Error(error.message)))
    const exit = (code: number) => settle(Effect.die(new Error(`photon worker exited with code ${code}`)))
    const cleanup = () => {
      worker.off("message", reply).off("messageerror", error).off("error", error).off("exit", exit)
      worker.unref()
    }
    worker.on("message", reply).on("messageerror", error).on("error", error).on("exit", exit)
    worker.ref()
    worker.postMessage(message)
    return Effect.sync(cleanup)
  })

// One operation photon serves, phrased so the worker path and the in-process
// fallback share the same worker, semaphore and module cache.
type Job<A> = {
  readonly message: Request
  readonly accept: (reply: Reply) => A | undefined
  readonly run: (photon: PhotonNormalize.Photon) => A
}

// One worker and one in-process photon, shared by every operation of the pool.
function makePool(spawn: Effect.Effect<Worker, WorkerUnavailableError>, idleMillis = WORKER_IDLE_MILLIS) {
  // One request at a time, so a worker never holds a queue that a panic could
  // take down with it, and a stale reply can never answer the next request.
  const permit = Semaphore.makeUnsafe(1)
  let current: Worker | undefined
  let idle: ReturnType<typeof setTimeout> | undefined
  // Set while a request is in flight, so an idle timer queued before it can't terminate the worker under it.
  let busy = false
  let useWorker = true
  let photon: Promise<PhotonNormalize.Photon> | undefined

  const discard = (worker: Worker) => {
    if (current === worker) current = undefined
    void worker.terminate()
  }
  const track = (worker: Worker) =>
    Effect.sync(() => {
      current = worker
      worker.unref()
      // A worker that dies while idle is replaced by the next call.
      const forget = () => {
        if (current === worker) current = undefined
      }
      worker.on("error", forget).once("exit", forget)
      return worker
    })
  // Interruptible only while spawning and while the request runs, so from the
  // moment a worker exists it is either tracked with an idle timer or discarded.
  // A failed or interrupted request takes its worker down: the heap may be
  // poisoned, or the worker is still busy with a reply nobody will read.
  const inWorker = <A>(job: Job<A>) =>
    Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        clearTimeout(idle)
        const worker = current ?? (yield* restore(spawn).pipe(Effect.flatMap(track)))
        busy = true
        return yield* restore(request(worker, job.message, job.accept)).pipe(
          Effect.onExit((exit) =>
            Effect.sync(() => {
              busy = false
              if (Exit.isFailure(exit)) return discard(worker)
              // Unref'd so an idle worker never holds the process open.
              idle = setTimeout(() => {
                if (!busy) discard(worker)
              }, idleMillis)
              idle.unref()
            }),
          ),
        )
      }),
    ).pipe(permit.withPermits(1))
  const inProcess = <A>(job: Job<A>) =>
    Effect.tryPromise({
      try: () => (photon ??= PhotonNormalize.load()),
      catch: () => new ResizerUnavailableError(),
    }).pipe(Effect.map((loaded) => job.run(loaded)))
  // Fail typed before touching URLs, workers or module loading: workerd has
  // no photon artifact, and a throw outside the typed path (its undefined
  // import.meta.url was one) turns any image-bearing prompt into a 500.
  const run = <A>(job: Job<A>) =>
    Effect.gen(function* () {
      if (!PhotonNormalize.available) return yield* new ResizerUnavailableError()
      // A worker that never got ready is retired once per process, so every
      // later request goes straight to the main thread.
      if (!useWorker) return yield* inProcess(job)
      return yield* inWorker(job).pipe(
        Effect.catchTag("Image.Photon.WorkerUnavailableError", (error) => {
          if (!useWorker) return inProcess(job)
          useWorker = false
          return Effect.logWarning("photon worker unavailable, resizing images on the main thread", {
            cause: error.cause,
          }).pipe(Effect.andThen(inProcess(job)))
        }),
      )
    })

  return {
    normalize: Effect.fn("Image.Photon.normalize")(function* (
      resource: string,
      content: FileSystem.Content & { readonly encoding: "base64" },
      limits: Readonly<Limits>,
    ) {
      const result = yield* run({
        message: { _tag: "Normalize", content, limits },
        accept: (reply) => (reply._tag === "Done" ? reply.result : undefined),
        run: (loaded) => PhotonNormalize.normalize(loaded, content, limits),
      })
      switch (result._tag) {
        case "Unchanged":
          return content
        case "Content":
          return result.content
        case "DecodeError":
          return yield* new DecodeError({ resource })
        case "SizeError": {
          const { _tag, ...size } = result
          return yield* new SizeError({ resource, ...size })
        }
      }
    }),
    thumb: Effect.fn("Image.Photon.thumb")(function* (
      resource: string,
      bytes: Uint8Array,
      options: Readonly<PhotonNormalize.ThumbOptions>,
    ) {
      const result = yield* run({
        message: { _tag: "Thumb", bytes, options },
        accept: (reply) => (reply._tag === "ThumbDone" ? reply.result : undefined),
        run: (loaded) => PhotonNormalize.thumb(loaded, bytes, options),
      })
      if (result._tag === "DecodeError") return yield* new DecodeError({ resource })
      return { bytes: result.bytes, mime: result.mime }
    }),
  }
}

export function makeWith(spawn: Effect.Effect<Worker, WorkerUnavailableError>, idleMillis = WORKER_IDLE_MILLIS) {
  return makePool(spawn, idleMillis).normalize
}

export function makeThumbWith(spawn: Effect.Effect<Worker, WorkerUnavailableError>, idleMillis = WORKER_IDLE_MILLIS) {
  return makePool(spawn, idleMillis).thumb
}

// One worker per process, shared by every Location and by both operations.
const shared = makePool(spawnWorker())

export const make = Effect.succeed(shared.normalize)

export const thumb = shared.thumb
