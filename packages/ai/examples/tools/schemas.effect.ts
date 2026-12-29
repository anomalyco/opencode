import { toStandardJsonSchema } from "@valibot/to-json-schema"
import * as v from "valibot"
import { Effect } from "effect"
import { z } from "zod"
import { AI, ai, StreamEvent, tool } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region schemas
const convert = tool({
  name: "convert",
  description: "Convert an amount between currencies.",
  input: z.object({ amount: z.number(), from: z.string(), to: z.string() }),
  execute: ({ amount }) => Effect.succeed(amount * 0.9),
})
const rate = tool({
  name: "rate",
  description: "Get an exchange rate.",
  input: toStandardJsonSchema(v.object({ from: v.string(), to: v.string() })),
  execute: () => Effect.succeed(0.9),
})
const holidays = tool({
  name: "holidays",
  description: "List public holidays for a country.",
  input: { type: "object", properties: { country: { type: "string" } }, required: ["country"] },
  execute: () => Effect.succeed(["2026-12-25"]),
})

export const program = ai
  .loop({
    model: openai().model("gpt-4.1-mini"),
    prompt: "Convert 100 USD to EUR.",
    tools: [convert, rate, holidays],
  })
  .pipe(
    StreamEvent.collect,
    Effect.map((result) => result.finish),
  )
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
