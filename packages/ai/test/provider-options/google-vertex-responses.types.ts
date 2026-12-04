import { ai } from "../../src/effect.js"
import { GoogleVertex } from "../../src/providers/google-vertex.js"

const model = GoogleVertex.googleVertex({ accessToken: "test", project: "project" }).model("gemini", {
  api: "responses",
})

ai.request({ model, prompt: "Hello", providerOptions: { textVerbosity: "high" } })
ai.request({ model, prompt: "Hello", providerOptions: { textVerbosity: "verbose" } })

ai.request({
  model,
  prompt: "Hello",
  // @ts-expect-error Vertex Responses verbosity must be a string.
  providerOptions: { textVerbosity: 1 },
})
