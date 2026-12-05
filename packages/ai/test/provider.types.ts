import { Config } from "effect"
import { ChatCompletions } from "../src/apis.js"
import { routeOf, type DecisionModelRoute, type VideoRoute } from "../src/internal.js"
import { Auth } from "../src/route/auth.js"
import { DecisionModel, DecisionModelCompatibility } from "../src/decision.js"
import { EmbeddingModel } from "../src/embedding.js"
import type { ImageModel } from "../src/image.js"
import type { SpeechModel } from "../src/speech.js"
import type { TranscriptionModel } from "../src/transcription.js"
import type { VideoModel } from "../src/video.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { Provider } from "../src/provider.js"
import * as Anthropic from "../src/providers/anthropic.js"
import * as Azure from "../src/providers/azure.js"
import * as Google from "../src/providers/google.js"
import * as GoogleVertex from "../src/providers/google-vertex.js"
import * as OpenAI from "../src/providers/openai.js"
import * as TypeSafeAI from "../src/providers/typesafe-ai.js"
import type { LanguageModel } from "../src/schema/index.js"

const configApiKey = Config.Redacted("OPENAI_API_KEY")

const local = Provider.make({
  id: "local",
  baseURL: "http://localhost:8080/v1",
  auth: Provider.apiKey("LOCAL_API_KEY"),
  apis: { language: OpenAIChat.api },
})

const chat: LanguageModel = local().model("m")
local({ apiKey: "key" }).model("m", { api: "chat-completions" })
local({ apiKey: configApiKey, headers: { "x-source": "test" }, native: { temperature: 1 } }).model("m")
local({ apiKey: false }).model("m")

// @ts-expect-error the provider serves no API of that name.
local().model("m", { api: "responses" })

// @ts-expect-error apiKey only accepts string, Redacted<string>, Config<string | Redacted<string>>, or false.
local({ apiKey: true })

const image: ImageModel = OpenAI.openai().image("gpt-image-2", { api: "openai-images" })
OpenAI.openai({ organization: "org", queryParams: { a: "b" } }).model("gpt-5.4", { api: "chat-completions" })

OpenAI.model("gpt-5.4", { apiKey: "sk-test", reasoningEffort: "high" })
OpenAI.model("gpt-5.4", { apiKey: false, baseURL: "http://localhost:8080/v1" })

// @ts-expect-error apiKey only accepts a string or false.
OpenAI.model("gpt-5.4", { apiKey: 123 })

// @ts-expect-error Azure requires at least one of `resourceName` or `baseURL`.
Azure.model("deployment")
Azure.model("deployment", { apiKey: "azure-key", resourceName: "resource" })

// A model's API and a provider's APIs show their name and kind; the codec, transport and host stay internal.
const name: "chat-completions" = local().apis.language.name
// @ts-expect-error
local().apis.language.protocol
// @ts-expect-error
chat.api.transport
// @ts-expect-error
chat.api.metadataKey
// @ts-expect-error
ChatCompletions.path
ChatCompletions.with({ baseURL: "https://example.test", auth: Provider.apiKey("EXAMPLE_API_KEY") })
// @ts-expect-error cache marker placement is internal.
ChatCompletions.with({ cachePolicy: "none" })
// @ts-expect-error per-model base URLs are internal.
ChatCompletions.with({ baseURL: (modelID: string) => `https://example.test/${modelID}` })

// Auth is data: an API key, its variables and header.
Provider.make({
  id: "signed",
  // @ts-expect-error
  auth: Auth.bearer("token"),
  apis: { language: OpenAIChat.api },
})

// Kind accessors exist for the kinds a provider serves, each on that kind's first API unless `api` names another.
const gptImage: ImageModel<OpenAI.OpenAIImageOptions> = OpenAI.openai().image("gpt-image-2")
OpenAI.openai().embedding("text-embedding-3-small") satisfies EmbeddingModel<OpenAI.OpenAIEmbeddingOptions>
OpenAI.openai().decision("gpt-6-luna") satisfies DecisionModel<OpenAI.OpenAIDecisionOptions>
OpenAI.openai().speech("gpt-4o-mini-tts") satisfies SpeechModel<OpenAI.OpenAISpeechOptions>
OpenAI.openai().transcription("gpt-4o-transcribe") satisfies TranscriptionModel<OpenAI.OpenAITranscriptionOptions>
Google.google().video("veo-3.1-generate-preview") satisfies VideoModel<Google.GoogleVideoOptions>
OpenAI.openai().image("gpt-image-2", { api: "openai-images" })
GoogleVertex.googleVertex().embedding("gemini-embedding-001", { api: "google-vertex-embed-content" })
// @ts-expect-error Anthropic serves no video API.
Anthropic.anthropic().video("model")
// @ts-expect-error a language provider has no image accessor.
local().image("m")
// `model` exists only for a provider with a language API, like every other kind's accessor.
TypeSafeAI.typesafeAI().decision("jev-latest") satisfies DecisionModel
// @ts-expect-error a decision-only provider has no language models.
TypeSafeAI.typesafeAI().model("jev-latest")
// @ts-expect-error `api` names an API of the accessor's kind.
OpenAI.openai().image("gpt-image-2", { api: "openai-speech" })
// @ts-expect-error an image model is not a video model.
OpenAI.openai().image("gpt-image-2") satisfies VideoModel

// Every provider is a `Provider`; the plain type's accessors are optional.
const providers: ReadonlyArray<Provider.Provider> = [Anthropic.anthropic(), OpenAI.openai(), local()]
const anyVideo = (provider: Provider.Provider) => provider.video?.("model")
const served: Provider.Provider = Google.google()
// @ts-expect-error the plain type doesn't promise any kind.
served.video("model")

// A decision or embedding model's route is only ever a built one; a hand-written `{ id }` is not a route.
const decision = OpenAI.openai().decision("gpt-6-luna")
new DecisionModel({ ...decision, compatibility: DecisionModelCompatibility.make({ mediaInput: "state" }) })
// @ts-expect-error
new DecisionModel({ id: decision.id, provider: decision.provider, route: { id: "x" } })
// @ts-expect-error
EmbeddingModel.make({ id: "m", provider: "p", route: { id: "x" } })

// A media model's route shows its name and how it runs; how it encodes requests and reaches its host stays internal.
const routeID: string = gptImage.route.id
const routeKind: "inline" | "stream" | "queued" = gptImage.route.kind
// @ts-expect-error
gptImage.route.generate
// @ts-expect-error
OpenAI.openai().transcription("gpt-4o-transcribe").route.stream
// @ts-expect-error
Google.google().video("veo-3.1-generate-preview").route.start
// @ts-expect-error
OpenAI.openai().decision("gpt-6-luna").route.generate
// @ts-expect-error
OpenAI.openai().embedding("text-embedding-3-small").route.generate
routeOf(Google.google().video("veo-3.1-generate-preview")).start satisfies VideoRoute["start"]
routeOf(OpenAI.openai().decision("gpt-6-luna")).generate satisfies DecisionModelRoute["generate"]

export { anyVideo, chat, gptImage, image, name, providers, routeID, routeKind }
