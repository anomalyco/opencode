import type { Context, Duration, Effect, Layer, Scope, Stream } from "effect"
import type { Headers, HttpClientRequest } from "effect/http"
import type {
  AI,
  ai,
  AssetRunOptions,
  Client,
  ClientOptions,
  GenerationAwaitOptions,
  Media,
  RunOptions,
  tool,
  WebSocket,
} from "../src/index.js"
import type { HttpMiddleware } from "../src/route/executor-service.js"
import type { AIError, Tool } from "../src/effect.js"

// Nothing the Promise entry's own API takes or returns names an Effect type: the client, its options and results,
// `tool`, `Media` and `WebSocket` use plain values, Promises and AsyncIterables. A failing check names the paths
// to what it found, seven levels deep. Shared with the Effect entry on purpose, so not walked: `Tool` (its built
// `execute` is the Effect function the runtime calls), `AIError` (a yieldable error class), the schema values and
// branded IDs from `./public.js`, and provider authoring (`Api`, `Provider`).

type Assert<T extends Record<string, true>> = T

type Effectful =
  | Effect.Effect<unknown, unknown, unknown>
  | Stream.Stream<unknown, unknown, unknown>
  | Layer.Layer<never, unknown, unknown>
  | Duration.Duration
  | Context.Context<never>
  | Scope.Scope
  | HttpMiddleware
  | HttpClientRequest.HttpClientRequest
  | Headers.Headers
type Shared = Tool | AIError

type Find<T, Path extends string, Depth extends ReadonlyArray<unknown>> = Depth["length"] extends 7
  ? never
  : 0 extends 1 & T
    ? never
    : T extends Shared
      ? never
      : T extends Effectful
        ? Path
        : T extends (...args: infer P) => infer R
          ? Find<R, `${Path}()`, [...Depth, 0]> | Each<P, Path, Depth>
          : T extends new (...args: infer P) => infer R
            ? Find<R, `new ${Path}()`, [...Depth, 0]> | Each<P, Path, Depth>
            : T extends PromiseLike<infer V>
              ? Find<V, `${Path}>`, [...Depth, 0]>
              : T extends AsyncIterable<infer V>
                ? Find<V, `${Path}[]`, [...Depth, 0]>
                : T extends ReadonlyArray<infer V>
                  ? Find<V, `${Path}[]`, [...Depth, 0]>
                  : T extends object
                    ? {
                        [K in keyof T]-?: Find<T[K], `${Path}.${K extends string ? K : "[symbol]"}`, [...Depth, 0]>
                      }[keyof T]
                    : never
type Each<P, Path extends string, Depth extends ReadonlyArray<unknown>> =
  P extends ReadonlyArray<unknown>
    ? { [I in keyof P & `${number}`]-?: Find<P[I], `${Path}(${I})`, [...Depth, 0]> }[keyof P & `${number}`]
    : never

type Leaks<T, Name extends string> = {
  readonly [K in Name]: [Find<T, Name, []>] extends [never] ? true : Find<T, Name, []>
}

export type Checks = [
  Assert<Leaks<Client, "Client">>,
  Assert<Leaks<typeof ai, "ai">>,
  Assert<Leaks<typeof AI, "AI">>,
  Assert<Leaks<typeof tool, "tool">>,
  Assert<Leaks<typeof Media, "Media">>,
  Assert<Leaks<typeof WebSocket, "WebSocket">>,
  Assert<Leaks<ClientOptions, "ClientOptions">>,
  Assert<Leaks<RunOptions, "RunOptions">>,
  Assert<Leaks<AssetRunOptions, "AssetRunOptions">>,
  Assert<Leaks<GenerationAwaitOptions, "GenerationAwaitOptions">>,
]
