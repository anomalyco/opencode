import type { Api } from "./api.js"
import { AnthropicMessages } from "./protocols/anthropic-messages.js"
import { BedrockConverse } from "./protocols/bedrock-converse.js"
import { CohereChat } from "./protocols/cohere-chat.js"
import { Gemini } from "./protocols/gemini.js"
import { GoogleInteractions } from "./protocols/google-interactions.js"
import { MistralChat } from "./protocols/mistral-chat.js"
import { OpenAIChat } from "./protocols/openai-chat.js"
import { OpenAIEmbeddings } from "./protocols/openai-embeddings.js"
import { OpenAIImages } from "./protocols/openai-images.js"
import { OpenAIResponses } from "./protocols/openai-responses.js"
import { OpenResponses } from "./protocols/open-responses.js"
import { SystemOne } from "./protocols/system-one.js"

// Each is shown by name and kind only: how it encodes requests and reaches its host stays internal.
const chatCompletions: Api.Public<typeof OpenAIChat.api> = OpenAIChat.api
const responses: Api.Public<typeof OpenAIResponses.api> = OpenAIResponses.api
const openResponses: Api.Public<typeof OpenResponses.api> = OpenResponses.api
const messages: Api.Public<typeof AnthropicMessages.api> = AnthropicMessages.api
const gemini: Api.Public<typeof Gemini.api> = Gemini.api
const interactions: Api.Public<typeof GoogleInteractions.api> = GoogleInteractions.api
const converse: Api.Public<typeof BedrockConverse.api> = BedrockConverse.api
const cohereChat: Api.Public<typeof CohereChat.api> = CohereChat.api
const mistralChat: Api.Public<typeof MistralChat.api> = MistralChat.api
const openAIImages: Api.Public<typeof OpenAIImages.api> = OpenAIImages.api
const openAIEmbeddings: Api.Public<typeof OpenAIEmbeddings.api> = OpenAIEmbeddings.api
const systemOne: Api.Public<typeof SystemOne.api> = SystemOne.api

/**
 * The wire APIs to build a provider from: `Provider.make({ apis: { language: ChatCompletions } })`. Each is named after
 * the API it serves; `api.with({ baseURL, ... })` sets what one host changes.
 */
export {
  chatCompletions as ChatCompletions,
  responses as Responses,
  openResponses as OpenResponses,
  messages as Messages,
  gemini as Gemini,
  interactions as Interactions,
  converse as Converse,
  cohereChat as CohereChat,
  mistralChat as MistralChat,
  openAIImages as OpenAIImages,
  openAIEmbeddings as OpenAIEmbeddings,
  systemOne as SystemOne,
}
