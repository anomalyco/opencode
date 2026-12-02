import { Stream } from "effect"
import { Api } from "../src/api.js"
import type { ImageModel } from "../src/image.js"
import type { AnyRoute } from "../src/route/client.js"
import type { DecisionRoute } from "../src/route/decision.js"
import type { EmbeddingRoute } from "../src/route/embedding.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenAIDecisions } from "../src/protocols/openai-decisions.js"
import { OpenAIEmbeddings } from "../src/protocols/openai-embeddings.js"
import { OpenAIImages, type OpenAIImageOptions } from "../src/protocols/openai-images.js"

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

const both = {
  name: "both",
  kind: "language" as const,
  protocol: OpenAIChat.protocol,
  path: OpenAIChat.PATH,
  framing: OpenAIChat.framing,
  transport: OpenAIChat.httpTransport,
}
// @ts-expect-error framing and transport are exclusive
Api.http(both)

// @ts-expect-error a host needs a diagnostic id
Api.bind(OpenAIChat.api, { provider: "p" })

const host = { provider: "p", diagnosticID: "p-media" }
const imageKind: "image" = OpenAIImages.api.kind
const image: ImageModel<OpenAIImageOptions> = Api.bind(OpenAIImages.api, host).model({ id: "gpt-image-1" })
const decisions: DecisionRoute.Route = Api.bind(OpenAIDecisions.api, host)
const embeddings: EmbeddingRoute.Route = Api.bind(OpenAIEmbeddings.api, host)

// @ts-expect-error an image protocol is not a speech API
Api.http({ name: "bad", kind: "speech", protocol: OpenAIImages.protocol, path: "/" })

export { kind, language, name, route, customName, imageKind, image, decisions, embeddings }
