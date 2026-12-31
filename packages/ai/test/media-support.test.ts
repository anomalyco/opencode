import { describe, expect, test } from "bun:test"
import { Stream } from "effect"
import { Api, AssistantMessage, Media, MediaPart, Message, ToolMessage, UserMessage } from "../src/effect.js"
import { AlibabaResponses } from "../src/protocols/alibaba-responses.js"
import { AnthropicMessages } from "../src/protocols/anthropic-messages.js"
import { BedrockConverse } from "../src/protocols/bedrock-converse.js"
import { CohereChat } from "../src/protocols/cohere-chat.js"
import { Gemini } from "../src/protocols/gemini.js"
import { GoogleInteractions } from "../src/protocols/google-interactions.js"
import { MetaResponses } from "../src/protocols/meta-responses.js"
import { MistralChat } from "../src/protocols/mistral-chat.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenAIResponses } from "../src/protocols/openai-responses.js"
import { OpenResponses } from "../src/protocols/open-responses.js"
import { VeniceChat } from "../src/protocols/venice-chat.js"
import { XAIResponses } from "../src/protocols/xai-responses.js"
import { azure } from "../src/providers/azure.js"
import { openrouter } from "../src/providers/openrouter.js"
import { vercelAIGateway } from "../src/providers/vercel-ai-gateway.js"
import { languageModel } from "./lib/model.js"

const customApi = Api.make({ name: "custom", kind: "language", stream: () => Stream.empty })
const all = { image: true, document: true, audio: true, video: true } as const
const chat = { image: true, document: ["application/pdf"], audio: true, video: true } as const
const noAudio = { image: true, document: true, video: true } as const
const messages = { image: true, document: ["application/pdf", "text/plain"], video: true } as const

describe("api.media", () => {
  test("declares protocol media support accurately and forwards it through wrappers and model views", () => {
    expect(OpenAIChat.api.media).toEqual(chat)
    expect(VeniceChat.api.media).toEqual(chat)
    expect(OpenAIResponses.api.media).toEqual(all)
    expect(MetaResponses.api.media).toEqual(all)
    expect(Gemini.api.media).toEqual(all)
    expect(GoogleInteractions.api.media?.document).toContain("text/csv")
    expect(GoogleInteractions.api.media?.document).not.toContain("text/plain")

    expect(OpenResponses.api.media).toEqual(noAudio)
    expect(AlibabaResponses.api.media).toEqual(noAudio)
    expect(XAIResponses.api.media).toEqual(noAudio)
    expect(AnthropicMessages.api.media).toEqual(messages)
    expect(AnthropicMessages.compatibleApi().media).toEqual(messages)

    expect(MistralChat.api.media).toEqual({ image: true, document: ["application/pdf"], audio: true })
    expect(CohereChat.api.media).toEqual({ image: true })
    expect(BedrockConverse.api.media?.document).toContain("application/pdf")
    expect(BedrockConverse.api.media?.document).toContain("text/csv")
    expect(BedrockConverse.api.media?.image).toContain("image/png")
    expect(BedrockConverse.api.media?.image).not.toContain("image/svg+xml")
    expect(BedrockConverse.api.media?.audio).toContain("audio/mpeg")
    expect(BedrockConverse.api.media?.video).toContain("video/mp4")

    expect(customApi.media).toBeUndefined()
    expect(languageModel({ id: "m", provider: "p", api: customApi }).api.media).toBeUndefined()
    expect(languageModel({ id: "m", provider: "p", api: CohereChat.api }).api.media).toEqual({ image: true })

    expect(azure({ resourceName: "demo", apiKey: "k" }).model("gpt-5", { api: "responses" }).api.media).toEqual(all)
    expect(openrouter({ apiKey: "k" }).model("x/y", { api: "responses" }).api.media).toEqual(noAudio)
    expect(vercelAIGateway({ apiKey: "k" }).model("x/y", { api: "messages" }).api.media).toEqual(messages)
  })
})

describe("Media.supports", () => {
  test("normalizes MIME essence and checks both api.media and modalities.input", async () => {
    const xai = languageModel({
      id: "grok",
      provider: "xai",
      api: XAIResponses.api,
      modalities: { input: ["text", "image/jpeg", "image/png", "image/webp", "application/pdf"], output: ["text"] },
    })
    expect(Media.supports(xai, "image/png")).toBe(true)
    expect(Media.supports(xai, " IMAGE/PNG ; charset=binary ")).toBe(true)
    expect(Media.supports(xai, "image/gif")).toBe(false)
    expect(Media.supports(xai, "application/pdf")).toBe(true)
    expect(Media.supports(xai, "video/mp4")).toBe(false)
    expect(Media.supports(xai, "not-a-mime")).toBe(false)
    const promiseEntry = await import("../src/index.js")
    expect(promiseEntry.Media.supports(xai, "image/png")).toBe(true)
  })

  test("handles broad modality entries and intersects with protocol support", () => {
    const anthropic = languageModel({
      id: "claude",
      provider: "anthropic",
      api: AnthropicMessages.api,
      modalities: { input: ["text", "image", "pdf", "audio"], output: ["text"] },
    })
    expect(Media.supports(anthropic, "image/gif")).toBe(true)
    expect(Media.supports(anthropic, "application/pdf")).toBe(true)
    expect(Media.supports(anthropic, "audio/wav")).toBe(false)
    expect(Media.supports(anthropic, "video/mp4")).toBe(false)

    const bedrock = languageModel({ id: "nova", provider: "amazon-bedrock", api: BedrockConverse.api })
    expect(Media.supports(bedrock, "image/webp")).toBe(true)
    expect(Media.supports(bedrock, "image/svg+xml")).toBe(false)
    expect(Media.supports(bedrock, "audio/wav; codecs=1")).toBe(true)
    expect(Media.supports(bedrock, "audio/aiff")).toBe(false)
    expect(Media.supports(bedrock, "video/x-msvideo")).toBe(false)
  })

  test("treats undeclared api.media and modalities as permissive", () => {
    const custom = languageModel({ id: "c", provider: "p", api: customApi })
    expect(Media.supports(custom, "image/png")).toBe(true)
    expect(Media.supports(custom, "audio/wav")).toBe(true)
    expect(Media.supports(custom, "application/pdf")).toBe(true)
    expect(Media.supports(custom, "video/mp4")).toBe(true)
    expect(Media.supports(custom, "text/plain")).toBe(true)

    const unknownOnCohere = languageModel({ id: "c", provider: "cohere", api: CohereChat.api })
    expect(Media.supports(unknownOnCohere, "image/png")).toBe(true)
    expect(Media.supports(unknownOnCohere, "application/pdf")).toBe(false)
  })
  test("preserves non-PDF documents supported by protocols and stays permissive on custom APIs", () => {
    const docx = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    const bedrock = languageModel({
      id: "amazon.nova-lite-v1:0",
      provider: "amazon-bedrock",
      api: BedrockConverse.api,
      modalities: {
        input: ["text", "image/jpeg", "application/pdf", "text/csv", "text/plain", "text/html", "text/markdown"],
        output: ["text"],
      },
    })
    expect(Media.supports(bedrock, "text/plain")).toBe(true)
    expect(Media.supports(bedrock, "text/csv")).toBe(true)
    expect(Media.supports(bedrock, docx)).toBe(true)
    expect(Media.supports(bedrock, "application/octet-stream")).toBe(false)

    const anthropic = languageModel({
      id: "claude",
      provider: "anthropic",
      api: AnthropicMessages.api,
      modalities: { input: ["text", "image/png", "application/pdf"], output: ["text"] },
    })
    expect(Media.supports(anthropic, "text/plain")).toBe(true)
    expect(Media.supports(anthropic, "text/csv")).toBe(false)
    expect(Media.supports(anthropic, docx)).toBe(false)

    const interactions = languageModel({
      id: "gemini-2.5-pro",
      provider: "google",
      api: GoogleInteractions.api,
      modalities: { input: ["text", "image/png", "application/pdf"], output: ["text"] },
    })
    expect(Media.supports(interactions, "text/csv")).toBe(true)
    expect(Media.supports(interactions, docx)).toBe(true)
    expect(Media.supports(interactions, "text/plain")).toBe(false)
    expect(Media.supports(interactions, "application/octet-stream")).toBe(false)

    const responses = languageModel({
      id: "gpt",
      provider: "openai",
      api: OpenAIResponses.api,
      modalities: { input: ["text", "application/pdf"], output: ["text"] },
    })
    expect(Media.supports(responses, "text/plain")).toBe(true)
    expect(Media.supports(responses, "text/csv")).toBe(true)
    expect(Media.supports(responses, docx)).toBe(true)

    const chat = languageModel({
      id: "gpt",
      provider: "openai",
      api: OpenAIChat.api,
      modalities: { input: ["text", "application/pdf"], output: ["text"] },
    })
    expect(Media.supports(chat, "application/pdf")).toBe(true)
    expect(Media.supports(chat, "text/plain")).toBe(false)
    expect(Media.supports(chat, "application/octet-stream")).toBe(false)

    const custom = languageModel({ id: "c", provider: "p", api: customApi })
    expect(Media.supports(custom, "text/plain")).toBe(true)
    expect(Media.supports(custom, docx)).toBe(true)
    expect(Media.supports(custom, "application/octet-stream")).toBe(true)
  })

  test("normalizes MIME aliases on both sides of modalities.input while keeping protocol allowlists exact", () => {
    const gemini = languageModel({
      id: "gemini-2.5-pro",
      provider: "google",
      api: Gemini.api,
      modalities: {
        input: ["text", "image/jpeg", "audio/wav", "audio/mp3", "audio/m4a", "video/mov", "video/avi", "video/wmv"],
        output: ["text"],
      },
    })
    expect(Media.supports(gemini, "video/quicktime")).toBe(true)
    expect(Media.supports(gemini, "video/x-msvideo")).toBe(true)
    expect(Media.supports(gemini, "video/x-ms-wmv")).toBe(true)
    expect(Media.supports(gemini, "audio/x-wav")).toBe(true)
    expect(Media.supports(gemini, "audio/mpeg")).toBe(true)
    expect(Media.supports(gemini, "audio/mp4")).toBe(true)
    expect(Media.supports(gemini, "image/jpg")).toBe(true)
    expect(Media.supports(gemini, "image/gif")).toBe(false)

    // Bedrock's encoder checks exact MIME keys: it accepts image/jpg and audio/x-wav, but rejects video/mov.
    const bedrock = languageModel({
      id: "nova",
      provider: "amazon-bedrock",
      api: BedrockConverse.api,
      modalities: { input: ["text", "image/jpeg", "audio/wav", "video/quicktime"], output: ["text"] },
    })
    expect(Media.supports(bedrock, "image/jpg")).toBe(true)
    expect(Media.supports(bedrock, "audio/x-wav")).toBe(true)
    expect(Media.supports(bedrock, "video/mov")).toBe(false)
  })
  test("encoders accept parameterized MIME types that pass Media.supports", async () => {
    const { Effect } = await import("effect")
    const { ai } = await import("../src/effect.js")
    const { compileRequest } = await import("../src/route/client.js")
    const encode = (
      api:
        | typeof OpenAIChat.api
        | typeof AnthropicMessages.api
        | typeof BedrockConverse.api
        | typeof GoogleInteractions.api
        | typeof MistralChat.api,
      mime: string,
    ) =>
      Effect.runPromise(
        compileRequest(
          ai.request({
            model: languageModel({ id: "m", provider: "p", api: api.with({ baseURL: "https://example.test" }) }),
            messages: [Message.user([MediaPart.make(Media.base64("aGk=", mime), { filename: "f" })])],
          }),
        ),
      )

    await expect(encode(AnthropicMessages.api, "text/plain; charset=utf-8")).resolves.toBeDefined()
    await expect(encode(AnthropicMessages.api, "application/pdf; version=1.7")).resolves.toBeDefined()
    await expect(encode(BedrockConverse.api, "text/plain; charset=utf-8")).resolves.toBeDefined()
    await expect(encode(BedrockConverse.api, "text/csv; charset=utf-8")).resolves.toBeDefined()
    await expect(encode(BedrockConverse.api, "application/pdf; version=1.7")).resolves.toBeDefined()
    await expect(encode(GoogleInteractions.api, "text/csv; charset=utf-8")).resolves.toBeDefined()
    await expect(encode(GoogleInteractions.api, "application/pdf; version=1.7")).resolves.toBeDefined()
    await expect(encode(OpenAIChat.api, "application/pdf; version=1.7")).resolves.toBeDefined()
    await expect(encode(MistralChat.api, "application/pdf; version=1.7")).resolves.toBeDefined()
  })
})

describe("Media.replaceUnsupported", () => {
  const model = languageModel({
    id: "m",
    provider: "p",
    api: OpenAIChat.api,
    modalities: { input: ["text", "image/png"], output: ["text"] },
  })

  test("returns the exact same references when nothing is replaced", async () => {
    const messages = [
      Message.system("sys"),
      Message.user([{ type: "text", text: "hi" }, MediaPart.make(Media.base64("AQID", "image/png"))]),
      Message.tool({
        id: "c1",
        name: "read",
        result: { type: "content", value: [{ type: "file", uri: "data:image/png;base64,AQID", mime: "image/png" }] },
      }),
    ]
    expect(Media.replaceUnsupported(messages, model)).toBe(messages)
    const promiseEntry = await import("../src/index.js")
    expect(promiseEntry.Media.replaceUnsupported(messages, model)).toBe(messages)
  })

  test("replaces unsupported user, assistant, and tool media while sharing unchanged siblings", () => {
    const kept = Message.user("keep me")
    const png = MediaPart.make(Media.base64("AQID", "image/png"))
    const user = Message.user([png, MediaPart.make(Media.base64("AQID", "image/gif"), { filename: "cat.gif" })])
    const assistant = Message.assistant([
      MediaPart.make(Media.base64("AQID", "audio/wav")),
      {
        type: "tool-result",
        id: "c0",
        name: "fetch",
        result: {
          type: "content",
          value: [
            { type: "text", text: "ok" },
            { type: "file", uri: "data:application/pdf;base64,JVBERg==", mime: "application/pdf", name: "doc.pdf" },
          ],
        },
      },
    ])
    const tool = Message.tool({
      id: "c1",
      name: "read",
      result: {
        type: "content",
        value: [
          { type: "file", uri: "data:image/png;base64,AQID", mime: "image/png" },
          { type: "file", uri: "data:video/mp4;base64,AQID", mime: "video/mp4", name: "clip.mp4" },
        ],
      },
    })

    const out = Media.replaceUnsupported([kept, user, assistant, tool], model)
    expect(out[0]).toBe(kept)
    expect(out[1]).toBeInstanceOf(UserMessage)
    expect(out[0].content).toBe(kept.content)
    expect(out[1].content[0]).toEqual(user.content[0])
    expect(out[1].content[0].type === "media" && out[1].content[0].media).toBe(png.media)
    expect(out[1].content[1]).toEqual({ type: "text", text: "[Unsupported image/gif omitted]" })
    expect(out[2]).toBeInstanceOf(AssistantMessage)
    expect(out[2].content[0]).toEqual({ type: "text", text: "[Unsupported audio/wav omitted]" })
    expect(out[2].content[1]).toMatchObject({
      type: "tool-result",
      result: {
        type: "content",
        value: [
          { type: "text", text: "ok" },
          { type: "text", text: "[Unsupported application/pdf omitted]" },
        ],
      },
    })
    expect(out[3]).toBeInstanceOf(ToolMessage)
    expect(out[3].content[0]).toMatchObject({
      result: {
        type: "content",
        value: [
          { type: "file", uri: "data:image/png;base64,AQID", mime: "image/png" },
          { type: "text", text: "[Unsupported video/mp4 omitted]" },
        ],
      },
    })

    const custom = Media.replaceUnsupported([user], model, (info) => `dropped:${info.filename}:${info.mediaType}`)
    expect(custom[0].content[1]).toEqual({ type: "text", text: "dropped:cat.gif:image/gif" })
  })
})
