// #region docs
import { ai } from "@opencode/ai"
// #endregion docs
// #region embeddings
// `ai` is the default client from "@opencode/ai", or one from `AI.make()`.
// #region docs
import { openai } from "@opencode/ai/providers"
// #endregion docs
// #endregion embeddings
import { AI } from "@opencode/ai"

export async function main(fetch?: typeof globalThis.fetch) {
  const client = fetch ? AI.make({ fetch }) : ai
  {
    const ai = client
    // #region embeddings
    const response = await ai.embedding.generate({
      model: openai().embedding("text-embedding-3-small"),
      values: ["I was charged twice.", "How do I reset my password?"],
      dimensions: 256,
      inputType: "document", // ignored by hosts without such a field, like OpenAI
    })
    const [charge, password] = response.embeddings // one vector per value, in order
    // #endregion
    return { dimensions: [charge.length, password.length], tokens: response.usage?.inputTokens }
  }
}

export async function docsExample() {
  // #region docs
  const { embeddings } = await ai.embedding.generate({
    model: openai().embedding("text-embedding-3-small"),
    values: ["I was charged twice.", "Reset my password"],
    dimensions: 256,
  })
  console.log(embeddings.map((v) => v.length))
  // #endregion
}

if (import.meta.main) console.log(await main())