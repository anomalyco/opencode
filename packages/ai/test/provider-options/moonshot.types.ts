import { ai } from "../../src/effect.js"
import { Moonshot } from "../../src/providers/moonshot.js"

const moonshot = Moonshot.moonshot()

ai.request({
  model: moonshot.model("kimi-k2.6"),
  prompt: "Hello",
  providerOptions: { thinking: { type: "enabled", keep: "all" } },
})
ai.request({
  model: moonshot.model("kimi-k2.6", { api: "chat-completions" }),
  prompt: "Hello",
  providerOptions: { thinking: { type: "disabled", keep: null } },
})
ai.request({
  model: moonshot.model("kimi-k3", { api: "chat-completions" }),
  prompt: "Hello",
  providerOptions: { reasoningEffort: "high" },
})
ai.request({
  model: moonshot.model("kimi-k3", { api: "messages" }),
  prompt: "Hello",
  providerOptions: { effort: "low", metadata: { user_id: "fixture" } },
})
ai.request({
  model: moonshot.model("kimi-k3", { api: "responses" }),
  prompt: "Hello",
  providerOptions: { reasoningEffort: "future-effort" },
})

ai.request({
  model: moonshot.model("kimi-k3", { api: "messages" }),
  prompt: "Hello",
  // @ts-expect-error Messages exposes effort rather than the K2 Chat thinking parameter.
  providerOptions: { thinking: { type: "enabled" } },
})
ai.request({
  model: moonshot.model("kimi-k2.6", { api: "chat-completions" }),
  prompt: "Hello",
  // @ts-expect-error Preserved thinking takes a string or null.
  providerOptions: { thinking: { type: "enabled", keep: true } },
})
ai.request({
  model: moonshot.model("kimi-k3", { api: "responses" }),
  prompt: "Hello",
  // @ts-expect-error Responses uses reasoningEffort rather than the Messages effort option.
  providerOptions: { effort: "high" },
})
