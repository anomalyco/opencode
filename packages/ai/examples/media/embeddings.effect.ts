// #region docs
import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
// #endregion

// #region embeddings
export const program = ai
  .embed({
    model: openai().embedding("text-embedding-3-small"),
    values: ["I was charged twice.", "How do I reset my password?"],
    dimensions: 256,
    inputType: "document",
  })
  .pipe(
    Effect.map((response) => ({
      dimensions: response.embeddings.map((vector) => vector.length),
      tokens: response.usage?.inputTokens,
    })),
  )
// #endregion

export async function docsExample() {
  // #region docs
  const program = ai.embed({
    model: openai().embedding("text-embedding-3-small"),
    values: ["I was charged twice.", "Reset my password"],
    dimensions: 256,
  })

  const { embeddings } = await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch)))
  console.log(embeddings.map((v) => v.length))
  // #endregion
}

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
