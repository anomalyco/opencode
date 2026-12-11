import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region decisions
  const response = await ai.decision.generate({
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
  // Answers come back in question order, typed by each question.
  const [refund, department, urgency] = response.answers
  // #endregion
  await ai.dispose()
  return { refund, department, urgency }
}

if (import.meta.main) console.log(await main())
