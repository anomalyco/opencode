// #region decisions
import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
// #endregion

// #region decisions
export const program = ai.decision
  .generate({
    model: openai().decision("gpt-6-luna"),
    input: [{ type: "text", text: "I was charged twice. Please refund the duplicate payment." }],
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
  .pipe(Effect.map((response) => response.answers))
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
