import { define } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import { SessionCompaction } from "../../session/compaction.js"
import type { PluginInternal } from "../internal.js"

// Use the same default across sign-ins and providers, including subscriptions with no price metadata.
// Above 272k input tokens, OpenAI's long-context rates apply to the entire request.
const input = 272_000
const gpt = /(^|[/.])gpt-/

export const OpenAIContextCapsPlugin = define({
  id: "opencode.provider.openai-context-caps",
  effect: Effect.fn(function* (ctx) {
    yield* ctx.model.transform((models) => {
      for (const item of models.provider.list()) {
        for (const model of item.models.values()) {
          if (!/^gpt(?:-|$)/.test(model.family ?? "") && !gpt.test(model.id) && !gpt.test(model.modelID ?? "")) continue
          if (SessionCompaction.inputWindow(model.limit) <= input) continue
          models.update(item.provider.id, model.id, (draft) => {
            const context = Math.min(draft.limit.context || Infinity, input + draft.limit.output)
            draft.limit = { ...draft.limit, input, context }
          })
        }
      }
    })
  }),
} satisfies PluginInternal.InternalPlugin)
