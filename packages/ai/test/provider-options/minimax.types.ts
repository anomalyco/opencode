import { ai } from "../../src/effect.js"
import { MiniMax } from "../../src/providers/minimax.js"

const minimax = MiniMax.minimax()

ai.request({ model: minimax.model("MiniMax-M3"), prompt: "Hello", native: { thinking: { type: "adaptive" } } })
ai.request({
  model: minimax.model("MiniMax-M3", { api: "chat-completions" }),
  prompt: "Hello",
  native: { thinking: { type: "disabled" } },
})
ai.request({
  model: minimax.model("MiniMax-M3", { api: "chat-completions" }),
  prompt: "Hello",
  native: { reasoningSplit: false },
})
ai.request({
  model: minimax.model("MiniMax-M3", { api: "responses" }),
  prompt: "Hello",
  native: { reasoningEffort: "minimal" },
})
ai.request({
  model: minimax.model("MiniMax-M3", { api: "responses" }),
  prompt: "Hello",
  native: { reasoningEffort: "future-effort" },
})

ai.request({
  model: minimax.model("MiniMax-M3"),
  prompt: "Hello",
  // @ts-expect-error MiniMax Messages has no documented effort setting.
  native: { effort: "high" },
})
ai.request({
  model: minimax.model("MiniMax-M3", { api: "chat-completions" }),
  prompt: "Hello",
  // @ts-expect-error Chat reasoning_split is a boolean.
  native: { reasoningSplit: "true" },
})
ai.request({
  model: minimax.model("MiniMax-M3", { api: "responses" }),
  prompt: "Hello",
  // @ts-expect-error MiniMax Responses uses reasoning effort rather than Messages thinking.
  native: { thinking: { type: "adaptive" } },
})
