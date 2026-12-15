import { Effect, Stream } from "effect"
import { ai, Media } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
import { compileRequest, TestAI, TestLLM } from "@opencode/ai/testing"

// #region test-ai
// Stub only the operations a test needs; anything else fails as not implemented.
const layer = TestAI.layer({
  stream: () => Stream.fromIterable(TestLLM.text("Hello", "text-1")),
  image: { generate: () => Effect.succeed({ images: [Media.bytes(new Uint8Array([1, 2, 3]), "image/png")] }) },
})

export const program = Effect.gen(function* () {
  // A stubbed `stream` serves `ai.text` and `ai.generate` too.
  const text = yield* ai.text({ model: openai().model("gpt-4.1-mini"), prompt: "Hi" })
  const image = yield* ai.image.generate({ model: openai().image("gpt-image-2"), prompt: "A dot" })
  // Compile a request through its route without sending it, to check the provider payload.
  const compiled = yield* compileRequest(ai.request({ model: openai().model("gpt-4.1-mini"), prompt: "Hi" }))
  return { text, images: image.images.length, body: compiled.body }
}).pipe(Effect.provide(layer))
// #endregion

if (import.meta.main) console.log(await Effect.runPromise(program))
