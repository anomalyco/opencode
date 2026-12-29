import { Effect } from "effect"
import { ai, CompactionCheckpointResponse, CompactionResponse, type TextRequest } from "../../src/effect.js"
import { Anthropic } from "../../src/providers/anthropic.js"
import { Azure } from "../../src/providers/azure.js"
import { AmazonBedrock } from "../../src/providers/amazon-bedrock.js"
import { OpenAI } from "../../src/providers/openai.js"
import { OpenAICompatible } from "../../src/providers/openai-compatible.js"
import { XAI } from "../../src/providers/xai.js"
import { Service } from "../../src/ai.js"
import { AI } from "../../src/index.js"
import type { PromiseRequest } from "../../src/schema/options.js"
import { Api } from "../../src/api.js"
import { OpenAIResponses } from "../../src/protocols/openai-responses.js"
import { languageModel } from "../lib/model.js"

const webSocket = { session: "session" }
const responses = {
  name: "responses",
  kind: "language",
  protocol: OpenAIResponses.protocol,
  path: OpenAIResponses.PATH,
  transport: OpenAIResponses.transport,
} as const
const model = OpenAI.openai().model("fixture")
const request = ai.request({ model, prompt: "hello" })
ai.compact(request, { mechanism: "endpoint" }).pipe(Effect.map((result) => result satisfies CompactionResponse))
ai.compact(request, { mechanism: "trigger", webSocket }).pipe(
  Effect.map((result) => {
    result satisfies CompactionCheckpointResponse
    result.checkpoint.encrypted satisfies string
    result.responseID satisfies string
    // @ts-expect-error A trigger does not return replacement history.
    result.replacement
  }),
)
// @ts-expect-error Endpoint compaction does not accept a WebSocket executor.
ai.compact(request, { mechanism: "endpoint", webSocket })
// @ts-expect-error Omitting mechanism selects the HTTP endpoint.
ai.compact(request, { webSocket })
// @ts-expect-error Unknown mechanisms do not have a permissive fallback overload.
ai.compact(request, { mechanism: "other" })

for (const selected of [
  model,
  OpenAI.model("fixture", {}),
  languageModel({ id: "fixture", provider: "openai", api: model.api.with({ baseURL: "https://fixture.test" }) }),
  languageModel(model),
  languageModel({ ...model, options: { maxTokens: 100 } }),
]) {
  ai.compact(ai.request({ model: selected, prompt: "Hello" }), { mechanism: "trigger" })
}
ai.compact({ ...request }, { mechanism: "trigger" })
ai.compact({ ...request, messages: [] }, { mechanism: "trigger" })

const azure = Azure.azure({ resourceName: "fixture" }).model("fixture")
const xai = XAI.xai().model("fixture", { api: "responses" })
// @ts-expect-error Azure must not inherit OpenAI's trigger operation.
ai.compact(ai.request({ model: azure, prompt: "Hello" }), { mechanism: "trigger" })
ai.compact(ai.request({ model: Azure.model("fixture", { resourceName: "fixture" }), prompt: "Hello" }), {
  // @ts-expect-error Azure's package entrypoint must preserve its narrower capability.
  mechanism: "trigger",
})
// @ts-expect-error xAI endpoint support does not imply trigger support.
ai.compact(ai.request({ model: xai, prompt: "Hello" }), { mechanism: "trigger" })
// @ts-expect-error xAI's package entrypoint must preserve its narrower capability.
ai.compact(ai.request({ model: XAI.model("fixture", {}), prompt: "Hello" }), { mechanism: "trigger" })

const unsupported = {
  bedrock: ai.request({ model: AmazonBedrock.amazonBedrock().model("fixture"), prompt: "Hello" }),
  mantle: ai.request({ model: AmazonBedrock.amazonBedrock().model("fixture", { api: "responses" }), prompt: "Hello" }),
  anthropic: ai.request({ model: Anthropic.anthropic().model("fixture"), prompt: "Hello" }),
  openai: ai.request({ model: OpenAI.openai().model("fixture", { api: "chat-completions" }), prompt: "Hello" }),
  azure: ai.request({
    model: Azure.azure({ resourceName: "fixture" }).model("fixture", { api: "chat-completions" }),
    prompt: "Hello",
  }),
  xai: ai.request({ model: XAI.xai().model("fixture", { api: "chat-completions" }), prompt: "Hello" }),
  compatible: ai.request({
    model: OpenAICompatible.openaiCompatible({ baseURL: "https://example.com" }).model("fixture", {
      api: "responses",
    }),
    prompt: "Hello",
  }),
}
// @ts-expect-error Bedrock does not expose trigger compaction.
ai.compact(unsupported.bedrock, { mechanism: "trigger" })
// @ts-expect-error Mantle must not inherit trigger support from OpenAI's protocol.
ai.compact(unsupported.mantle, { mechanism: "trigger" })
// @ts-expect-error Anthropic does not expose trigger compaction.
ai.compact(unsupported.anthropic, { mechanism: "trigger" })
// @ts-expect-error OpenAI Chat does not expose trigger compaction.
ai.compact(unsupported.openai, { mechanism: "trigger" })
// @ts-expect-error Azure Chat does not expose trigger compaction.
ai.compact(unsupported.azure, { mechanism: "trigger" })
// @ts-expect-error xAI Chat does not expose trigger compaction.
ai.compact(unsupported.xai, { mechanism: "trigger" })
// @ts-expect-error Generic protocol compatibility does not grant trigger support.
ai.compact(unsupported.compatible, { mechanism: "trigger" })
// @ts-expect-error Changing the model replaces its capability.
ai.compact({ ...request, model: azure }, { mechanism: "trigger" })
ai.compact(ai.request({ model: languageModel({ ...model, api: azure.api }), prompt: "Hello" }), {
  // @ts-expect-error Changing the API replaces its capability.
  mechanism: "trigger",
})
ai.compact(
  ai.request({
    model: languageModel({
      id: "fixture",
      provider: "openai",
      api: Api.http({ ...responses, compact: { endpoint: OpenAIResponses.api.compact.endpoint } }),
    }),
    prompt: "Hello",
  }),
  // @ts-expect-error Replacing the API's operations does not retain the old trigger capability.
  { mechanism: "trigger" },
)

declare const dynamic: TextRequest
declare const patch: Partial<TextRequest>
const withoutOperations = ai.request({
  model: languageModel({ id: "fixture", provider: "openai", api: Api.http(responses) }),
  prompt: "Hello",
})
// @ts-expect-error An API without operations has no trigger support.
ai.compact(withoutOperations, { mechanism: "trigger" })

// @ts-expect-error Dynamic models must be narrowed.
ai.compact(dynamic, { mechanism: "trigger" })
if (ai.canCompact(dynamic, { mechanism: "trigger" })) {
  ai.compact(dynamic, { mechanism: "trigger" })
  Service.use((client) => client.compact(dynamic, { mechanism: "trigger" }))
}
if (ai.canCompact(dynamic)) {
  ai.compact(dynamic)
  // @ts-expect-error Endpoint narrowing does not grant trigger support.
  ai.compact(dynamic, { mechanism: "trigger" })
}
// @ts-expect-error A dynamic model override cannot preserve trigger support.
ai.compact({ ...request, ...patch }, { mechanism: "trigger" })

const client = AI.make()
const promiseRequest = client.request({ model, prompt: "hello" })
declare const promiseDynamic: PromiseRequest<TextRequest>
void client.compact(promiseRequest).then((result) => result satisfies CompactionResponse)
void client.compact(promiseRequest, { mechanism: "trigger", signal: AbortSignal.timeout(1) }).then((result) => {
  result satisfies CompactionCheckpointResponse
  // @ts-expect-error A trigger does not return replacement history.
  result.replacement
})
void client.compact(promiseRequest, { mechanism: "trigger", webSocket })
// @ts-expect-error Azure must not inherit OpenAI's trigger operation.
void client.compact(client.request({ model: azure, prompt: "Hello" }), { mechanism: "trigger" })
const openAIChat = client.request({
  model: OpenAI.openai().model("fixture", { api: "chat-completions" }),
  prompt: "Hello",
})
// @ts-expect-error OpenAI Chat does not expose explicit compaction.
void client.compact(openAIChat)
// @ts-expect-error Dynamic models must be narrowed.
void client.compact(promiseDynamic)
if (ai.canCompact(promiseDynamic, { mechanism: "trigger" }))
  void client.compact(promiseDynamic, { mechanism: "trigger" })
