import { Effect } from "effect"
import {
  AI,
  ai,
  CompactionPart,
  LanguageModel,
  StreamEvent,
  type LLMRequest,
  Message,
  ProviderID,
} from "../../src/effect.js"
import { OpenAI } from "../../src/providers/openai.js"
import { Azure } from "../../src/providers/azure.js"
import { XAI } from "../../src/providers/xai.js"
import { Anthropic } from "../../src/providers/anthropic.js"
import { OpenAICompatibleResponses } from "../../src/providers/openai-compatible-responses.js"

const openai = OpenAI.openai({
  apiKey: "test",
  contextManagement: [{ type: "compaction", compactThreshold: 100000 }],
}).model("gpt-5.3-codex")
ai.compact(ai.request({ model: openai, prompt: "hello" }))

for (const model of [
  OpenAI.openai().model("fixture"),
  Azure.azure({ resourceName: "test" }).model("fixture"),
  XAI.xai().model("fixture"),
  OpenAI.model("fixture", {}),
  Azure.model("fixture", { resourceName: "test" }),
  XAI.model("fixture", {}),
  LanguageModel.update(openai, { api: openai.api.with({ baseURL: "https://fixture.test" }) }),
  LanguageModel.update(openai, { options: { maxTokens: 100 } }),
  LanguageModel.make(LanguageModel.input(openai)),
]) {
  ai.compact(ai.request({ model, prompt: "hello" }))
}

const unsupported = {
  anthropic: ai.request({ model: Anthropic.anthropic().model("fixture"), prompt: "Hello" }),
  openaiChat: ai.request({ model: OpenAI.openai().model("fixture", { api: "chat-completions" }), prompt: "Hello" }),
  azureChat: ai.request({
    model: Azure.azure({ resourceName: "test" }).model("fixture", { api: "chat-completions" }),
    prompt: "Hello",
  }),
  xaiChat: ai.request({ model: XAI.xai().model("fixture", { api: "chat-completions" }), prompt: "Hello" }),
  compatible: ai.request({
    model: OpenAICompatibleResponses.openaiCompatibleResponses({ baseURL: "https://example.com" }).model("fixture"),
    prompt: "Hello",
  }),
}
// @ts-expect-error Anthropic has no standalone compact endpoint.
ai.compact(unsupported.anthropic)
// @ts-expect-error Chat does not expose Responses compaction.
ai.compact(unsupported.openaiChat)
// @ts-expect-error Azure Chat does not expose Responses compaction.
ai.compact(unsupported.azureChat)
// @ts-expect-error xAI Chat does not expose Responses compaction.
ai.compact(unsupported.xaiChat)
// @ts-expect-error Protocol compatibility does not guarantee endpoint support.
ai.compact(unsupported.compatible)
AI.Service.use((client) => {
  // @ts-expect-error The service enforces the same capability as the convenience function.
  return client.compact(unsupported.anthropic)
})

const request = ai.request({ model: openai, prompt: "hello" })
ai.compact({ ...request, messages: [Message.user("continue")] })
ai.compact({ ...request })
const switched = { ...request, model: Anthropic.anthropic().model("fixture") }
// @ts-expect-error Switching models replaces, rather than inherits, the capability.
ai.compact(switched)
ai.compact({ ...switched, model: openai })
ai.compact(
  // @ts-expect-error Replacing the API also replaces compaction capability.
  ai.request({
    model: LanguageModel.update(openai, { api: Anthropic.anthropic().model("fixture").api }),
    prompt: "Hello",
  }),
)

declare const dynamicModel: LanguageModel
declare const dynamicPatch: Partial<LLMRequest>
const dynamicRequest = ai.request({ model: dynamicModel, prompt: "hello" })
// @ts-expect-error A dynamically selected model must be narrowed first.
ai.compact(dynamicRequest)
if (ai.canCompact(dynamicRequest)) ai.compact(dynamicRequest)
// @ts-expect-error An optional model override cannot retain the old capability statically.
ai.compact({ ...request, ...dynamicPatch })

const checkpoint = CompactionPart.make({ provider: ProviderID.make("openai"), id: "cmp_1", encrypted: "opaque" })
const provider = ProviderID.make("anthropic")
CompactionPart.make({ provider, text: "summary" })
CompactionPart.make({ provider, text: null })
// @ts-expect-error A checkpoint must have a representation.
CompactionPart.make({ provider })
// @ts-expect-error Encrypted and summary representations are mutually exclusive.
CompactionPart.make({ provider, encrypted: "opaque", text: "summary" })
// @ts-expect-error A failed summary cannot also carry encrypted content.
StreamEvent.compaction({ provider, encrypted: "opaque", text: null })
// @ts-expect-error The canonical message type also enforces the invariant.
Message.assistant({ type: "compaction", provider })
if (checkpoint.encrypted !== undefined) {
  checkpoint.encrypted satisfies string
  checkpoint.text satisfies undefined
}
if (checkpoint.text !== undefined) {
  checkpoint.text satisfies string | null
  checkpoint.encrypted satisfies undefined
}
checkpoint.encrypted
// @ts-expect-error Compaction parts do not contain a generic provider payload.
checkpoint.value
ai.compact(ai.request({ model: openai, prompt: "hello" })).pipe(
  Effect.map((result) => {
    result.replacement satisfies ReadonlyArray<Message>
    // @ts-expect-error The replacement window is named explicitly; the old field is not an alias.
    result.messages
    // @ts-expect-error Compaction returns replacement history, not a synthetic assistant message.
    result.message
  }),
)
ai.request({
  model: openai,
  prompt: "Hello",
  providerOptions: {
    // @ts-expect-error A token threshold is numeric.
    contextManagement: [{ type: "compaction", compactThreshold: "100000" }],
  },
})
const anthropic = Anthropic.anthropic().model("claude-opus-4-6")
ai.request({
  model: anthropic,
  prompt: "Hello",
  providerOptions: {
    contextManagement: {
      edits: [{ type: "compact_20260112", pauseAfterCompaction: true, instructions: "Summarize without using tools" }],
    },
  },
})
ai.request({
  model: anthropic,
  prompt: "Hello",
  providerOptions: {
    // @ts-expect-error A pause setting is boolean.
    contextManagement: { edits: [{ type: "compact_20260112", pauseAfterCompaction: "yes" }] },
  },
})

// Plain inputs compact without `ai.request(...)`, and a model alone can be narrowed.
ai.compact({ model: OpenAI.openai().model("fixture"), messages: [Message.user("continue")] })
if (ai.canCompact(dynamicModel)) ai.compact({ model: dynamicModel, prompt: "continue" })
// @ts-expect-error A dynamically selected model must be narrowed first.
ai.compact({ model: dynamicModel, prompt: "continue" })
