import { fileURLToPath } from "node:url"
import { AI } from "@opencode/ai"
// #region docs
import { ai } from "@opencode/ai"
// #region decisions
import { openai } from "@opencode/ai/providers"
// #endregion decisions
// #endregion docs

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region decisions
  const photo = await ai.file(fileURLToPath(new URL("../assets/photo.jpg", import.meta.url)))
  const response = await ai.decision.generate({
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
  // Answers come back in question order, typed by each question.
  const [refund, department, urgency] = response.answers
  // #endregion
  return { refund, department, urgency }
}

export async function docsExample() {
  // #region docs
  const { answers } = await ai.decision.generate({
    model: openai().decision("gpt-6-luna"),
    input: [{ type: "text", text: "I was charged twice." }],
    questions: [
      {
        name: "refund",
        type: "predicate",
        instructions: "Is the customer asking for a refund?",
      },
    ],
  })
  console.log(answers[0])
  // #endregion
}

if (import.meta.main) console.log(await main())
