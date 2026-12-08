import { define } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import type { PluginInternal } from "../internal.js"

// Claude models with a 1M window accept all of it, but every step resends the whole conversation, so a session that
// runs to the usual 850k ceiling pays for twice the context per step as one compacted near 367k. Compaction keeps 15%
// of the input free, so a 432k input starts it at about 367k, with the same headroom for a large step and the reply.
const input = 432_000

export const ClaudeContextCapsPlugin = define({
  id: "opencode.provider.claude-context-caps",
  effect: Effect.fn(function* (ctx) {
    yield* ctx.model.transform((models) => {
      for (const item of models.provider.list())
        for (const model of item.models.values()) {
          if (!model.family?.startsWith("claude")) continue
          if (Math.min(model.limit.input || model.limit.context, model.limit.context) <= input) continue
          models.update(item.provider.id, model.id, (draft) => {
            draft.limit = { ...draft.limit, input, context: Math.min(draft.limit.context, input + draft.limit.output) }
          })
        }
    })
  }),
} satisfies PluginInternal.InternalPlugin)
