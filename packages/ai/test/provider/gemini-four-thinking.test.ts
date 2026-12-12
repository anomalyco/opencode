import { expect } from "bun:test"
import { Effect } from "effect"
import { ai } from "../../src/effect.js"
import { google, googleVertex } from "../../src/providers.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"

const neon = googleVertex({
  accessToken: "fixture-token",
  location: "global",
  project: "fixture-project",
}).model("gemini-4-neon")
const hydrogen = google({ apiKey: "fixture-key" }).model("gemini-4-hydrogen")

const cases = [
  {
    name: "recognizes Gemini 4 at a model path boundary",
    model: google({ apiKey: "fixture-key" }).model("models/gemini-4-pro"),
    thinkingConfig: { thinkingBudget: 0 },
    expected: { thinkingLevel: "LOW", includeThoughts: true },
  },
  {
    name: "uses levels without budgets for later Gemini generations",
    model: google({ apiKey: "fixture-key" }).model("gemini-5-test"),
    thinkingConfig: { thinkingBudget: 1024, thinkingLevel: "MINIMAL" },
    expected: { thinkingLevel: "LOW", includeThoughts: true },
  },
  {
    name: "retains numeric budgets for earlier Gemini generations",
    model: google({ apiKey: "fixture-key" }).model("gemini-2.5-flash"),
    thinkingConfig: { thinkingBudget: 1024 },
    expected: { thinkingBudget: 1024, includeThoughts: true },
  },
  {
    name: "drops the dynamic budget from a Vertex Neon request",
    model: neon,
    thinkingConfig: { thinkingBudget: -1 },
    expected: { includeThoughts: true },
  },
  {
    name: "uses the lowest supported level for a disabled Vertex Neon budget",
    model: neon,
    thinkingConfig: { thinkingBudget: 0, includeThoughts: false },
    expected: { thinkingLevel: "LOW", includeThoughts: false },
  },
  {
    name: "preserves explicit xhigh and drops a stale budget on Vertex Neon",
    model: neon,
    thinkingConfig: { thinkingBudget: 1024, thinkingLevel: "xhigh" },
    expected: { thinkingLevel: "xhigh", includeThoughts: true },
  },
  {
    name: "lowers minimal to LOW on the Gemini API for Hydrogen",
    model: hydrogen,
    thinkingConfig: { thinkingLevel: "minimal" },
    expected: { thinkingLevel: "LOW", includeThoughts: true },
  },
]

for (const { name, model, thinkingConfig, expected } of cases) {
  it.effect(name, () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(ai.request({ model, prompt: "Say hello.", native: { thinkingConfig } }))
      expect(prepared.body.generationConfig?.thinkingConfig).toEqual(expected)
    }),
  )
}
