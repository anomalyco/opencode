export * as Watcher from "./watcher.js"

// @ts-ignore
import { createWrapper } from "@parcel/watcher/wrapper.js"
import type ParcelWatcher from "@parcel/watcher"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { isRecord } from "@opencode/util/record"
import { Cause, Context, Effect, Exit, FiberSet, Layer, PubSub, RcMap, Scope, Stream } from "effect"
import { lazy } from "../util/lazy.js"
import { realpathSync, statSync, watch } from "node:fs"
import path from "path"
import loadBinding from "./watcher-binding.js"

const SUBSCRIBE_TIMEOUT_MS = 10_000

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
    input: Target & { readonly publish: (update: Update) => void },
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

      // Tracks the initial directory identity for pending and active RcMap entries using only public
      // RcMap APIs, so re-subscribing after a root folder is replaced invalidates a stale entry.
      const identities = new Map<string, { readonly identity: string; readonly token: symbol }>()
      const targetId = (key: Target) => JSON.stringify(key)
      const invalidateIfOwned = (key: Target, id: string, token: symbol) =>
        identities.get(id)?.token === token
          ? RcMap.invalidate(watchers, key).pipe(
              Effect.tap(() =>
                Effect.sync(() => {
                  if (identities.get(id)?.token === token) identities.delete(id)
                }),
              ),
            )
          : Effect.void

      // Keys compare structurally (effect Equal), so equivalent watches share one entry.
      const watchers = yield* RcMap.make({
        lookup: (key: Target) =>
          Effect.gen(function* () {
            const id = targetId(key)
            const token = Symbol()
            const identity = key.type === "directory" ? yield* directoryIdentity(key.target) : undefined
            // Record identity before awaiting native.subscribe so concurrent callers also observe
            // a root replacement while acquisition is in flight; always clean up on scope exit.
            if (identity !== undefined) {
              identities.set(id, { identity, token })
              yield* Effect.addFinalizer(() =>
                Effect.sync(() => {
                  if (identities.get(id)?.token === token) identities.delete(id)
                }),
              )
            }
            const pubsub = yield* Effect.acquireRelease(PubSub.unbounded<Update>(), (pubsub) => PubSub.shutdown(pubsub))
            const subscription = yield* Effect.acquireRelease(
              native.subscribe({
                ...key,
                publish: (update) => PubSub.publishUnsafe(pubsub, update),
              }),
              (subscription) =>
                subscription
                  ? Effect.promise(() => subscription.unsubscribe()).pipe(
                      Effect.ignoreCause,
                      Effect.andThen(Effect.logInfo("watcher stopped", { path: key.target, type: key.type })),
                    )
                  : Effect.void,
              // Native subscription may stay pending up to SUBSCRIBE_TIMEOUT_MS;
              // scope shutdown must not wait behind an uninterruptible acquisition.
              { interruptible: true },
            )
            if (!subscription) {
              if (identities.get(id)?.token === token) identities.delete(id)
              // Unsupported backend: end subscriber streams instead of hanging them.
              yield* PubSub.shutdown(pubsub)
              return { pubsub, stale: false, token }
            }
            const after =
              key.type === "directory" && identity !== undefined ? yield* directoryIdentity(key.target) : undefined
            if (key.type === "directory" && identity !== undefined && after !== identity) {
              // Root changed while native.subscribe was pending: mark stale so the caller closes
              // this subscription, invalidates the RcMap entry, and re-acquires once.
              yield* PubSub.shutdown(pubsub)
              return { pubsub, stale: true, token }
            }
            yield* Effect.logInfo("watcher started", {
              path: key.target,
              type: key.type,
              backend: subscription.backend,
              ignores: key.ignore.length,
            })
            return { pubsub, stale: false, token }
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
                    yield* invalidateIfOwned(key, id, previous.token)
                  }
                }
              }
              const child = yield* Scope.fork(parentScope)
              const entry = yield* RcMap.get(watchers, key).pipe(Scope.provide(child))
              if (entry.stale) {
                yield* invalidateIfOwned(key, id, entry.token)
                yield* Scope.close(child, Exit.void)
                if (attempt === 0) continue
                return Stream.empty
              }
              const subscription = yield* PubSub.subscribe(entry.pubsub).pipe(Scope.provide(child))
              if (yield* PubSub.isShutdown(entry.pubsub)) {
                yield* Scope.close(child, Exit.void)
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
    return Native.of({
      subscribe: (input) => {
        if (input.type === "file" || input.type === "entries") {
          const directory = input.type === "file" ? path.dirname(input.target) : input.target
          const names = new Set(input.type === "file" ? [path.basename(input.target)] : input.names)
          return Effect.try({
            try: () =>
              watch(directory, { recursive: false }, (_event, file) => {
                if (file && !names.has(file)) return
                for (const name of file ? [file] : names) {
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
            Effect.catch((error) =>
              isRecord(error) && error.code === "ENOENT"
                ? Effect.undefined
                : Effect.logError("failed to watch directory", { path: directory, error }).pipe(Effect.as(undefined)),
            ),
          )
        }
        return subscribeDirectory(watcher(), getBackend(), input.target, input.ignore, input.publish, runFork)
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
  // Copy `ignore`: it aliases the RcMap key, whose structural hash is cached,
  // so the array handed to native code must never be the mutable original.
  const pending = native.subscribe(directory, callback, { ignore: [...ignore], backend })
  return Effect.promise(() => pending).pipe(
    Effect.map((subscription) => ({ unsubscribe: () => subscription.unsubscribe(), backend })),
    // Interruption (including the timeout below) abandons the pending native
    // subscription, so close it once it eventually resolves.
    Effect.onInterrupt(() =>
      Effect.sync(() => {
        pending.then((subscription) => subscription.unsubscribe()).catch(() => {})
      }),
    ),
    Effect.timeout(SUBSCRIBE_TIMEOUT_MS),
    Effect.catchCause((cause) =>
      Effect.logError("failed to subscribe", {
        directory,
        cause: Cause.pretty(cause),
      }).pipe(Effect.as(undefined)),
    ),
  )
}
