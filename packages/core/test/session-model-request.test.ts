import { describe, expect, test } from "bun:test"
import {
  ai,
  type LanguageModel,
  Message,
  ToolMessage,
  ToolResultPart,
  Media,
  UserMessage,
  TextPart,
} from "@opencode/ai/effect"
import { AmazonBedrock } from "@opencode/ai/providers/amazon-bedrock"
import { Cohere } from "@opencode/ai/providers/cohere"
import { Mistral } from "@opencode/ai/providers/mistral"
import { OpenAI } from "@opencode/ai/providers/openai"
import { compileRequest } from "@opencode/ai/testing"
import { Effect, Exit } from "effect"
import FastCheck from "fast-check"
import { boundImages, boundVideos, mediaBytes, unsupportedParts } from "@opencode/core/session/model-request"

const capabilities = (input: string[]) => ({ tools: true, input, output: ["text"] })

describe("SessionModelRequest.unsupportedParts", () => {
  test("replaces unsupported user media with a visible error", () => {
    const messages = unsupportedParts(
      [
        Message.user([
          TextPart.make("Describe these files"),
          { type: "media", media: Media.base64("aGVsbG8=", "image/png"), filename: "logo.png" },
          { type: "media", media: Media.base64("JVBERg==", "application/pdf"), filename: "document.pdf" },
        ]),
      ],
      capabilities(["text"]),
    )

    expect(messages[0]?.content).toEqual([
      TextPart.make("Describe these files"),
      TextPart.make('ERROR: Cannot read "logo.png" (this model does not support image input). Inform the user.'),
      TextPart.make('ERROR: Cannot read "document.pdf" (this model does not support pdf input). Inform the user.'),
    ])
  })

  test("replaces unsupported media nested in tool results", () => {
    const messages = unsupportedParts(
      [
        Message.tool(
          ToolResultPart.make({
            id: "call_1",
            name: "read",
            result: {
              type: "content",
              value: [
                { type: "text", text: "Image read successfully" },
                { type: "file", uri: "data:image/png;base64,aGVsbG8=", mime: "image/png", name: "logo.png" },
              ],
            },
          }),
        ),
      ],
      capabilities(["text"]),
    )

    expect(messages[0]?.content[0]).toMatchObject({
      type: "tool-result",
      result: {
        type: "content",
        value: [
          { type: "text", text: "Image read successfully" },
          {
            type: "text",
            text: 'ERROR: Cannot read "logo.png" (this model does not support image input). Inform the user.',
          },
        ],
      },
    })
  })

  test("classifies stored media by its bare type, ignoring case and parameters", () => {
    const messages = unsupportedParts(
      [
        Message.tool(
          ToolResultPart.make({
            id: "call_1",
            name: "docs_read",
            result: {
              type: "content",
              value: [
                { type: "file", uri: "data:IMAGE/PNG;base64,aGVsbG8=", mime: "IMAGE/PNG", name: "chart.png" },
                {
                  type: "file",
                  uri: "data:application/pdf;name=Report.PDF;base64,JVBERg==",
                  mime: "application/pdf;name=Report.PDF",
                  name: "Report.PDF",
                },
              ],
            },
          }),
        ),
      ],
      capabilities(["text"]),
    )

    expect(messages[0]?.content[0]).toMatchObject({
      result: {
        type: "content",
        value: [
          {
            type: "text",
            text: 'ERROR: Cannot read "chart.png" (this model does not support image input). Inform the user.',
          },
          {
            type: "text",
            text: 'ERROR: Cannot read "Report.PDF" (this model does not support pdf input). Inform the user.',
          },
        ],
      },
    })
  })

  test("replaces images xAI cannot decode and keeps png, jpeg and webp", () => {
    const image = (mime: string, name: string) => ({
      type: "media" as const,
      media: Media.base64("aGVsbG8=", mime),
      filename: name,
    })
    const user = [image("image/png", "a.png"), image("image/jpeg", "b.jpg"), image("image/webp", "c.webp")]
    const messages = [
      Message.user([...user, image("image/gif", "d.gif")]),
      Message.tool(
        ToolResultPart.make({
          id: "call_1",
          name: "read",
          result: {
            type: "content",
            value: [
              { type: "text", text: "Image read successfully" },
              { type: "file", uri: "data:image/gif;base64,R0lGODlh", mime: "image/gif", name: "e.gif" },
            ],
          },
        }),
      ),
    ]
    const xai = { provider: "xai", api: { name: "xai-responses" } }
    const result = unsupportedParts(messages, capabilities(["text", "image"]), xai)

    expect(result[0]?.content).toEqual([
      ...user,
      TextPart.make('ERROR: Cannot read "d.gif" (this model does not support image/gif input). Inform the user.'),
    ])
    expect(result[1]?.content[0]).toMatchObject({
      type: "tool-result",
      result: {
        type: "content",
        value: [
          { type: "text", text: "Image read successfully" },
          {
            type: "text",
            text: 'ERROR: Cannot read "e.gif" (this model does not support image/gif input). Inform the user.',
          },
        ],
      },
    })
    const openai = { provider: "openai", api: { name: "openai-responses" } }
    expect(unsupportedParts(messages, capabilities(["text", "image"]), openai)).toEqual(messages)
  })

  test("degrades a video exactly when the model cannot take it, whatever the catalog says", async () => {
    const model = FastCheck.constantFrom<LanguageModel>(
      Mistral.mistral({ apiKey: "fixture" }).model("mistral-large-latest"),
      Cohere.cohere({ apiKey: "fixture" }).model("command-a-03-2025"),
      AmazonBedrock.amazonBedrock({ baseURL: "https://bedrock.test", apiKey: "fixture" }).model("amazon.nova-pro-v1:0"),
      OpenAI.openai({ apiKey: "fixture" }).model("gpt-5"),
    )
    const mime = FastCheck.constantFrom("video/mp4", "video/quicktime", "video/webm", "VIDEO/MP4")
    const property = async (model: LanguageModel, mime: string, catalog: boolean) => {
      const data = "AAAAGGZ0eXBtcDQy"
      const request = (messages: Message[]) => compileRequest(ai.request({ model, messages }))
      const messages = [Message.user([TextPart.make("Watch this"), { type: "media", media: Media.base64(data, mime) }])]
      const raw = await Effect.runPromiseExit(request(messages))
      // The model takes what is left, and that holds the video whenever its catalog entry and its protocol take it.
      const shaped = unsupportedParts(messages, capabilities(catalog ? ["video"] : []), model)
      const sent = await Effect.runPromise(request(shaped))
      expect(JSON.stringify(sent.body).includes(data)).toBe(catalog && Exit.isSuccess(raw))
    }
    await FastCheck.assert(FastCheck.asyncProperty(model, mime, FastCheck.boolean(), property), { numRuns: 100 })
  })

  test("returns the same messages when nothing is unsupported", () => {
    const messages = [
      Message.user([TextPart.make("hi"), { type: "media", media: Media.base64("aGVsbG8=", "image/png") }]),
      Message.assistant("hello"),
      Message.tool(
        ToolResultPart.make({
          id: "call_1",
          name: "read",
          result: {
            type: "content",
            value: [{ type: "file", uri: "data:image/png;base64,aGVsbG8=", mime: "image/png", name: "logo.png" }],
          },
        }),
      ),
    ]
    const result = unsupportedParts(messages, capabilities(["text", "image"]))
    expect(result).toHaveLength(messages.length)
    result.forEach((message, index) => expect(message).toBe(messages[index]))
  })

  test("rebuilds only messages with unsupported media", () => {
    const text = Message.user("plain")
    const supported = Message.tool(
      ToolResultPart.make({
        id: "call_1",
        name: "read",
        result: { type: "content", value: [{ type: "text", text: "no files" }] },
      }),
    )
    const tool = ToolResultPart.make({
      id: "call_2",
      name: "read",
      result: {
        type: "content",
        value: [
          { type: "text", text: "Read" },
          { type: "file", uri: "data:application/pdf;base64,JVBERg==", mime: "application/pdf" },
        ],
      },
    })
    const untouched = ToolResultPart.make({ id: "call_3", name: "read", result: "done" })
    const unsupported = Message.make({ role: "tool", content: [tool, untouched] })
    const result = unsupportedParts([text, supported, unsupported], capabilities(["text"]))

    expect(result[0]).toBe(text)
    expect(result[1]).toBe(supported)
    expect(result[2]).not.toBe(unsupported)
    expect(result[2]).toBeInstanceOf(ToolMessage)
    expect(result[2]?.content[1]).toEqual(untouched)
    expect(result[2]?.content[0]).toMatchObject({
      type: "tool-result",
      result: {
        type: "content",
        value: [
          { type: "text", text: "Read" },
          { type: "text", text: "ERROR: Cannot read pdf (this model does not support pdf input). Inform the user." },
        ],
      },
    })
    expect(tool.result).toMatchObject({
      type: "content",
      value: [
        { type: "text", text: "Read" },
        { type: "file", mime: "application/pdf" },
      ],
    })
  })
})

describe("SessionModelRequest.boundImages", () => {
  test("preserves images below the trigger", () => {
    const messages = [Message.user({ type: "media", media: Media.base64("aGVsbG8=", "image/png") })]
    expect(boundImages(messages)).toBe(messages)
  })

  test("replaces oldest images until the retained payload reaches the target", () => {
    const image = "a".repeat(9 * 1024 * 1024)
    const text = Message.user("plain")
    const third = Message.user({ type: "media", media: Media.base64(image, "image/png"), filename: "third.png" })
    const messages = [
      Message.user({ type: "media", media: Media.base64(image, "image/png"), filename: "first.png" }),
      text,
      Message.user({ type: "media", media: Media.base64(image, "image/png"), filename: "second.png" }),
      third,
    ]
    const result = boundImages(messages)

    expect(result[0]).toBeInstanceOf(UserMessage)
    expect(result[0]?.content).toEqual([{ type: "text" as const, text: expect.stringContaining("image was removed") }])
    expect(result[1]).toBe(text)
    expect(result[2]).not.toBe(messages[2])
    expect(result[2]?.content[0]).toMatchObject({ type: "text" })
    expect(result[3]).toBe(third)
  })

  test("keeps the replaced prefix stable as new images arrive, so the prompt cache survives", () => {
    const image = (name: string) =>
      Message.user({ type: "media", media: Media.base64("a".repeat(3 * 1024 * 1024), "image/png"), filename: name })
    const removed = (messages: ReturnType<typeof boundImages>) =>
      messages.filter((message) => message.content[0]?.type === "text").length
    const history = Array.from({ length: 9 }, (_, i) => image(`${i}.png`))

    // 27 MiB passes the 25 MiB trigger: the oldest four go, leaving 15 MiB.
    expect(removed(boundImages(history))).toBe(4)
    // Each later image used to move the cut by one; now the cut holds until the kept payload passes the trigger again.
    expect(removed(boundImages([...history, image("9.png")]))).toBe(4)
    expect(removed(boundImages([...history, image("9.png"), image("10.png"), image("11.png")]))).toBe(4)
    expect(removed(boundImages([...history, ...Array.from({ length: 4 }, (_, i) => image(`${9 + i}.png`))]))).toBe(8)
  })

  test("replaces images nested in tool results", () => {
    const image = "a".repeat(13 * 1024 * 1024)
    const result = boundImages([
      Message.tool(
        ToolResultPart.make({
          id: "call_1",
          name: "read",
          result: {
            type: "content",
            value: [
              { type: "file", uri: `data:image/png;base64,${image}`, mime: "image/png", name: "first.png" },
              { type: "file", uri: `data:image/png;base64,${image}`, mime: "image/png", name: "second.png" },
            ],
          },
        }),
      ),
    ])

    expect(result[0]?.content[0]).toMatchObject({
      type: "tool-result",
      result: {
        type: "content",
        value: [{ type: "text" }, { type: "file", name: "second.png" }],
      },
    })
  })
})

describe("SessionModelRequest.boundVideos", () => {
  const cap = 18 * 1024 * 1024
  const payload = "a".repeat(cap + 1) // Slices of one string: the bounds read only their length.
  const isVideo = (mime: string) => mime.toLowerCase().startsWith("video/")
  const size = FastCheck.oneof(FastCheck.nat(64), FastCheck.constantFrom(cap, cap + 1))
  const file = FastCheck.oneof(
    FastCheck.tuple(FastCheck.constantFrom("video/mp4", "Video/WebM"), size),
    FastCheck.constant(["image/png", 8] as const),
  ).map(([mime, size]) => ({ type: "file" as const, mime, uri: payload.slice(0, size) }))
  const text = FastCheck.constant(TextPart.make("hi"))
  const media = file.map((file) => ({ type: "media" as const, media: Media.base64(file.uri, file.mime) }))
  const history = FastCheck.array(
    FastCheck.oneof(
      FastCheck.array(FastCheck.oneof(media, text), { maxLength: 3 }).map(Message.user),
      FastCheck.array(file, { maxLength: 2 }).map((value) =>
        Message.tool({ id: "call", name: "read", result: { type: "content", value } }),
      ),
    ),
    { maxLength: 6 },
  )
  // The request's texts and each media's type and size, in order, tool results' included.
  const view = (messages: ReadonlyArray<Message>) =>
    messages.flatMap((message) =>
      message.content.flatMap((part) => {
        if (part.type === "text") return [part.text]
        if (part.type === "media") return [[part.media.mediaType, mediaBytes(part.media)] as const]
        if (part.type !== "tool-result" || part.result.type !== "content") return []
        return part.result.value.map((item) =>
          item.type === "text" ? item.text : ([item.mime, item.uri.length] as const),
        )
      }),
    )

  test("keeps only the newest video, if it fits, and leaves everything else, image budget included, as it was", () => {
    const property = (messages: ReadonlyArray<Message>) => {
      const before = view(messages)
      const newest = before.findLastIndex((item) => typeof item !== "string" && isVideo(item[0]))
      const expected = before.map((item, index) =>
        typeof item === "string" || !isVideo(item[0]) || (index === newest && item[1] <= cap)
          ? item
          : expect.stringContaining(index === newest ? "too large to send" : "This video was removed"),
      )
      const bounded = boundVideos(messages)
      expect(view(bounded)).toEqual(expected)
      expect(boundVideos(bounded)).toEqual(bounded)
      expect(boundImages(messages)).toBe(messages)
    }
    FastCheck.assert(FastCheck.property(history, property), { numRuns: 300 })
  })
})
