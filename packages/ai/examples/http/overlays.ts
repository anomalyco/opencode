import { AI } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

export async function main(fetch?: typeof globalThis.fetch) {
  const ai = AI.make({ fetch })
  // #region native
  const model = openai().model("gpt-4.1-mini")
  // The keys this API maps from `native`. Any other key goes to the provider as written.
  const mapped = model.api.nativeKeys

  const answer = await ai.text({
    model,
    prompt: "Say ok.",
    native: {
      serviceTier: "default", // mapped: sent as service_tier
      prompt_cache_retention: "in_memory", // not mapped: sent as written
    },
  })
  // #endregion

  // #region http
  const overlaid = await ai.text({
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
  await ai.dispose()
  return { mapped, answer, overlaid }
}

if (import.meta.main) console.log(await main())
