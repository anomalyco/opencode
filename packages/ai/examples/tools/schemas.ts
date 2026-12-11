import { toStandardJsonSchema } from "@valibot/to-json-schema"
import * as v from "valibot"
import { z } from "zod"
import { AI, tool } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region schemas
  // Zod 4.2+ implements Standard JSON Schema as is.
  const convert = tool({
    name: "convert",
    description: "Convert an amount between currencies.",
    input: z.object({ amount: z.number(), from: z.string(), to: z.string() }),
    execute: async ({ amount }) => amount * 0.9,
  })
  // Valibot needs `toStandardJsonSchema`.
  const rate = tool({
    name: "rate",
    description: "Get an exchange rate.",
    input: toStandardJsonSchema(v.object({ from: v.string(), to: v.string() })),
    execute: async () => 0.9,
  })
  // A raw JSON Schema, such as an MCP tool's: arguments arrive as `unknown`.
  const holidays = tool({
    name: "holidays",
    description: "List public holidays for a country.",
    input: { type: "object", properties: { country: { type: "string" } }, required: ["country"] },
    execute: async () => ["2026-12-25"],
  })

  const answer = await ai.collect(
    ai.loop({
      model: openai().model("gpt-4.1-mini"),
      prompt: "Convert 100 USD to EUR.",
      tools: [convert, rate, holidays],
    }),
  )
  // #endregion
  await ai.dispose()
  return answer.finish
}

if (import.meta.main) console.log(await main())
