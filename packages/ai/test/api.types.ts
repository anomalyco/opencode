import { Stream } from "effect"
import { Api } from "../src/api.js"
import { Api as PromiseApi } from "../src/promise-api.js"
import { LanguageModel as LanguageModelBuilder } from "../src/effect.js"
import type { DecisionModel } from "../src/decision.js"
import type { EmbeddingModel } from "../src/embedding.js"
import type { ImageModel } from "../src/image.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenAIDecisions } from "../src/protocols/openai-decisions.js"
import { OpenAIEmbeddings } from "../src/protocols/openai-embeddings.js"
import { OpenAIImages, type OpenAIImageOptions } from "../src/protocols/openai-images.js"
import { ModelID, ProviderID, type LanguageModel } from "../src/schema/index.js"
import { Provider } from "../src/provider.js"
import { OpenAIImages as OpenAIImagesApi } from "../src/apis.js"

const kind: Api.Kind = OpenAIChat.api.kind
const language: "language" = OpenAIChat.api.kind
const name: "chat-completions" = OpenAIChat.api.name
const configured: "chat-completions" = OpenAIChat.api.with({ baseURL: "https://example.test" }).name

const custom = Api.make({ name: "custom", kind: "language", stream: () => Stream.empty })
const customName: "custom" = custom.name

// An API from the Promise entry is a language API to the Effect entry's models.
const promised = PromiseApi.make({ name: "promised", kind: "language", stream: async function* () {} })
const promisedModel: LanguageModel = LanguageModelBuilder.make({
  id: "m",
  provider: "local",
  api: promised.with({ baseURL: "https://local.test" }),
})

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

const imageKind: "image" = OpenAIImages.api.kind
const image: ImageModel<OpenAIImageOptions> = {
  kind: "image",
  id: ModelID.make("gpt-image-1"),
  provider: ProviderID.make("p"),
  api: OpenAIImagesApi,
  auth: { type: "none" },
}
// @ts-expect-error a model's kind is its API's
const misfiled: ImageModel = { ...image, kind: "video" }

const provider = Provider.make({
  id: "p",
  apis: {
    language: OpenAIChat.api,
    image: OpenAIImages.api,
    decision: OpenAIDecisions.api,
    embedding: OpenAIEmbeddings.api,
  },
})()
const chat: LanguageModel = provider.model("m")
const providerImage: ImageModel<OpenAIImageOptions> = provider.image("m", { api: "openai-images" })
const decision: DecisionModel = provider.decision("m", { api: "openai-decisions" })
const embedding: EmbeddingModel = provider.embedding("m", { api: "openai-embeddings" })

// @ts-expect-error an image protocol is not a speech API
Api.http({ name: "bad", kind: "speech", protocol: OpenAIImages.protocol, path: "/" })

export {
  kind,
  language,
  name,
  configured,
  customName,
  promisedModel,
  imageKind,
  image,
  chat,
  providerImage,
  decision,
  embedding,
}
