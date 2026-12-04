import { ai } from "../src/index.js"
import { DigitalOcean, OpenAI, OpenRouter, Venice, XAI } from "../src/providers.js"

const models = [
  OpenAI.openai().model("x", { api: "chat-completions" }),
  XAI.xai().model("x", { api: "chat-completions" }),
  Venice.venice().model("x", { api: "chat-completions" }),
  OpenRouter.openrouter().model("x", { api: "chat-completions" }),
  DigitalOcean.digitalocean().model("x", { api: "chat-completions" }),
]

for (const model of models) {
  void ai.generate({ model, prompt: "Say hi" })
}
