import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region embeddings
export const program = ai.embedding
  .generate({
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

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
