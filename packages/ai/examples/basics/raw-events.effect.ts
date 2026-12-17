import { Effect, Stream } from "effect"
import { AI, ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// #region raw-events
export const program = ai.stream({ model: openai().model("gpt-4.1-mini"), prompt: "Say hi.", includeRaw: true }).pipe(
  Stream.filter((event) => event.type === "raw"),
  Stream.runCount,
)
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
