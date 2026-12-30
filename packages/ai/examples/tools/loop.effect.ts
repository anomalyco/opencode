// #region docs
import { Effect, Schema } from "effect"
import { AI, ai, Message, StreamEvent, tool } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
// #endregion
import { Stream } from "effect"

// #region loop
const weather = tool({
  name: "weather",
  description: "Get the current temperature for a city.",
  input: Schema.Struct({ city: Schema.String }),
  output: Schema.Struct({ celsius: Schema.Number }),
  // An Effect; a failure goes back to the model as an error result.
  execute: ({ city }) => Effect.succeed({ celsius: city === "Paris" ? 18 : 25 }),
})

const events = ai
  .loop({
    model: openai().model("gpt-4.1-mini"),
    prompt: "Is it warmer in Paris or in Lisbon right now?",
    tools: [weather],
    until: ({ steps }) => steps.length >= 4,
  })
  .pipe(Stream.runDrain)
// #endregion

// #region loop-collect
const collected = ai
  .loop({ model: openai().model("gpt-4.1-mini"), prompt: "How warm is Paris?", tools: [weather] })
  .pipe(StreamEvent.collect)
// #endregion

export const program = Effect.gen(function* () {
  yield* events
  const result = yield* collected
  return Message.text(result.message)
})

export async function docsExample() {
  // #region docs
  const weather = tool({
    name: "weather",
    description: "Get the current temperature for a city.",
    input: Schema.Struct({ city: Schema.String }),
    execute: ({ city }) =>
      Effect.succeed({ celsius: city === "Paris" ? 18 : 25 }),
  })

  const program = ai
    .loop({
      model: openai().model("gpt-4.1-mini"),
      prompt: "How warm is Paris?",
      tools: [weather],
    })
    .pipe(
      StreamEvent.collect,
      Effect.map((result) => Message.text(result.message)),
    )

  const answer = await Effect.runPromise(
    program.pipe(Effect.provide(AI.layerFetch)),
  )
  console.log(answer)
  // #endregion
}

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))