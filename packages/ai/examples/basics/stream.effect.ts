// #region docs
import { Effect, Stream } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
// #endregion
import { StreamEvent } from "@opencode/ai/effect"

// #region stream
const request = ai.request({ model: openai().model("gpt-4.1-mini"), prompt: "Count from 1 to 5.", temperature: 0 })

const streamed = ai.stream(request).pipe(
  Stream.filter((event) => event.type === "text-delta"),
  Stream.map((event) => event.text),
  Stream.mkString,
)
// #endregion

// #region collect
const collected = ai.stream(request).pipe(StreamEvent.collect)
// #endregion

export const program = Effect.gen(function* () {
  const text = yield* streamed
  const result = yield* collected
  return { text, collected: result.finish.reason }
})

export async function docsExample() {
  // #region docs
  const stream = ai
    .stream({
      model: openai().model("gpt-4.1-mini"),
      prompt: "Count from 1 to 5.",
    })
    .pipe(
      Stream.filter((event) => event.type === "text-delta"),
      Stream.map((event) => event.text),
      Stream.mkString,
    )

  const text = await Effect.runPromise(
    stream.pipe(Effect.provide(AI.layerFetch)),
  )
  console.log(text)
  // #endregion
}

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))