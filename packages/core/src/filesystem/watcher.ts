export * as Watcher from "./watcher.js"

// @ts-ignore
import { createWrapper } from "@parcel/watcher/wrapper.js"
import type ParcelWatcher from "@parcel/watcher"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { isRecord } from "@opencode/util/record"
import { Cause, Context, Deferred, Effect, Exit, FiberSet, Layer, PubSub, RcMap, Scope, Stream } from "effect"
import { lazy } from "../util/lazy.js"
import { realpathSync, statSync, watch } from "node:fs"
import path from "path"
import loadBinding from "./watcher-binding.js"

const SUBSCRIBE_TIMEOUT_MS = 10_000

// Failures that mean fs.watch can never watch this path: Windows throws EISDIR
// on UNC/9P paths such as \\wsl.localhost, and the capability of a backend or
// the shape of a path does not change while the process runs. ENOENT stays out
// on purpose - a missing directory can appear later.
const UNSUPPORTED_WATCH_CODES = new Set(["EISDIR", "ENOTSUP", "ENOSYS", "ERR_INVALID_ARG_VALUE"])

const watcher = lazy((): typeof ParcelWatcher | undefined => {
  try {
    return createWrapper(loadBinding()) as typeof ParcelWatcher
  } catch {
    return
  }
})

function getBackend() {
  if (process.platform === "win32") return "windows"
  if (process.platform === "darwin") return "fs-events"
  if (process.platform === "linux") return "inotify"
}

export const hasNativeBinding = () => !!watcher()

/** Stable filesystem identity for a directory root so deleted-and-recreated roots can be detected. */
export const directoryIdentity = (target: string): Effect.Effect<string | undefined> =>
  Effect.sync(() => {
    try {
      const info = statSync(target, { bigint: true })
      const real = realpathSync(target)
      const birth = info.birthtimeNs > 0n ? `${info.birthtimeNs}` : ""
      if (info.ino !== 0n) return birth ? `${info.dev}:${info.ino}:${birth}:${real}` : `${info.dev}:${info.ino}:${real}`
      return birth ? `birth:${birth}:${real}` : undefined
    } catch {
      return undefined
    }
  })
export type Update = ParcelWatcher.Event

export type WatchInput =
  | { readonly path: string; readonly type: "file" }
  | { readonly path: string; readonly type: "entries"; readonly names: readonly string[] }
  | { readonly path: string; readonly type: "directory"; readonly ignore?: readonly string[] }

type Subscription = {
  readonly unsubscribe: () => Promise<void>
  /** Backend name for logging, e.g. "node" or "fs-events". */
  readonly backend?: string
}

type Target = {
  readonly target: string
  readonly ignore: readonly string[]
} & (
  | { readonly type: "entries"; readonly names: readonly string[] }
  | { readonly type: "file" | "directory"; readonly names?: readonly string[] }
)

export interface NativeInterface {
  readonly subscribe: (
    input: Target & {
      readonly publish: (update: Update) => void
      /** Registers cleanup that settles after an interrupted or timed-out native subscribe finishes closing. */
      readonly onPendingCleanup?: (cleanup: Promise<void>) => void
    },
  ) => Effect.Effect<Subscription | undefined>
}

/** Uses fs.watch for immediate entries and Parcel for recursive directories. */
export class Native extends Context.Service<Native, NativeInterface>()("@opencode/Watcher/Native") {}

export interface Interface {
  /** onReady runs after native acquisition and listener registration, when the stream is consumed. */
  readonly subscribe: (input: WatchInput, onReady?: Effect.Effect<void>) => Effect.Effect<Stream.Stream<Update>>
}

export interface Options {
  readonly enabled?: boolean
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Watcher") {}

interface TestInterface extends Interface {
  /** Delivers one update to every active watch whose target covers `update.path`. */
  readonly emit: (update: Update) => Effect.Effect<void>
  /** Returns every subscribe call observed so far, in order. */
  readonly subscriptions: () => Effect.Effect<readonly WatchInput[]>
}

export class Test extends Context.Service<Test, TestInterface>()("@opencode/Watcher/Test") {}

export const layer = (options?: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      if (options?.enabled === false) {
        return Service.of({ subscribe: () => Effect.succeed(Stream.empty) })
      }
      const native = yield* Native

      type DirectoryHandle = {
        readonly id: string
        readonly path: string
        readonly seq: number
        readonly identity: string | undefined
        readonly closed: Deferred.Deferred<void>
        retired: boolean
        closing: boolean
        subscription: Subscription | undefined
        closePromise: Promise<void> | undefined
        readonly retire: () => Effect.Effect<void>
      }

      // Tracks directory identities and active/closing handles using only public RcMap APIs, so a
      // replaced or closing directory watch finishes unsubscribing before native.subscribe runs
      // again on the same path (@parcel/watcher deduplicates onto an open handle and goes blind).
      const identities = new Map<
        string,
        { readonly identity: string; readonly token: symbol; readonly handle: DirectoryHandle }
      >()
      const directoriesByPath = new Map<string, Set<DirectoryHandle>>()
      let nextSeq = 0
      const targetId = (key: Target) => JSON.stringify(key)
      const pathKey = (target: string) => (process.platform === "win32" ? target.toLowerCase() : target)

      const addDirectoryHandle = (handle: DirectoryHandle) => {
        let active = directoriesByPath.get(handle.path)
        if (!active) {
          active = new Set()
          directoriesByPath.set(handle.path, active)
        }
        active.add(handle)
      }

      const removeDirectoryHandle = (handle: DirectoryHandle) => {
        const active = directoriesByPath.get(handle.path)
        if (!active) return
        active.delete(handle)
        if (active.size === 0) directoriesByPath.delete(handle.path)
      }

      const completeDirectoryHandle = (handle: DirectoryHandle) => {
        handle.closing = true
        removeDirectoryHandle(handle)
        Deferred.doneUnsafe(handle.closed, Exit.void)
      }

      const attachCleanup = (handle: DirectoryHandle, cleanup: Promise<void>): Promise<void> => {
        handle.closing = true
        if (!handle.closePromise) {
          const done = () => completeDirectoryHandle(handle)
          handle.closePromise = cleanup.then(done, done)
        }
        return handle.closePromise
      }

      const releaseDirectoryHandle = (handle: DirectoryHandle) => {
        handle.closing = true
        if (!handle.closePromise) completeDirectoryHandle(handle)
      }

      const startUnsubscribe = (subscription: Subscription, handle: DirectoryHandle): Promise<void> => {
        handle.closing = true
        if (!handle.closePromise) {
          let pending: Promise<void>
          try {
            pending = Promise.resolve(subscription.unsubscribe())
          } catch {
            pending = Promise.resolve()
          }
          return attachCleanup(handle, pending)
        }
        return handle.closePromise
      }

      const conflictsWith = (current: DirectoryHandle, other: DirectoryHandle) =>
        other.id === current.id ||
        (other.identity !== undefined && current.identity !== undefined && other.identity !== current.identity)

      const blocksHandle = (current: DirectoryHandle, other: DirectoryHandle) =>
        other !== current && (other.retired || other.closing || conflictsWith(current, other))

      const waitAndRegister = Effect.fnUntraced(function* (current: DirectoryHandle) {
        while (!current.retired) {
          const active = directoriesByPath.get(current.path)
          const blockers = active ? Array.from(active).filter((other) => blocksHandle(current, other)) : []
          if (blockers.length === 0) {
            addDirectoryHandle(current)
            return
          }
          for (const blocker of blockers) {
            if (current.retired) return
            if (!blocker.retired && !blocker.closing && conflictsWith(current, blocker)) {
              if (blocker.seq > current.seq) {
                current.retired = true
                return
              }
              yield* blocker.retire()
            }
            if (!current.retired) yield* Deferred.await(blocker.closed)
          }
        }
      })

      const invalidateIfOwned = (key: Target, id: string, token: symbol): Effect.Effect<void> =>
        Effect.suspend(() => {
          const owned = identities.get(id)
          if (owned?.token !== token) return Effect.void
          identities.delete(id)
          owned.handle.retired = true
          return RcMap.invalidate(watchers, key)
        })

      type WatchEntry = {
        readonly pubsub: PubSub.PubSub<Update>
        readonly stale: boolean
        readonly token: symbol
        readonly handle: DirectoryHandle | undefined
      }

      // Keys compare structurally (effect Equal), so equivalent watches share one entry.
      const watchers: RcMap.RcMap<Target, WatchEntry> = yield* RcMap.make({
        lookup: (key: Target) =>
          Effect.gen(function* () {
            const id = targetId(key)
            const token = Symbol()
            const identity = key.type === "directory" ? yield* directoryIdentity(key.target) : undefined
            const pubsub = yield* Effect.acquireRelease(PubSub.unbounded<Update>(), (pubsub) => PubSub.shutdown(pubsub))
            const makeEntry = (stale: boolean, handle: DirectoryHandle | undefined): WatchEntry => ({
              pubsub,
              stale,
              token,
              handle,
            })
            let stopLogged = false
            const logStopped = (): Effect.Effect<void> =>
              Effect.suspend(() => {
                if (stopLogged) return Effect.void
                stopLogged = true
                return Effect.logInfo("watcher stopped", { path: key.target, type: key.type })
              })
            const stopSubscription = (subscription: Subscription, target: DirectoryHandle): Effect.Effect<void> =>
              Effect.promise(() => startUnsubscribe(subscription, target)).pipe(
                Effect.andThen(logStopped()),
                Effect.andThen(Effect.uninterruptible(Effect.sync(() => completeDirectoryHandle(target)))),
                Effect.ensuring(PubSub.shutdown(pubsub)),
              )
            let dirHandle: DirectoryHandle | undefined
            if (key.type === "directory") {
              const current: DirectoryHandle = {
                id,
                path: pathKey(key.target),
                seq: ++nextSeq,
                identity,
                closed: Deferred.makeUnsafe<void>(),
                retired: false,
                closing: false,
                subscription: undefined,
                closePromise: undefined,
                retire: () =>
                  Effect.suspend(() => {
                    current.retired = true
                    return invalidateIfOwned(key, id, token).pipe(
                      Effect.andThen(
                        Effect.suspend(() => {
                          const sub = current.subscription
                          return sub ? stopSubscription(sub, current) : Effect.void
                        }),
                      ),
                      Effect.ensuring(PubSub.shutdown(pubsub)),
                    )
                  }),
              }
              dirHandle = current
              // Record identity before awaiting prior closes or native.subscribe so concurrent
              // callers observe a root replacement while acquisition is in flight.
              if (identity !== undefined) {
                identities.set(id, { identity, token, handle: current })
                yield* Effect.addFinalizer(() =>
                  Effect.sync(() => {
                    if (identities.get(id)?.token === token) identities.delete(id)
                  }),
                )
              }
              yield* Effect.addFinalizer(() => Effect.sync(() => releaseDirectoryHandle(current)))
              yield* waitAndRegister(current)
              if (current.retired) {
                releaseDirectoryHandle(current)
                yield* PubSub.shutdown(pubsub)
                return makeEntry(true, current)
              }
            }
            const activeHandle = dirHandle
            const subscription = yield* Effect.acquireRelease(
              native.subscribe(
                activeHandle
                  ? {
                      ...key,
                      publish: (update) => PubSub.publishUnsafe(pubsub, update),
                      onPendingCleanup: (cleanup) => attachCleanup(activeHandle, cleanup),
                    }
                  : {
                      ...key,
                      publish: (update) => PubSub.publishUnsafe(pubsub, update),
                    },
              ),
              (subscription) => {
                if (!subscription) {
                  if (activeHandle) releaseDirectoryHandle(activeHandle)
                  return Effect.void
                }
                return activeHandle
                  ? stopSubscription(subscription, activeHandle)
                  : Effect.promise(() => subscription.unsubscribe()).pipe(
                      Effect.ignoreCause,
                      Effect.andThen(logStopped()),
                    )
              },
              // Native subscription may stay pending up to SUBSCRIBE_TIMEOUT_MS;
              // scope shutdown must not wait behind an uninterruptible acquisition.
              { interruptible: true },
            )
            if (activeHandle) activeHandle.subscription = subscription
            if (!subscription) {
              if (identities.get(id)?.token === token) identities.delete(id)
              if (activeHandle) releaseDirectoryHandle(activeHandle)
              // Unsupported backend: end subscriber streams instead of hanging them.
              yield* PubSub.shutdown(pubsub)
              return makeEntry(false, activeHandle)
            }
            const after =
              key.type === "directory" && identity !== undefined ? yield* directoryIdentity(key.target) : undefined
            if (activeHandle && (activeHandle.retired || (identity !== undefined && after !== identity))) {
              // Root changed or this entry was superseded while native.subscribe was pending:
              // finish unsubscribing before returning so the retry never overlaps this handle.
              activeHandle.retired = true
              yield* stopSubscription(subscription, activeHandle)
              return makeEntry(true, activeHandle)
            }
            yield* Effect.logInfo("watcher started", {
              path: key.target,
              type: key.type,
              backend: subscription.backend,
              ignores: key.ignore.length,
            })
            return makeEntry(false, activeHandle)
          }),
      })

      const subscribe = Effect.fnUntraced(function* (input: WatchInput, onReady: Effect.Effect<void> = Effect.void) {
        const target = path.resolve(input.path)
        const ignore = [...new Set(input.type === "directory" ? (input.ignore ?? []) : [])].toSorted()
        const names = [...new Set(input.type === "entries" ? input.names : [])].toSorted()
        const key: Target =
          input.type === "entries"
            ? { type: "entries", target, ignore, names }
            : { type: input.type, target, ignore, names }
        const id = targetId(key)
        yield* Effect.logDebug("watcher subscribe", {
          path: target,
          type: input.type,
          ignores: ignore.length,
        })
        return Stream.unwrap(
          Effect.gen(function* () {
            const parentScope = yield* Scope.Scope
            for (let attempt = 0; attempt < 2; attempt++) {
              if (key.type === "directory") {
                const previous = identities.get(id)
                if (previous !== undefined) {
                  const current = yield* directoryIdentity(target)
                  if (current !== undefined && current !== previous.identity) {
                    yield* previous.handle.retire()
                  }
                }
              }
              const child = yield* Scope.fork(parentScope)
              const entry = yield* RcMap.get(watchers, key).pipe(Scope.provide(child))
              if (entry.stale || entry.handle?.retired) {
                yield* invalidateIfOwned(key, id, entry.token)
                yield* Scope.close(child, Exit.void)
                if (attempt === 0) continue
                return Stream.empty
              }
              const subscription = yield* PubSub.subscribe(entry.pubsub).pipe(Scope.provide(child))
              if (yield* PubSub.isShutdown(entry.pubsub)) {
                yield* Scope.close(child, Exit.void)
                if (entry.handle?.retired && attempt === 0) continue
                return Stream.empty
              }
              yield* onReady
              return Stream.fromSubscription(subscription)
            }
            return Stream.empty
          }),
        )
      })

      return Service.of({ subscribe })
    }),
  )

/** Real subscription lifecycle with in-memory, path-filtered event delivery. */
export const testLayer = Layer.effectContext(
  Effect.gen(function* () {
    const subscriptions: WatchInput[] = []
    const active = new Map<(update: Update) => void, (path: string) => boolean>()
    const native = Native.of({
      subscribe: (input) =>
        Effect.sync(() => {
          subscriptions.push(
            input.type === "file"
              ? { path: input.target, type: "file" }
              : input.type === "entries"
                ? { path: input.target, type: "entries", names: input.names }
                : input.ignore.length > 0
                  ? { path: input.target, type: "directory", ignore: input.ignore }
                  : { path: input.target, type: "directory" },
          )
          // Ignore entries resolve against the target like the parcel wrapper's
          // literal paths. Glob entries resolve to paths nothing lives under, so
          // they are inert here rather than compiled the way parcel compiles them.
          const ignored = input.ignore.map((entry) => path.resolve(input.target, entry))
          active.set(input.publish, (target) => {
            if (input.type === "file") return target === input.target
            if (input.type === "entries")
              return path.dirname(target) === input.target && input.names.includes(path.basename(target))
            return FSUtil.contains(input.target, target) && !ignored.some((entry) => FSUtil.contains(entry, target))
          })
          return {
            unsubscribe: () => {
              active.delete(input.publish)
              return Promise.resolve()
            },
          }
        }),
    })
    const context = yield* Layer.build(layer().pipe(Layer.provide(Layer.succeed(Native, native))))
    const test = Test.of({
      subscribe: Context.get(context, Service).subscribe,
      emit: (update) =>
        Effect.sync(() => {
          const target = path.resolve(update.path)
          active.forEach((matches, publish) => {
            if (matches(target)) publish(update)
          })
        }),
      subscriptions: () => Effect.sync(() => [...subscriptions]),
    })
    return Context.empty().pipe(Context.add(Service, test), Context.add(Test, test))
  }),
)

export const nativeLayer = Layer.effect(
  Native,
  Effect.gen(function* () {
    // Native callbacks log through the layer's context, and their fibers end with it.
    const runFork = yield* FiberSet.makeRuntime()
    // A directory whose watch failed for good; a later subscribe skips it instead
    // of re-entering the OS bridge, which otherwise repeats on every reconcile.
    const unsupported = new Map<string, string>()
    return Native.of({
      subscribe: (input) => {
        if (input.type === "file" || input.type === "entries") {
          const directory = input.type === "file" ? path.dirname(input.target) : input.target
          const names = new Set(input.type === "file" ? [path.basename(input.target)] : input.names)
          if (unsupported.has(directory)) return Effect.succeed(undefined)
          return Effect.try({
            try: () =>
              watch(directory, { recursive: false }, (_event, file) => {
                // Case-insensitive volumes (the macOS default) report the name on disk, which can differ in case
                // from the watched one. A false match on a case-sensitive volume only costs a spurious update.
                const matches =
                  file && names.has(file)
                    ? [file]
                    : [...names].filter((name) => !file || name.toLowerCase() === file.toLowerCase())
                for (const name of matches) {
                  input.publish({ path: path.join(directory, name), type: "update" })
                }
              }),
            catch: (error) => error,
          }).pipe(
            Effect.map((subscription): Subscription => {
              subscription.on("error", (error: unknown) =>
                runFork(Effect.logError("watcher callback failed", { path: directory, error })),
              )
              return { unsubscribe: () => Promise.resolve(subscription.close()), backend: "node" }
            }),
            // A missing directory (ENOENT) ends subscriber streams instead of crashing the watch.
            Effect.catch((error) => {
              if (isRecord(error) && error.code === "ENOENT") return Effect.undefined
              if (isRecord(error) && UNSUPPORTED_WATCH_CODES.has(String(error.code))) {
                return Effect.sync(() => unsupported.set(directory, String(error.code))).pipe(
                  Effect.andThen(Effect.logError("failed to watch directory", { path: directory, error })),
                  Effect.as(undefined),
                )
              }
              return Effect.logError("failed to watch directory", { path: directory, error }).pipe(
                Effect.as(undefined),
              )
            }),
          )
        }
        return subscribeDirectory(
          watcher(),
          getBackend(),
          input.target,
          input.ignore,
          input.publish,
          runFork,
          input.onPendingCleanup,
        )
      },
    })
  }),
)

const nativeNode = makeGlobalNode({ service: Native, layer: nativeLayer, deps: [] })

export function configured(options?: Options) {
  return makeGlobalNode({ service: Service, layer: layer(options), deps: [nativeNode] })
}

export const node = configured()

function subscribeDirectory(
  native: typeof ParcelWatcher | undefined,
  backend: ParcelWatcher.BackendType | undefined,
  directory: string,
  ignore: readonly string[],
  publish: (update: Update) => void,
  runFork: (effect: Effect.Effect<void>) => unknown,
  onPendingCleanup?: (cleanup: Promise<void>) => void,
): Effect.Effect<Subscription | undefined> {
  if (!native || !backend) {
    return Effect.logError("watcher backend not supported", { directory, platform: process.platform }).pipe(
      Effect.as(undefined),
    )
  }
  const callback: ParcelWatcher.SubscribeCallback = (error, updates) => {
    if (error) runFork(Effect.logError("watcher callback failed", { error }))
    for (const update of updates) publish(update)
  }
  return Effect.uninterruptibleMask((restore) =>
    Effect.suspend(() => {
      // Copy `ignore`: it aliases the RcMap key, whose structural hash is cached,
      // so the array handed to native code must never be the mutable original.
      const pending = native.subscribe(directory, callback, { ignore: [...ignore], backend })
      return restore(Effect.promise(() => pending)).pipe(
        Effect.map((subscription) => ({ unsubscribe: () => subscription.unsubscribe(), backend })),
        // Interruption (including the timeout below) abandons the pending native
        // subscription; close it once it resolves and hold the path barrier until cleanup settles.
        Effect.onInterrupt(() =>
          Effect.sync(() => {
            const cleanup: Promise<void> = pending.then((subscription) => subscription.unsubscribe()).catch(() => {})
            onPendingCleanup?.(cleanup)
          }),
        ),
      )
    }),
  ).pipe(
    Effect.timeout(SUBSCRIBE_TIMEOUT_MS),
    Effect.catchCause((cause) =>
      Effect.logError("failed to subscribe", {
        directory,
        cause: Cause.pretty(cause),
      }).pipe(Effect.as(undefined)),
    ),
  )
}
