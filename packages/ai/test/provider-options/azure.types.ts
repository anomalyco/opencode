import { ai } from "../../src/effect.js"
import { Azure } from "../../src/providers/azure.js"

const model = Azure.model("deployment", { resourceName: "example" })

ai.request({ model, prompt: "Hello", providerOptions: { store: false } })

ai.request({
  model,
  prompt: "Hello",
  // @ts-expect-error Azure OpenAI store must be boolean.
  providerOptions: { store: "false" },
})
