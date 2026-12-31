import type { Form } from "@opencode/schema/form"
import type { SessionError } from "@opencode/schema/session-error"
import { Effect } from "effect"
import { isReadonlyArrayNonEmpty } from "effect/Array"
import { ToolOutput } from "../../tool-output.js"
import { QuestionTool } from "../../tool/plugin/question.js"

export const questionResult = Effect.fnUntraced(function* (
  form: Form.Info,
  state: Form.State | undefined,
  output: ToolOutput.Interface,
) {
  if (state?.status === "answered") {
    const prompts = form.fields.map((field) => ({ question: field.description ?? field.key }))
    const answer = QuestionTool.answered(prompts, state.answer)
    const raw = { content: [{ type: "text", text: answer.content }], metadata: answer.metadata } as const
    const text = yield* output.truncate(raw)
    if (!isReadonlyArrayNonEmpty(text.content)) return yield* Effect.die(new Error("Empty question result"))
    return { result: { content: text.content, metadata: text.metadata } }
  }
  if (state?.status === "cancelled" && state.message !== undefined) {
    const message = yield* ToolOutput.truncateText(output, state.message)
    return { error: { type: "tool.execution", message } }
  }
  return { error: { type: "aborted", message: new QuestionTool.CancelledError().message } satisfies SessionError.Error }
})
