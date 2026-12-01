import { define } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import { Provider } from "../../provider.js"
import type { PluginInternal } from "../internal.js"
import { OpenAISelection } from "./openai-selection.js"

// The backend accepts each model's full input window, but larger requests use more of the ChatGPT plan. OpenAI's
// default windows for ChatGPT plans are 272k, and 500k from gpt-6.1 on; later models are assumed to keep 500k. Astra
// models stay at 272k in every version.
const legacyInput = 272_000
const currentInput = 500_000

export const OpenAIContextCapsPlugin = define({
  id: "opencode.provider.openai-context-caps",
  effect: Effect.fn(function* (ctx) {
    const selection = yield* OpenAISelection.Service
    yield* selection.refresh
    yield* ctx.model.transform((models) => {
      if (!selection.current()?.capped) return
      for (const model of models.list(Provider.ID.openai)) {
        models.update(model.providerID, model.id, (draft) => {
          const input = cap(draft.modelID ?? draft.id)
          if ((draft.limit.input || draft.limit.context) <= input) return
          draft.limit = { ...draft.limit, input, context: input + draft.limit.output }
        })
      }
    })
  }),
} satisfies PluginInternal.InternalPlugin)

function cap(apiID: string) {
  const match = apiID.match(/^gpt-(\d+)(?:\.(\d+))?/)
  if (!match) return currentInput
  if (apiID.includes("-astra")) return legacyInput
  const major = Number(match[1])
  const minor = Number(match[2] ?? 0)
  return major > 6 || (major === 6 && minor >= 1) ? currentInput : legacyInput
}
