import { describe, expect, test } from "bun:test"
import { Message, ToolMessage, ToolResultPart, Media, UserMessage, TextPart } from "@opencode/ai/effect"
import { boundMedia, unsupportedParts } from "@opencode/core/session/model-request"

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
    const result = unsupportedParts(messages, capabilities(["text", "image"]), "xai")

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
    expect(unsupportedParts(messages, capabilities(["text", "image"]), "openai")).toEqual(messages)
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

describe("SessionModelRequest.unsupportedParts audio and video", () => {
  const clips = [
    Message.user([
      { type: "media", media: Media.base64("AAAA", "audio/wav"), filename: "clip.wav" },
      { type: "media", media: Media.base64("AAAA", "video/mp4"), filename: "clip.mp4" },
    ]),
  ]
  const accepts = capabilities(["text", "audio", "video"])

  test("carries audio and video on protocols whose wire format has them", () => {
    expect(unsupportedParts(clips, accepts, "google", "generate-content")).toEqual(clips)
    expect(unsupportedParts(clips, accepts, "llama.cpp", "chat-completions")).toEqual(clips)
  })

  test("keeps video but refuses audio on the Responses protocol", () => {
    // Responses carries video as `input_video` but has no audio input format.
    expect(unsupportedParts(clips, accepts, "openai", "responses")[0]?.content).toEqual([
      TextPart.make('ERROR: Cannot read "clip.wav" (this model does not support audio input). Inform the user.'),
      clips[0]!.content[1],
    ])
  })

  test("refuses audio and video on protocols that cannot carry them, even when the model lists them", () => {
    expect(unsupportedParts(clips, accepts, "anthropic", "messages")[0]?.content).toEqual([
      TextPart.make('ERROR: Cannot read "clip.wav" (this model does not support audio input). Inform the user.'),
      TextPart.make('ERROR: Cannot read "clip.mp4" (this model does not support video input). Inform the user.'),
    ])
  })

  test("refuses audio and video the model does not list, on any protocol", () => {
    expect(unsupportedParts(clips, capabilities(["text", "image"]), "llama.cpp", "chat-completions")[0]?.content).toEqual(
      [
        TextPart.make('ERROR: Cannot read "clip.wav" (this model does not support audio input). Inform the user.'),
        TextPart.make('ERROR: Cannot read "clip.mp4" (this model does not support video input). Inform the user.'),
      ],
    )
  })
})

describe("SessionModelRequest.boundMedia", () => {
  test("preserves images below the trigger", () => {
    const messages = [Message.user({ type: "media", media: Media.base64("aGVsbG8=", "image/png") })]
    expect(boundMedia(messages)).toBe(messages)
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
    const result = boundMedia(messages)

    expect(result[0]).toBeInstanceOf(UserMessage)
    expect(result[0]?.content).toEqual([{ type: "text", text: expect.stringContaining("image was removed") }])
    expect(result[1]).toBe(text)
    expect(result[2]).not.toBe(messages[2])
    expect(result[2]?.content[0]).toMatchObject({ type: "text" })
    expect(result[3]).toBe(third)
  })

  test("keeps the replaced prefix stable as new images arrive, so the prompt cache survives", () => {
    const image = (name: string) =>
      Message.user({ type: "media", media: Media.base64("a".repeat(3 * 1024 * 1024), "image/png"), filename: name })
    const removed = (messages: ReturnType<typeof boundMedia>) =>
      messages.filter((message) => message.content[0]?.type === "text").length
    const history = Array.from({ length: 9 }, (_, i) => image(`${i}.png`))

    // 27 MiB passes the 25 MiB trigger: the oldest four go, leaving 15 MiB.
    expect(removed(boundMedia(history))).toBe(4)
    // Each later image used to move the cut by one; now the cut holds until the kept payload passes the trigger again.
    expect(removed(boundMedia([...history, image("9.png")]))).toBe(4)
    expect(removed(boundMedia([...history, image("9.png"), image("10.png"), image("11.png")]))).toBe(4)
    expect(removed(boundMedia([...history, ...Array.from({ length: 4 }, (_, i) => image(`${9 + i}.png`))]))).toBe(8)
  })

  test("keeps the newest audio and video and asks the model to read older ones again", () => {
    const clip = (name: string, mime: string) =>
      Message.tool(
        ToolResultPart.make({
          id: name,
          name: "read",
          result: { type: "content", value: [{ type: "file", uri: `data:${mime};base64,AAAA`, mime, name }] },
        }),
      )
    const image = Message.user({ type: "media", media: Media.base64("aGVsbG8=", "image/png"), filename: "logo.png" })
    const history = [clip("a.wav", "audio/wav"), image, clip("b.mp4", "video/mp4"), clip("c.wav", "audio/wav")]

    expect(boundMedia([...history, clip("d.mp4", "video/mp4")])).toEqual([...history, clip("d.mp4", "video/mp4")])
    const result = boundMedia([...history, clip("d.mp4", "video/mp4"), clip("e.wav", "audio/wav")])
    expect(result[1]).toBe(image)
    expect(result.flatMap((message): ReadonlyArray<unknown> => message.content)).toMatchObject([
      { result: { value: [{ type: "text", text: expect.stringContaining("This audio was removed") }] } },
      { type: "media" },
      { result: { value: [{ type: "text", text: expect.stringContaining("read b.mp4 again") }] } },
      { result: { value: [{ type: "text", text: expect.stringContaining("read c.wav again") }] } },
      { result: { value: [{ type: "file", name: "d.mp4" }] } },
      { result: { value: [{ type: "file", name: "e.wav" }] } },
    ])
  })

  test("keeps a single long video for carriers without an inline limit, but drops it for Gemini", () => {
    const clip = Message.tool(
      ToolResultPart.make({
        id: "call_1",
        name: "read",
        result: {
          type: "content",
          value: [
            {
              type: "file",
              uri: `data:video/mp4;base64,${"a".repeat(61 * 1024 * 1024)}`,
              mime: "video/mp4",
              name: "long.mp4",
            },
          ],
        },
      }),
    )
    const messages = [clip]

    // 61 MiB passes Gemini's 60 MiB audio and video trigger, so the clip is removed there.
    expect(boundMedia(messages, "generate-content")[0]?.content[0]).toMatchObject({
      result: { value: [{ type: "text", text: expect.stringContaining("This video was removed") }] },
    })
    // Carriers without a documented inline limit keep it within their larger budget.
    expect(boundMedia(messages, "chat-completions")).toBe(messages)
  })

  test("replaces images nested in tool results", () => {
    const image = "a".repeat(13 * 1024 * 1024)
    const result = boundMedia([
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
