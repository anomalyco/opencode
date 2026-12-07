import { ai } from "../../src/effect.js"
import { ZAI } from "../../src/providers/zai.js"
import { ZAICodingPlan } from "../../src/providers/zai-coding-plan.js"

ai.request({
  model: ZAI.zai().model("glm-5.3"),
  prompt: "Hello",
  native: { thinking: { clear_thinking: false }, reasoningEffort: "max" },
})
ai.request({
  model: ZAI.zai().model("glm-5.2"),
  prompt: "Hello",
  native: { thinking: { type: "disabled" }, toolStream: false, responseFormat: { type: "json_object" } },
})
ai.request({
  model: ZAICodingPlan.zaiCodingPlan().model("glm-5.3", { api: "messages" }),
  prompt: "Hello",
  native: { thinking: { type: "enabled" }, effort: "high" },
})
ai.request({
  model: ZAICodingPlan.zaiCodingPlan().model("glm-5.3", { api: "responses" }),
  prompt: "Hello",
  native: { reasoningEffort: "future-effort" },
})

ai.request({
  model: ZAI.zai().model("glm-5.3"),
  prompt: "Hello",
  // @ts-expect-error clear_thinking is a boolean.
  native: { thinking: { clear_thinking: "false" } },
})
ai.request({
  model: ZAICodingPlan.zaiCodingPlan().model("glm-5.3", { api: "messages" }),
  prompt: "Hello",
  // @ts-expect-error Messages uses effort.
  native: { reasoningEffort: "high" },
})
ai.request({
  model: ZAICodingPlan.zaiCodingPlan().model("glm-5.3", { api: "responses" }),
  prompt: "Hello",
  // @ts-expect-error Responses uses reasoning effort, not Chat thinking controls.
  native: { thinking: { type: "enabled" } },
})
