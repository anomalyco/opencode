import { Effect } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

const model = openai().model("gpt-4.1-mini")

// #region native
const answer = ai.text({
  model,
  prompt: "Say ok.",
  native: {
    serviceTier: "default",
    prompt_cache_retention: "in_memory",
  },
})
// #endregion

// #region http
const overlaid = ai.text({
  model,
  prompt: "Say ok.",
  // Typed for the selected model, mapped to the provider's wire names.
  native: { serviceTier: "default", textVerbosity: "medium" },
  http: {
    headers: { "x-request-source": "examples" }, // merged over the provider's headers
    // The last word on the body, for a field nothing maps yet.
    body: { metadata: { example: "overlays" } },
  },
})
// #endregion

export const program = Effect.all({ mapped: Effect.succeed(model.api.nativeKeys), answer, overlaid })

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
