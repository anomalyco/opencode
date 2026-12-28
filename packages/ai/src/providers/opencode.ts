import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { Gemini } from "../protocols/gemini.js"
import { GoogleImages } from "../protocols/google-images.js"
import { GoogleInteractions } from "../protocols/google-interactions.js"
import { GoogleInteractionsImages } from "../protocols/google-interactions-images.js"
import { GoogleInteractionsVideo } from "../protocols/google-interactions-video.js"
import { MetaVideo } from "../protocols/meta-video.js"
import { MiniMaxVideo } from "../protocols/minimax-video.js"
import { MistralChat } from "../protocols/mistral-chat.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIDecisions, type OptionsInput as OpenAIDecisionOptions } from "../protocols/openai-decisions.js"
import { OpenAIEmbeddings, type OptionsInput as OpenAIEmbeddingOptions } from "../protocols/openai-embeddings.js"
import { OpenAIImages, openRouterSizing } from "../protocols/openai-images.js"
import { OpenAIResponses } from "../protocols/openai-responses.js"
import { OpenAISpeech } from "../protocols/openai-speech.js"
import { OpenAITranscription } from "../protocols/openai-transcription.js"
import { OpenRouterVideo } from "../protocols/openrouter-video.js"
import { SeedanceVideo } from "../protocols/seedance-video.js"
import { SystemOne } from "../protocols/system-one.js"
import { XAIImages } from "../protocols/xai-images.js"
import { XAIVideo } from "../protocols/xai-video.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { mergeRequestOptions } from "../schema/index.js"
import catalog from "./catalog/opencode.json" with { type: "json" }
import { statelessResponses } from "./open-responses-options.js"
import { openAIDefaultOptions, type OpenAINativeOptionsInput } from "./openai-options.js"

const env = "OPENCODE_API_KEY"
const anthropic = {
  baseURL: "https://opencode.ai/inference/anthropic/v1",
  auth: Provider.apiKey(env, { header: "x-api-key" }),
}
const google = {
  baseURL: "https://opencode.ai/inference/google/v1beta",
  auth: Provider.apiKey(env, { header: "x-goog-api-key" }),
}
const xai = { baseURL: "https://opencode.ai/inference/xai/v1" }
const openrouter = { baseURL: "https://opencode.ai/inference/openrouter/api/v1" }

/**
 * OpenCode's pay-as-you-go API. Each format is served under its own path with the auth header and `native`
 * metadata key of the provider it follows. A bundled model uses the API models.dev recommends for it; any other model uses Chat
 * Completions unless `{ api }` picks another.
 */
export const opencode = Provider.make({
  id: "opencode",
  name: "OpenCode",
  baseURL: "https://opencode.ai/inference/openai/v1",
  auth: Provider.apiKey(env),
  catalog,
  apis: {
    language: [
      OpenAIChat.compatibleApi.with<OpenAINativeOptionsInput>({}),
      AnthropicMessages.api.with<AnthropicMessages.NativeOptionsInput>({ ...anthropic, metadataKey: "anthropic" }),
      OpenAIResponses.api.with<OpenAINativeOptionsInput>({
        metadataKey: "openai",
        options: (modelID) => mergeRequestOptions(statelessResponses, { native: openAIDefaultOptions(modelID) }),
      }),
      Gemini.api.with<Gemini.NativeOptionsInput>({ ...google, metadataKey: "google" }),
      GoogleInteractions.api.with<GoogleInteractions.NativeOptionsInput>({ ...google, metadataKey: "google" }),
      MistralChat.api.with<MistralChat.NativeOptionsInput>({ metadataKey: "mistral" }),
    ],
    image: [
      OpenAIImages.api,
      GoogleImages.api.with(google),
      GoogleInteractionsImages.api.with({ ...google, metadataKey: "google" }),
      XAIImages.api.with(xai),
      OpenAIImages.variant({ name: "openrouter-images", sizing: openRouterSizing, imageInput: "references" }).with(
        openrouter,
      ),
      OpenAIImages.variant({ name: "minimax-openai-images" }).with({
        baseURL: "https://opencode.ai/inference/minimax/v1",
      }),
    ],
    video: [
      GoogleInteractionsVideo.api.with(google),
      XAIVideo.api.with(xai),
      MiniMaxVideo.api.with({ baseURL: "https://opencode.ai/inference/minimax" }),
      SeedanceVideo.api.with({ baseURL: "https://opencode.ai/inference/byteplus/api/v3" }),
      MetaVideo.api.with({ baseURL: "https://opencode.ai/inference/meta/v1" }),
      OpenRouterVideo.api.with(openrouter),
    ],
    transcription: OpenAITranscription.api,
    // Every speech model, whoever makes it, speaks OpenAI's speech API at OpenCode's inference, which also takes a
    // `language` that OpenAI's own rejects.
    speech: { ...OpenAISpeech.api, protocol: { ...OpenAISpeech.protocol, unsupported: [] } },
    embedding: OpenAIEmbeddings.api.with<OpenAIEmbeddingOptions>({}),
    decision: [
      // TypeSafe's image opt-in header; text-only requests are unchanged with it.
      SystemOne.api.with({
        baseURL: "https://opencode.ai/inference/systemone/v1",
        headers: { "TypeSafe-Danger-Zone-Images": "true" },
      }),
      OpenAIDecisions.api.with<OpenAIDecisionOptions>({}),
    ],
  },
})

export type Settings = Provider.SettingsOf<typeof opencode>

/**
 * Resolves `modelID` through `opencode(settings).model(modelID)` so bundled OpenCode models select their API,
 * endpoint, and auth header from the bundled catalog; any other ID defaults to Chat Completions.
 */
type Built = ReturnType<typeof opencode>
type LanguageID = Built["model"] extends {
  (modelID: infer ID extends string): unknown
  (modelID: string, definition: Provider.Definition): unknown
}
  ? ID
  : string

export const model = <const ID extends LanguageID>(
  modelID: ID,
  settings?: Settings & ProviderPackage.Settings,
): Built extends { readonly model: (id: ID) => infer M } ? M : never =>
  opencode(settings as Settings).model(modelID) as never

export * as OpenCode from "./opencode.js"
