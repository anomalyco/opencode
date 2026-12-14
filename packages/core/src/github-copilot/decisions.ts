export * as CopilotDecisions from "./decisions.js"

import type { DecisionRequest } from "@opencode/schema/generate"
import type { Schema } from "effect"

/** Limits advertised by Copilot SDK models.list for decisions.ask. */
export function prepare(
  request: DecisionRequest,
): Pick<DecisionRequest, "questions"> | { field: string; message: string } {
  if (request.questions.length > 32) return { field: "questions", message: "Copilot accepts at most 32 questions." }
  if (request.input.some((part) => part.type === "file"))
    return { field: "input", message: "Copilot decisions accept only text and JSON." }
  if (request.input.some((part) => part.type === "json" && tooDeep(part.value, 32)))
    return { field: "input", message: "Copilot accepts JSON nested at most 32 levels deep." }
  for (const question of request.questions) {
    if (question.type === "predicate") continue
    const count = question.type === "choice" ? question.choices.length : question.levels.length
    if (count < 2 || count > 10)
      return { field: "questions", message: `Copilot requires 2–10 choices or levels for "${question.name}".` }
  }
  const questions = request.questions.map((question) => {
    if (question.type !== "choice") return question
    // System One rejects empty criteria even when the value is self-describing.
    return {
      ...question,
      choices: question.choices.map((choice) => ({
        ...choice,
        description: choice.description?.trim() ? choice.description : String(choice.value),
      })),
    }
  })
  if (
    new TextEncoder().encode(JSON.stringify({ model: request.model.id, input: request.input, questions })).length >
    262144
  )
    return { field: "input", message: "Copilot decision requests cannot exceed 256 KiB." }
  return { questions }
}

function tooDeep(value: Schema.Json, remaining: number): boolean {
  if (value === null || typeof value !== "object") return false
  return remaining === 0 || Object.values(value).some((item) => tooDeep(item, remaining - 1))
}
