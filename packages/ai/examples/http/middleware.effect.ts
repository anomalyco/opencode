import { Effect, Layer } from "effect"
import { HttpClientRequest } from "effect/http"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region client
// Client-wide middleware is a layer over the one that sends: `AI.layerFetch` by default.
export const layer = <E, R>(base: Layer.Layer<AI.Services, E, R>) =>
  AI.layerMiddleware((request, next) => next(HttpClientRequest.setHeader(request, "x-team", "search")), base)
// #endregion

const model = openai().model("gpt-4.1-mini")

// #region per-call
// `AI.withMiddleware` hooks every request one Effect or Stream makes.
export const program = Effect.gen(function* () {
  const statuses: Array<number> = []
  const answer = yield* ai
    .text({ model, prompt: "Say ok." })
    .pipe(
      AI.withMiddleware((request, next) =>
        next(request).pipe(Effect.tap((response) => Effect.sync(() => statuses.push(response.status)))),
      ),
    )
  return { answer, statuses }
})
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(layer(AI.layerFetch)))))
