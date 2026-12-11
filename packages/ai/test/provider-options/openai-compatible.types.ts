import { ai } from "../../src/effect.js"
import { OpenAICompatible } from "../../src/providers/openai-compatible.js"

const model = OpenAICompatible.openaiCompatible({ baseURL: "https://compatible.example/v1" }).model("test-model")

ai.request({ model, prompt: "Hello", native: { store: false } })

ai.request({
  model,
  prompt: "Hello",
  // @ts-expect-error OpenAI-compatible store must be boolean.
  native: { store: "false" },
})
