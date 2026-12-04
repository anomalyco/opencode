import { ai } from "../../src/effect.js"
import { GoogleVertex } from "../../src/providers/google-vertex.js"

const model = GoogleVertex.googleVertex({ accessToken: "test", project: "project" }).model("gemini", {
  api: "chat-completions",
})

ai.request({ model, prompt: "Hello", providerOptions: { serviceTier: "priority" } })
ai.request({ model, prompt: "Hello", providerOptions: { serviceTier: "future-tier" } })
