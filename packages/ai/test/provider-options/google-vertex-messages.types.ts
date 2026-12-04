import { ai } from "../../src/effect.js"
import { model } from "../../src/providers/google-vertex/messages.js"

const vertex = model("claude", { accessToken: "test", project: "project" })

ai.request({ model: vertex, prompt: "Hello", providerOptions: { effort: "medium" } })

ai.request({
  model: vertex,
  prompt: "Hello",
  // @ts-expect-error Vertex Anthropic effort must be a string.
  providerOptions: { effort: false },
})
