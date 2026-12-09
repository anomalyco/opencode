import { ai } from "../src/index.js"
import { DigitalOcean } from "../src/providers/digitalocean.js"
import { OpenAI } from "../src/providers/openai.js"
import { OpenRouter } from "../src/providers/openrouter.js"
import { Venice } from "../src/providers/venice.js"
import { XAI } from "../src/providers/xai.js"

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
