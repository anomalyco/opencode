import { describe, expect, test } from "bun:test"
import { Effect, Stream } from "effect"
import { ai, Api, Media, MediaPart, Message } from "../src/effect.js"
import { compileRequest } from "../src/route/client.js"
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
import { googleVertex } from "../src/providers/google-vertex.js"
import { openrouter } from "../src/providers/openrouter.js"
import { xai } from "../src/providers/xai.js"
import { languageModel } from "./lib/model.js"

const DOCX = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
const on = (api: Parameters<typeof languageModel>[0]["api"]) => languageModel({ id: "m", provider: "p", api })
const customApi = Api.make({ name: "custom", kind: "language", stream: () => Stream.empty })

describe("Media.supports", () => {
  test("matches declared protocol media support and Protocol.extend inheritance", async () => {
    const promise = await import("../src/index.js")
    expect(promise.Media.supports).toBe(Media.supports)

    const vertex = googleVertex({ project: "p", location: "us-central1" })
    const cases: ReadonlyArray<readonly [string, Parameters<typeof Media.supports>[0], Record<string, boolean>]> = [
      [
        "openai-responses",
        on(OpenAIResponses.api),
        { "image/png": true, "application/pdf": true, [DOCX]: true, "audio/wav": true, "video/mp4": true },
      ],
      [
        "openai-chat",
        on(OpenAIChat.api),
        { "image/png": true, "application/pdf": true, "text/plain": false, "audio/wav": true, "video/mp4": true },
      ],
      [
        "venice-chat",
        on(VeniceChat.api),
        { "image/png": true, "application/pdf": true, "text/plain": false, "audio/wav": true, "video/mp4": true },
      ],
      [
        "open-responses",
        on(OpenResponses.api),
        { "image/png": true, "application/pdf": true, [DOCX]: true, "audio/wav": false, "video/mp4": true },
      ],
      [
        "openrouter-responses",
        openrouter({ apiKey: "k" }).model("x/y", { api: "responses" }),
        { "image/png": true, "audio/wav": false, "video/mp4": true },
      ],
      [
        "meta-responses",
        on(MetaResponses.api),
        { "image/png": true, "application/pdf": true, "audio/wav": true, "video/mp4": true },
      ],
      [
        "anthropic-messages",
        on(AnthropicMessages.api),
        {
          "image/png": true,
          "application/pdf": true,
          "text/plain": true,
          "text/csv": false,
          "audio/wav": false,
          "video/mp4": true,
        },
      ],
      [
        "gemini",
        on(Gemini.api),
        { "image/png": true, "application/pdf": true, [DOCX]: true, "audio/wav": true, "video/mp4": true },
      ],
      [
        "google-interactions",
        on(GoogleInteractions.api),
        {
          "image/png": true,
          "application/pdf": true,
          "text/csv": true,
          [DOCX]: true,
          "text/plain": false,
          "audio/wav": true,
          "video/mp4": true,
        },
      ],
      [
        "mistral-chat",
        on(MistralChat.api),
        { "image/png": true, "application/pdf": true, "text/plain": false, "audio/wav": true, "video/mp4": false },
      ],
      [
        "cohere-chat",
        on(CohereChat.api),
        { "image/png": true, "application/pdf": false, "audio/wav": false, "video/mp4": false },
      ],
      [
        "bedrock-converse",
        on(BedrockConverse.api),
        {
          "image/png": true,
          "image/svg+xml": false,
          "application/pdf": true,
          "text/markdown": true,
          "application/json": false,
          "audio/x-wav": true,
          "audio/aiff": false,
          "video/quicktime": true,
          "video/mov": false,
        },
      ],
      [
        "vertex-messages",
        vertex.model("unknown", { api: "messages" }),
        { "image/png": true, "text/plain": true, "audio/wav": false, "video/mp4": true },
      ],
      [
        "vertex-mistral",
        vertex.model("unknown", { api: "mistral-chat" }),
        { "image/png": true, "application/pdf": true, "audio/wav": true, "video/mp4": false },
      ],
      [
        "custom (undeclared)",
        on(customApi),
        { "image/png": true, "audio/wav": true, "video/mp4": true, "application/octet-stream": true, invalid: false },
      ],
    ]
    for (const [name, model, expected] of cases) {
      for (const [mime, want] of Object.entries(expected)) {
        expect(Media.supports(model, mime), `${name}: ${mime}`).toBe(want)
      }
    }
  })

  test("filters by modalities.input with MIME essence and alias normalization", () => {
    const withInput = (input: ReadonlyArray<string>) =>
      languageModel({ id: "m", provider: "p", api: OpenAIResponses.api, modalities: { input, output: ["text"] } })
    const cases: ReadonlyArray<readonly [ReadonlyArray<string>, string, boolean]> = [
      [[], "image/png", false],
      [["text"], "image/png", false],
      [["text"], "text/plain; charset=utf-8", true],
      [["text"], "application/pdf", false],
      [["text"], DOCX, true],
      [["pdf"], "APPLICATION/PDF; version=1.7", true],
      [["document"], "application/pdf", true],
      [["document"], "text/csv", true],
      [["image"], "IMAGE/PNG", true],
      [["image/jpeg"], "image/jpg", true],
      [["image/jpg"], "image/jpeg", true],
      [["image/jpeg"], "image/png", false],
      [["audio/wav"], "audio/x-wav; codecs=1", true],
      [["audio/mpeg"], "audio/mp3", true],
      [["video/quicktime"], "video/mov", true],
      [["video/x-msvideo"], "video/avi", true],
      [["image"], "not-a-mime", false],
      [["image"], "", false],
    ]
    for (const [input, mime, want] of cases) {
      expect(Media.supports(withInput(input), mime), `${JSON.stringify(input)} <- ${mime}`).toBe(want)
    }

    const grok = xai({ apiKey: "k" }).model("grok-4.6")
    expect(Media.supports(grok, "image/webp")).toBe(true)
    expect(Media.supports(grok, "image/gif")).toBe(false)
    expect(Media.supports(grok, "audio/wav")).toBe(false)
  })

  test("encoders accept parameterized MIME types that pass Media.supports", async () => {
    const cases = [
      [AnthropicMessages.api, "text/plain; charset=utf-8"],
      [AnthropicMessages.api, "application/pdf; version=1.7"],
      [BedrockConverse.api, "text/plain; charset=utf-8"],
      [BedrockConverse.api, "text/csv; charset=utf-8"],
      [BedrockConverse.api, "application/pdf; version=1.7"],
      [GoogleInteractions.api, "text/csv; charset=utf-8"],
      [GoogleInteractions.api, "application/pdf; version=1.7"],
      [OpenAIChat.api, "application/pdf; version=1.7"],
      [MistralChat.api, "application/pdf; version=1.7"],
    ] as const
    for (const [api, mime] of cases) {
      const compiled = await Effect.runPromise(
        compileRequest(
          ai.request({
            model: on(api.with({ baseURL: "https://example.test" })),
            messages: [Message.user([MediaPart.make(Media.base64("aGk=", mime), { filename: "f" })])],
          }),
        ),
      )
      expect(compiled, mime).toBeDefined()
    }
  })
})
