import { AI } from "@opencode/ai/effect"
// #region decisions
import { NodeFileSystem } from "@effect/platform-node"
import { Effect } from "effect"
import { fileURLToPath } from "node:url"
import { ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

const program = Effect.gen(function* () {
  const photo = yield* ai.file(fileURLToPath(new URL("../assets/photo.jpg", import.meta.url)))
  return yield* ai.decision.generate({
    model: openai().decision("gpt-6-luna"),
    input: [
      { type: "text", text: "I was charged twice for this order. Please refund the duplicate payment." },
      { type: "media", media: photo },
    ],
    questions: [
      { name: "refund", type: "predicate", instructions: "Is the customer asking for a refund?" },
      {
        name: "department",
        type: "choice",
        instructions: "Which team should handle this?",
        choices: [{ value: "billing", description: "Payments and refunds" }, { value: "technical" }],
      },
      {
        name: "urgency",
        type: "score",
        instructions: "How urgent is this?",
        levels: [{ label: "Can wait" }, { label: "Needs prompt attention" }, { label: "Blocking revenue" }],
      },
    ],
  })
}).pipe(Effect.provide(NodeFileSystem.layer))
// #endregion

export { program }

if (import.meta.main) {
  const response = await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch)))
  const [refund, department, urgency] = response.answers
  console.log(refund, department, urgency)
}
