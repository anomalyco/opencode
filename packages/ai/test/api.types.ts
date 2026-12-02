import { Stream } from "effect"
import { Api } from "../src/api.js"
import type { AnyRoute } from "../src/route/client.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"

const kind: Api.Kind = OpenAIChat.api.kind
const language: "language" = OpenAIChat.api.kind
const name: "chat-completions" = OpenAIChat.api.name
const route: AnyRoute<undefined> = Api.bind(OpenAIChat.api, { provider: "p", diagnosticID: "p-chat" })

const custom = Api.make({ name: "custom", kind: "language", stream: () => Stream.empty })
const customName: "custom" = custom.name

// @ts-expect-error kind is one of the API kinds, not any string
Api.make({ name: "bad", kind: "lang", stream: () => Stream.empty })

// @ts-expect-error a kind is required
Api.make({ name: "bad", stream: () => Stream.empty })

// @ts-expect-error framing and transport are exclusive
Api.http({
  name: "both",
  kind: "language",
  protocol: OpenAIChat.protocol,
  path: OpenAIChat.PATH,
  framing: OpenAIChat.framing,
  transport: OpenAIChat.httpTransport,
})

// @ts-expect-error a host needs a diagnostic id
Api.bind(OpenAIChat.api, { provider: "p" })

export { kind, language, name, route, customName }
