import { Effect } from "effect"
import {
  AI,
  ai,
  CompactionPart,
  EffortPart,
  Message,
  ModelID,
  ProviderID,
  ReasoningEfforts,
  ReasoningPart,
  SystemPart,
  TextPart,
  ToolCallPart,
  ToolDefinition,
  ToolResultPart,
} from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

// The canonical message model, built by hand. Nothing here sends a request.
export const program = Effect.sync(() => {
  // #region messages
  // Text-like parts take their text first; the others take one object.
  const call = ToolCallPart.make({ id: "call_1", name: "weather", input: { city: "Paris" } })
  const messages = [
    Message.user([TextPart.make("What's the weather in Paris?")]),
    Message.assistant([ReasoningPart.make("I should call the weather tool."), call]),
    Message.tool(ToolResultPart.make({ id: call.id, name: call.name, result: { celsius: 18 } })),
    // An operator instruction at this point in the conversation, distinct from `system`.
    Message.system("Answer in French from now on."),
    Message.effort({ effort: "low" }),
    Message.assistant([CompactionPart.make({ provider: ProviderID.make("anthropic"), text: "Summary so far..." })]),
  ]
  const request = ai.request({
    model: openai().model("gpt-5.4-mini"),
    system: [SystemPart.make("You are concise.", { cache: { type: "ephemeral" } })],
    messages,
    tools: [ToolDefinition.make({ name: "weather", description: "Get the weather.", inputSchema: { type: "object" } })],
    cache: { tools: false, messages: { tail: 2 }, ttl: "1h" },
  })
  // #endregion
  return {
    model: ModelID.make("gpt-5.4-mini") === request.model.id,
    roles: request.messages.map((message) => message.role),
    efforts: ReasoningEfforts,
    effort: EffortPart.make({ effort: "low" }).effort,
  }
})

if (import.meta.main) console.log(await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch))))
