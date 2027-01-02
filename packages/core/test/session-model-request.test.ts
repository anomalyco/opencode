import { describe, expect, test } from "bun:test"
import path from "node:path"
import { Message, ToolMessage, ToolResultPart, Media, UserMessage, TextPart } from "@opencode/ai/effect"
import { boundMedia, unsupportedParts } from "@opencode/core/session/model-request"

const capabilities = (input: string[]) => ({ tools: true, input, output: ["text"] })

describe("SessionModelRequest.unsupportedParts", () => {
  const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="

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

  test("replaces PDFs that need a password and keeps permissions-only ones", async () => {
    const pdf = async (name: string) =>
      Buffer.from(await Bun.file(path.join(import.meta.dir, "fixtures/pdf", `${name}.pdf`)).bytes()).toString("base64")
    const owner = {
      type: "media" as const,
      media: Media.base64(await pdf("owner-rc4"), "application/pdf"),
      filename: "terms.pdf",
    }
    const result = unsupportedParts(
      [
        Message.user([
          { type: "media", media: Media.base64(await pdf("user-rc4"), "application/pdf"), filename: "statement.pdf" },
          owner,
        ]),
        Message.tool(
          ToolResultPart.make({
            id: "call_1",
            name: "read",
            result: {
              type: "content",
              value: [
                {
                  type: "file",
                  uri: `data:application/pdf;base64,${await pdf("user-aes256")}`,
                  mime: "application/pdf",
                  name: "payslip.pdf",
                },
              ],
            },
          }),
        ),
      ],
      capabilities(["text", "pdf"]),
    )

    expect(result[0]?.content).toEqual([
      TextPart.make(
        'ERROR: Cannot read "statement.pdf" (the PDF is password protected). Inform the user and ask for a copy without a password.',
      ),
      owner,
    ])
    expect(result[1]?.content[0]).toMatchObject({
      result: {
        type: "content",
        value: [
          {
            type: "text",
            text: 'ERROR: Cannot read "payslip.pdf" (the PDF is password protected). Inform the user and ask for a copy without a password.',
          },
        ],
      },
    })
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

  test("omits truncated PNGs from later requests without changing the saved attachments", () => {
    const bytes = Buffer.from(png, "base64")
    const cut = bytes.subarray(0, -4) // IEND is present, but its CRC is missing.
    const uri = `data:image/png;base64,${bytes.subarray(0, 46).toString("base64")}` // EOF inside IDAT
    const saved = Message.user([
      { type: "media", media: Media.bytes(cut, "image/png"), filename: "cut.png" },
      { type: "media", media: Media.base64(png, "image/png"), filename: "ok.png" },
    ])
    const read = Message.tool(
      ToolResultPart.make({
        id: "call_1",
        name: "read",
        result: { type: "content", value: [{ type: "file", uri, mime: "image/png", name: "cut.png" }] },
      }),
    )
    const next = Message.user("Continue without the broken image")
    const result = unsupportedParts([saved, read, next], capabilities(["text", "image"]))
    const error = 'ERROR: Cannot read "cut.png" (the PNG is truncated). Inform the user.'
    expect(result[0]?.content).toEqual([TextPart.make(error), saved.content[1]])
    expect(result[1]?.content[0]).toMatchObject({ result: { value: [{ type: "text", text: error }] } })
    expect(result[2]).toBe(next)
    expect(saved.content[0]).toMatchObject({ type: "media", media: { source: { data: cut } } })
    expect(read.content[0]).toMatchObject({ result: { value: [{ type: "file", uri }] } })
  })

  test("keeps complete PNGs with unpadded or wrapped base64 and trailing data", () => {
    const extra = Buffer.concat([Buffer.from(png, "base64"), Buffer.alloc(20)])
    const messages = [
      Message.user([
        { type: "media", media: Media.base64(png.slice(0, -1), "image/png") },
        { type: "media", media: Media.base64(png.slice(0, 80) + "\n" + png.slice(80), "image/png") },
        { type: "media", media: Media.base64(extra.toString("base64"), "image/png") },
      ]),
    ]
    expect(unsupportedParts(messages, capabilities(["image"]))).toBe(messages)
  })

  test("repairs mismatched image MIME from magic bytes and rejects empty, invalid base64, or unsupported formats", () => {
    const jpeg = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10]).toString("base64")
    const gif = Buffer.from("GIF89a").toString("base64")
    const pdf = Buffer.from("%PDF-1.7").toString("base64")
    const accepts = capabilities(["text", "image"])

    const messages = [
      Message.user([
        { type: "media", media: Media.base64(jpeg, "image/png"), filename: "photo.png" },
        { type: "media", media: Media.base64(gif, "image/png"), filename: "anim.png" },
        { type: "media", media: Media.base64("", "image/png"), filename: "empty.png" },
        { type: "media", media: Media.base64("not!valid!b64", "image/png"), filename: "bad.png" },
      ]),
      Message.tool(
        ToolResultPart.make({
          id: "call_1",
          name: "mcp_screenshot",
          result: {
            type: "content",
            value: [
              { type: "file", uri: `data:image/png;base64,${jpeg}`, mime: "image/png", name: "shot.png" },
              { type: "file", uri: `data:image/png;base64,${pdf}`, mime: "image/png", name: "fake.png" },
            ],
          },
        }),
      ),
    ]

    // Valid BMP stays intact on models that accept image/bmp.
    const bmp = Buffer.alloc(18)
    bmp.set([0x42, 0x4d], 0)
    bmp.writeUInt32LE(54, 10)
    bmp.writeUInt32LE(40, 14)
    const bmpMsg = [
      Message.user({ type: "media", media: Media.base64(bmp.toString("base64"), "image/bmp"), filename: "ok.bmp" }),
    ]
    expect(unsupportedParts(bmpMsg, capabilities(["text", "image/bmp"]))[0]).toBe(bmpMsg[0])

    const result = unsupportedParts(messages, accepts, "xai")
    expect(result[0]?.content).toMatchObject([
      { type: "media", filename: "photo.png", media: { mediaType: "image/jpeg" } },
      TextPart.make('ERROR: Cannot read "anim.png" (this model does not support image/gif input). Inform the user.'),
      TextPart.make('ERROR: Cannot read "empty.png" (the image data is empty or not valid base64). Inform the user.'),
      TextPart.make('ERROR: Cannot read "bad.png" (the image data is empty or not valid base64). Inform the user.'),
    ])
    expect(result[1]?.content[0]).toMatchObject({
      type: "tool-result",
      result: {
        type: "content",
        value: [
          { type: "file", mime: "image/jpeg", uri: `data:image/jpeg;base64,${jpeg}`, name: "shot.png" },
          {
            type: "text",
            text: 'ERROR: Cannot read "fake.png" (unsupported image format: application/pdf). Inform the user.',
          },
        ],
      },
    })
  })
})

describe("SessionModelRequest.unsupportedParts audio and video", () => {
  test("refuses audio and video on protocols that cannot carry them, even when the model lists them", () => {
    const messages = [
      Message.user([
        { type: "media", media: Media.base64("AAAA", "audio/wav"), filename: "clip.wav" },
        { type: "media", media: Media.base64("AAAA", "video/mp4"), filename: "clip.mp4" },
      ]),
    ]
    const accepts = capabilities(["text", "audio", "video"])

    expect(unsupportedParts(messages, accepts, "google", "generate-content")).toEqual(messages)
    expect(unsupportedParts(messages, accepts, "openrouter", "chat-completions")[0]?.content).toEqual([
      TextPart.make(
        'ERROR: Cannot read "clip.wav" (the chat-completions API does not support audio input). Inform the user.',
      ),
      TextPart.make(
        'ERROR: Cannot read "clip.mp4" (the chat-completions API does not support video input). Inform the user.',
      ),
    ])
    expect(unsupportedParts(messages, capabilities(["text"]), "openrouter", "chat-completions")[0]?.content).toEqual([
      TextPart.make('ERROR: Cannot read "clip.wav" (this model does not support audio input). Inform the user.'),
      TextPart.make('ERROR: Cannot read "clip.mp4" (this model does not support video input). Inform the user.'),
    ])
  })

  test("carries audio but not video on Responses, as the model's modalities allow", () => {
    const audio = Message.user({ type: "media", media: Media.base64("AAAA", "audio/wav"), filename: "clip.wav" })
    const video = Message.user({ type: "media", media: Media.base64("AAAA", "video/mp4"), filename: "clip.mp4" })

    expect(unsupportedParts([audio], capabilities(["text", "audio/wav"]), "openai", "responses")[0]).toBe(audio)
    expect(unsupportedParts([audio], capabilities(["text", "image"]), "openai", "responses")[0]?.content).toEqual([
      TextPart.make('ERROR: Cannot read "clip.wav" (this model does not support audio input). Inform the user.'),
    ])
    expect(unsupportedParts([video], capabilities(["text", "video"]), "openai", "responses")[0]?.content).toEqual([
      TextPart.make('ERROR: Cannot read "clip.mp4" (the responses API does not support video input). Inform the user.'),
    ])
  })

  test("carries audio and video to AI SDK models, as the model's modalities allow", () => {
    const audio = Message.user({ type: "media", media: Media.base64("AAAA", "audio/wav"), filename: "clip.wav" })
    const video = Message.user({ type: "media", media: Media.base64("AAAA", "video/mp4"), filename: "clip.mp4" })

    expect(unsupportedParts([audio], capabilities(["text", "audio"]), "custom", "ai-sdk")[0]).toBe(audio)
    expect(unsupportedParts([audio], capabilities(["text"]), "custom", "ai-sdk")[0]?.content).toEqual([
      TextPart.make('ERROR: Cannot read "clip.wav" (this model does not support audio input). Inform the user.'),
    ])
    expect(unsupportedParts([video], capabilities(["text", "video"]), "custom", "ai-sdk")[0]).toBe(video)
    expect(unsupportedParts([video], capabilities(["text", "audio"]), "custom", "ai-sdk")[0]?.content).toEqual([
      TextPart.make('ERROR: Cannot read "clip.mp4" (this model does not support video input). Inform the user.'),
    ])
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

  test("keeps a new batch that fits the limits until the model has seen it", () => {
    const clip = (name: string) =>
      Message.tool(
        ToolResultPart.make({
          id: name,
          name: "read",
          result: {
            type: "content",
            value: [{ type: "file", uri: "data:audio/mpeg;base64,AAAA", mime: "audio/mpeg", name }],
          },
        }),
      )
    const kept = (messages: ReturnType<typeof boundMedia>) =>
      messages.flatMap((message) =>
        message.content.flatMap((part) =>
          part.type === "tool-result" && part.result.type === "content"
            ? part.result.value.flatMap((item) => (item.type === "file" ? [item.name] : []))
            : [],
        ),
      )
    const reply = Message.assistant("next")
    const history = [clip("a"), clip("b"), reply, clip("c"), clip("d"), clip("e")]

    expect(kept(boundMedia(history))).toEqual(["c", "d", "e"])
    // The cut holds for the next item, then moves once the kept clips pass the trigger again.
    expect(kept(boundMedia([...history, reply, clip("f")]))).toEqual(["c", "d", "e", "f"])
    expect(kept(boundMedia([...history, reply, clip("f"), clip("g")]))).toEqual(["f", "g"])
    // A batch over the limit by itself is still trimmed.
    expect(kept(boundMedia([...history, reply, ...["f", "g", "h", "i", "j"].map(clip)]))).toEqual(["i", "j"])
  })

  test("keeps new images over the byte target while they are within the trigger", () => {
    const image = (name: string) =>
      Message.user({ type: "media", media: Media.base64("a".repeat(9 * 1024 * 1024), "image/png"), filename: name })
    const result = boundMedia([image("a.png"), Message.assistant("next"), image("b.png"), image("c.png")])
    expect(result.map((message) => message.content[0]?.type)).toEqual(["text", "text", "media", "media"])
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
