import { define } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import { SessionCompaction } from "../../session/compaction.js"
import type { PluginInternal } from "../internal.js"

// Claude models with a 1M window accept all of it, but every step resends the whole conversation and Anthropic bills
// every token of it, so a session left to grow to the usual 850k pays for about twice the context per step as one
// compacted near 367k. Anthropic's default for these models is to compact at 367k: a 400k working window, less 20k
// for the reply and a 13k buffer. Automatic compaction here keeps 15% of the input window free, so a 432k input cap
// starts it at 367.2k, measured the same way (the last response's input, cache and output tokens plus newer messages).
// Keep `context` at `input + output` (bounded by the catalog context) so `outputLimit` preserves the model's full reply
// and summary room instead of subtracting the prompt from 432k.
const input = 432_000

export const ClaudeContextCapsPlugin = define({
  id: "opencode.provider.claude-context-caps",
  effect: Effect.fn(function* (ctx) {
    yield* ctx.model.transform((models) => {
      for (const item of models.provider.list())
        for (const model of item.models.values()) {
          if (!model.family?.startsWith("claude") || SessionCompaction.inputWindow(model.limit) <= input) continue
          // Mutate via get() instead of list() or update() so untouched models across active providers stay uncloned
          // and models removed by earlier transforms are not recreated as default stubs.
          const draft = models.get(item.provider.id, model.id)
          if (!draft) continue
          const context = Math.min(draft.limit.context || Infinity, input + draft.limit.output)
          draft.limit = { ...draft.limit, input, context }
        }
    })
  }),
} satisfies PluginInternal.InternalPlugin)
