import { Effect, Schema, type Context, type Duration, type Layer, type Scope, type Stream } from "effect"
import type { Headers, HttpClientRequest } from "effect/http"
import type {
  AI,
  ai,
  Client,
  ClientOptions,
  AwaitOptions,
  ExecutableTool,
  LoopResponse,
  LoopStream,
  Media,
  RunOptions,
  ToolOptions,
  WebSocket,
} from "../src/index.js"
import { Provider, tool } from "../src/index.js"
import { ChatCompletions } from "../src/apis.js"
// @ts-expect-error `Provider` is not exported from `@opencode/ai/providers` (import from `@opencode/ai` or `@opencode/ai/effect`).
import type { Provider as MissingProvider } from "../src/providers.js"
import type { HttpMiddleware } from "../src/route/executor-service.js"
import type { AIError, Tool } from "../src/effect.js"

// Nothing the Promise entry's own API takes or returns names an Effect type: the client, its options and results,
// `tool` and the tools it builds, `Media`, `WebSocket` and what `Provider.make` takes besides `apis` use plain
// values, Promises and AsyncIterables. A failing check names the paths to what it found, seven levels deep. Shared
// with the Effect entry on purpose, so not walked: an Effect `Tool` (requests take tools from either entry),
// `AIError` (a yieldable error class), the schema values and branded IDs from `./public.js`, and the APIs a provider
// serves (`Api`).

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
  Assert<Leaks<AwaitOptions, "AwaitOptions">>,
  Assert<Leaks<LoopStream["collect"], "LoopStream.collect">>,
  Assert<Leaks<LoopResponse, "LoopResponse">>,
  Assert<Leaks<ExecutableTool<typeof Input, typeof Output>["execute"], "ExecutableTool.execute">>,
  Assert<Leaks<NonNullable<ToolOptions<typeof Input, typeof Output>["execute"]>, "ToolOptions.execute">>,
  Assert<Leaks<typeof weather.execute, "tool().execute">>,
  Assert<Leaks<Omit<Provider.Input<Provider.Apis>, "apis">, "Provider.Input">>,
]

const Input = Schema.Struct({ city: Schema.String })
const Output = Schema.Struct({ forecast: Schema.String })
// The Effect `Tool` isn't walked, so the built tool's `execute` is checked on its own.
const weather = tool({
  name: "weather",
  description: "Get weather.",
  input: Input,
  output: Output,
  execute: async ({ city }) => ({ forecast: city }),
})

// Promise `Provider.make` and `ChatCompletions.with` reject Effect `baseURL`.
void Provider.make({
  id: "local",
  // @ts-expect-error Promise `Provider.make` takes only a string `baseURL`.
  baseURL: Effect.succeed("https://example.test"),
  apis: { language: ChatCompletions },
})
// @ts-expect-error Promise-visible `with({ baseURL })` rejects an Effect.
void ChatCompletions.with({ baseURL: Effect.succeed("https://example.test") })
export type UnusedMissingProvider = MissingProvider
