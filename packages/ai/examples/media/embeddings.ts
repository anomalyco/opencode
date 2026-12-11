import { AI } from "@opencode/ai"
// #region embeddings
// `ai` is the default client from "@opencode/ai", or one from `AI.make()`.
import { openai } from "@opencode/ai/providers"
// #endregion

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region embeddings
  const response = await ai.embedding.generate({
    model: openai().embedding("text-embedding-3-small"),
    values: ["I was charged twice.", "How do I reset my password?"],
    dimensions: 256,
    inputType: "document", // ignored by hosts without such a field, like OpenAI
  })
  const [charge, password] = response.embeddings // one vector per value, in order
  // #endregion
  await ai.dispose()
  return { dimensions: [charge.length, password.length], tokens: response.usage?.inputTokens }
}

if (import.meta.main) console.log(await main())
