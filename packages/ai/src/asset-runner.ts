import type { Effect, Stream } from "effect"
import type { Asset } from "./media.js"
import type { Service } from "./route/executor-service.js"
import { AIError, InvalidRequestError } from "./schema/errors.js"

// `await` and `for await` on an asset's reads, for the Promise API. The Promise client binds itself to every asset it
// returns, and the first client made (the Promise entry's default `ai`) reads the rest. Under `@opencode/ai/effect`
// alone there is no client, and awaiting a read fails: yield it instead.

export interface AssetRunner {
  readonly run: <A>(effect: Effect.Effect<A, AIError, Service>) => Promise<A>
  readonly iterate: <A>(stream: Stream.Stream<A, AIError, Service>) => AsyncIterable<A>
}

const runners = new WeakMap<Asset, AssetRunner>()
let fallback: AssetRunner | undefined

export const bind = (asset: Asset, runner: AssetRunner) => {
  runners.set(asset, runner)
}

/** Read unbound assets with `runner` unless an earlier client already does. */
export const register = (runner: AssetRunner) => {
  fallback ??= runner
}

export const awaitable = <A>(asset: Asset, effect: Effect.Effect<A, AIError, Service>): Asset.Read<A> => {
  let started: Promise<A> | undefined
  const promise = () => (started ??= runnerOf(asset)?.run(effect) ?? Promise.reject(unbound()))
  return Object.assign(effect, {
    then: <R1 = A, R2 = never>(
      onfulfilled?: ((value: A) => R1 | PromiseLike<R1>) | null,
      onrejected?: ((reason: unknown) => R2 | PromiseLike<R2>) | null,
    ) => promise().then(onfulfilled, onrejected),
    catch: <R = never>(onrejected?: ((reason: unknown) => R | PromiseLike<R>) | null) => promise().catch(onrejected),
    finally: (onfinally?: (() => void) | null) => promise().finally(onfinally),
  })
}

export const iterable = (asset: Asset, stream: Stream.Stream<Uint8Array, AIError, Service>): Asset.ReadStream =>
  Object.assign(stream, {
    [Symbol.asyncIterator]: (): AsyncIterator<Uint8Array> => {
      const runner = runnerOf(asset)
      if (runner) return runner.iterate(stream)[Symbol.asyncIterator]()
      return { next: () => Promise.reject(unbound()) }
    },
  })

const runnerOf = (asset: Asset) => runners.get(asset) ?? fallback

const unbound = () =>
  new AIError({
    reason: new InvalidRequestError({
      message: "Asset reads from @opencode/ai/effect are Effects: yield them, or read the asset with the Promise `ai`",
    }),
  })
