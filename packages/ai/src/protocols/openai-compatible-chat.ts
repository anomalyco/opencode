import { Api } from "../api.js"
import * as OpenAIChat from "./openai-chat.js"

/** Chat Completions as non-OpenAI hosts serve it; each host binds its own base URL, auth and diagnostic id. */
export const api = Api.http({
  name: "chat-completions",
  kind: "language",
  protocol: OpenAIChat.protocol,
  path: OpenAIChat.PATH,
  framing: OpenAIChat.framing,
})

export * as OpenAICompatibleChat from "./openai-compatible-chat.js"
