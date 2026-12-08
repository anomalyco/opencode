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
      for (const model of models.list()) {
        if (!model.family?.startsWith("claude")) continue
        models.update(model.providerID, model.id, (draft) => {
          if (Math.min(draft.limit.input || draft.limit.context, draft.limit.context) <= input) return
          draft.limit = { ...draft.limit, input, context: Math.min(draft.limit.context, input + draft.limit.output) }
        })
      }
    })
  }),
} satisfies PluginInternal.InternalPlugin)
