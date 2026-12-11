import { Schema } from "effect"
import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  const model = openai().model("gpt-4.1-mini")
  // #region object
  // An Effect Schema, or a Standard Schema such as Zod, Valibot or ArkType.
  const City = Schema.Struct({ city: Schema.String, country: Schema.String })

  // Just the decoded value.
  const city = await ai.object({ model, prompt: "Pick a European capital.", schema: City })

  // The value with the message, usage and finish.
  const response = await ai.generate({ model, prompt: "Pick an Asian capital.", schema: City })
  response.object.city
  // #endregion
  await ai.dispose()
  return { city, other: response.object }
}

if (import.meta.main) console.log(await main())
