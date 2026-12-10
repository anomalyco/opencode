import { ai } from "../../src/effect.js"
import { Moonshot } from "../../src/providers/moonshot.js"

const moonshot = Moonshot.moonshot()

ai.request({
  model: moonshot.model("kimi-k2.6"),
  prompt: "Hello",
  native: { thinking: { type: "enabled", keep: "all" } },
})
ai.request({
  model: moonshot.model("kimi-k2.6", { api: "chat-completions" }),
  prompt: "Hello",
  native: { thinking: { type: "disabled", keep: null } },
})
ai.request({
  model: moonshot.model("kimi-k3", { api: "chat-completions" }),
  prompt: "Hello",
  native: { reasoningEffort: "high" },
})
ai.request({
  model: moonshot.model("kimi-k3", { api: "messages" }),
  prompt: "Hello",
  native: { effort: "low", metadata: { user_id: "fixture" } },
})
ai.request({
  model: moonshot.model("kimi-k3", { api: "responses" }),
  prompt: "Hello",
  native: { reasoningEffort: "future-effort" },
})

ai.request({
  model: moonshot.model("kimi-k3", { api: "messages" }),
  prompt: "Hello",
  // @ts-expect-error Messages exposes effort rather than the K2 Chat thinking parameter.
  native: { thinking: { type: "enabled" } },
})
ai.request({
  model: moonshot.model("kimi-k2.6", { api: "chat-completions" }),
  prompt: "Hello",
  // @ts-expect-error Preserved thinking takes a string or null.
  native: { thinking: { type: "enabled", keep: true } },
})
ai.request({
  model: moonshot.model("kimi-k3", { api: "responses" }),
  prompt: "Hello",
  // @ts-expect-error Responses uses reasoningEffort rather than the Messages effort option.
  native: { effort: "high" },
})
