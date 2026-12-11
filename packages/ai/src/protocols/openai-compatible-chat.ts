import { Effect } from "effect"
import { Api } from "../api.js"
import { Protocol } from "../route/protocol.js"
import type { LLMRequest } from "../schema/index.js"
import * as OpenAIChat from "./openai-chat.js"

// Some hosts, such as vLLM gateways, only parse tool calls when `tool_choice` is set, so active tools send `auto`.
const fromRequest = Effect.fn("OpenAICompatibleChat.fromRequest")(function* (request: LLMRequest) {
  const body = yield* OpenAIChat.fromRequest(request)
  return body.tools?.length && body.tool_choice === undefined ? { ...body, tool_choice: "auto" as const } : body
})

export const protocol = Protocol.make({
  ...OpenAIChat.protocol,
  id: "openai-compatible-chat",
  body: { from: fromRequest },
})

/** Chat Completions as non-OpenAI hosts serve it; each host binds its own base URL, auth and diagnostic id. */
export const api = Api.http({
  name: "chat-completions",
  kind: "language",
  protocol,
  path: OpenAIChat.PATH,
  framing: OpenAIChat.framing,
})

export * as OpenAICompatibleChat from "./openai-compatible-chat.js"
