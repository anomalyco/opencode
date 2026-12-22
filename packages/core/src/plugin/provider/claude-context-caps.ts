import { define } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import { availableProviders } from "../../model/available.js"
import { SessionCompaction } from "../../session/compaction.js"
import type { PluginInternal } from "../internal.js"

// Claude models with a 1M window accept all of it, but every step resends the whole conversation and Anthropic bills
// every token of it, so a session left to grow to the usual 850k pays for about twice the context per step as one
// compacted near 367k. Anthropic's default for these models is to compact at 367k: a 400k working window, less 20k
// for the reply and a 13k buffer. Automatic compaction here keeps 15% of the window free, so a 432k window starts it
// at 367.2k, measured the same way (the last response's input, cache and output tokens plus newer messages).
const context = 432_000

export const ClaudeContextCapsPlugin = define({
  id: "opencode.provider.claude-context-caps",
  effect: Effect.fn(function* (ctx) {
    yield* ctx.model.transform((models) => {
      for (const item of (availableProviders.get(models.provider.list) ?? models.provider.list)())
        for (const model of item.models.values()) {
          if (!model.family?.startsWith("claude") || SessionCompaction.inputWindow(model.limit) <= context) continue
          // Mutate via get() instead of list() or update() so untouched models across active providers stay uncloned
          // and models removed by earlier transforms are not recreated as default stubs.
          const draft = models.get(item.provider.id, model.id)
          if (!draft) continue
          draft.limit = { ...draft.limit, context }
        }
    })
  }),
} satisfies PluginInternal.InternalPlugin)
