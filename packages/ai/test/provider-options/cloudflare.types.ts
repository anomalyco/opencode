import { ai } from "../../src/effect.js"
import { CloudflareWorkersAI } from "../../src/providers/cloudflare-workers-ai.js"

const model = CloudflareWorkersAI.cloudflareWorkersAI({ accountId: "account", apiKey: "test" }).model("model")

ai.request({ model, prompt: "Hello", affinity: "cache" })

ai.request({
  model,
  prompt: "Hello",
  // @ts-expect-error Prompt cache keys must be strings.
  affinity: 1,
})
