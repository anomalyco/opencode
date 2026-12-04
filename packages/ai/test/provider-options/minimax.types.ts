import { ai } from "../../src/effect.js"
import { MiniMax } from "../../src/providers/minimax.js"

const minimax = MiniMax.minimax()

ai.request({ model: minimax.model("MiniMax-M3"), prompt: "Hello", providerOptions: { thinking: { type: "adaptive" } } })
ai.request({
  model: minimax.model("MiniMax-M3", { api: "chat-completions" }),
  prompt: "Hello",
  providerOptions: { thinking: { type: "disabled" } },
})
ai.request({
  model: minimax.model("MiniMax-M3", { api: "chat-completions" }),
  prompt: "Hello",
  providerOptions: { reasoningSplit: false },
})
ai.request({
  model: minimax.model("MiniMax-M3", { api: "responses" }),
  prompt: "Hello",
  providerOptions: { reasoningEffort: "minimal" },
})
ai.request({
  model: minimax.model("MiniMax-M3", { api: "responses" }),
  prompt: "Hello",
  providerOptions: { reasoningEffort: "future-effort" },
})

ai.request({
  model: minimax.model("MiniMax-M3"),
  prompt: "Hello",
  // @ts-expect-error MiniMax Messages has no documented effort setting.
  providerOptions: { effort: "high" },
})
ai.request({
  model: minimax.model("MiniMax-M3", { api: "chat-completions" }),
  prompt: "Hello",
  // @ts-expect-error Chat reasoning_split is a boolean.
  providerOptions: { reasoningSplit: "true" },
})
ai.request({
  model: minimax.model("MiniMax-M3", { api: "responses" }),
  prompt: "Hello",
  // @ts-expect-error MiniMax Responses uses reasoning effort rather than Messages thinking.
  providerOptions: { thinking: { type: "adaptive" } },
})
