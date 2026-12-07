import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import type { SessionMessageUser } from "@opencode/client/promise"
import { extractPromptContext, extractPromptFromMessage, type PromptSource } from "./prompt"
import { attachmentMentionLabels, formatAttachmentSize, removeAttachmentParts } from "./prompt-parts"
import { buildPromptRequest } from "./request"
import { contextItemKey, Prompt } from "./schema"

describe("extractPromptFromMessage", () => {
  test("restores a renamed session and preserves file offsets when resubmitted", () => {
    const id = "ses_0123456789abcdefghijklmnop"
    const text = `@session:${id} @a.ts`

    const prompt = extractPromptFromMessage(
      {
        id: "msg_mention",
        text,
        files: [
          {
            data: "",
            mime: "text/plain",
            source: { type: "uri", uri: "file:///repo/a.ts" },
            mention: { text: "@a.ts", start: 40, end: 45 },
          },
        ],
      },
      { sessionTitle: () => "Renamed", directory: "/repo" },
    )

    expect(prompt).toMatchObject([
      { type: "session", id, content: "@Renamed", start: 0, end: 8 },
      { type: "text", content: " ", start: 8, end: 9 },
      { type: "file", content: "@a.ts", start: 9, end: 14 },
    ])

    const result = buildPromptRequest({
      prompt,
      context: [],
      images: [],
      text: "@Renamed @a.ts",
      sessionDirectory: "/repo",
    })

    expect(result.text).toBe(text)
    expect(result.files[0]?.mention).toEqual({ text: "@a.ts", start: 40, end: 45 })
  })

  test("restores uploaded attachments in order, optimistic data URLs, and review comments", () => {
    const message = {
      id: "msg_1",
      type: "user",
      text: "model text",
      metadata: {
        displayText: "visible text",
        comments: [
          {
            path: "src/app.ts",
            comment: "check this",
            selection: { startLine: 2, startChar: 0, endLine: 2, endChar: 4 },
            origin: "review",
          },
        ],
      },
      files: [
        { data: "AAA", mime: "image/png", source: { type: "inline" }, name: "a.png" },
        { data: "BBB", mime: "application/pdf", source: { type: "inline" }, name: "b.pdf" },
        { data: "", mime: "image/png", source: { type: "uri", uri: "data:image/png;base64,CCC" }, name: "c.png" },
      ],
      time: { created: 1 },
    } satisfies SessionMessageUser

    expect(extractPromptFromMessage(message)).toEqual([
      { type: "text", content: "visible text", start: 0, end: 12 },
      ...[
        ["a.png", "image/png", "data:image/png;base64,AAA"],
        ["b.pdf", "application/pdf", "data:application/pdf;base64,BBB"],
        ["c.png", "image/png", "data:image/png;base64,CCC"],
      ].map(([filename, mime, url], index) => ({
        type: "image" as const,
        id: `msg_1:file:${index}`,
        filename,
        mime,
        blob: { id: url, url },
      })),
    ])
    expect(extractPromptContext(message)).toMatchObject({
      comments: [{ type: "file", path: "src/app.ts", comment: "check this", commentOrigin: "review" }],
      files: [],
    })
  })

  test("restores a URI-sourced attachment from its inline bytes, and skips a handoff row with none", () => {
    const message = {
      id: "msg_uri",
      type: "user",
      text: "",
      files: [
        { data: "AAA", mime: "image/png", source: { type: "uri", uri: "https://example.com/a.png" }, name: "a.png" },
        { data: "", mime: "image/png", source: { type: "uri", uri: "blob:http://app/handoff" }, name: "b.png" },
        {
          data: "",
          mime: "image/png",
          source: { type: "uri", uri: "blob:http://app/handoff-mentioned" },
          name: "c.png",
          mention: { start: 0, end: 6, text: "@c.png" },
        },
      ],
      time: { created: 1 },
    } satisfies SessionMessageUser

    expect(extractPromptFromMessage(message)).toEqual([
      { type: "text", content: "", start: 0, end: 0 },
      {
        type: "image",
        id: "msg_uri:file:0",
        filename: "a.png",
        mime: "image/png",
        blob: { id: "data:image/png;base64,AAA", url: "data:image/png;base64,AAA" },
      },
    ])
  })

  test("keeps the directory of a file mention without an at-sign", () => {
    const message = {
      id: "msg_1",
      type: "user",
      text: "inspect src/client.ts",
      files: [
        {
          data: "",
          mime: "text/plain",
          source: { type: "uri", uri: "file:///repo/src/client.ts" },
          name: "client.ts",
          mention: { text: "src/client.ts", start: 8, end: 21 },
        },
      ],
      time: { created: 1 },
    } satisfies SessionMessageUser

    expect(extractPromptFromMessage(message)).toMatchObject([
      { type: "text", content: "inspect " },
      { type: "file", content: "src/client.ts", path: "src/client.ts" },
    ])
  })

  test("uses model text when presentation metadata is incomplete", () => {
    const message = {
      id: "msg_1",
      type: "user",
      text: "model text",
      metadata: { displayText: "partial display text" },
      time: { created: 1 },
    } satisfies SessionMessageUser

    expect(extractPromptFromMessage(message)[0]).toMatchObject({ type: "text", content: "model text" })
  })

  test("restores every input another client sent without duplicating review comment files", () => {
    const message = {
      id: "msg_1",
      type: "user",
      text: "model text",
      metadata: {
        displayText: "日本 @main.ts",
        comments: [
          {
            path: "/repo/app.ts",
            comment: "check this",
            selection: { startLine: 2, startChar: 0, endLine: 2, endChar: 0 },
          },
        ],
        attachments: [{ name: "report.zip", mime: "application/zip", path: "/repo/report.zip" }],
      },
      files: [
        // Display-width offsets, as the TUI records them after wide characters.
        {
          data: "",
          mime: "text/plain",
          source: { type: "uri", uri: "file:///repo/main.ts" },
          name: "main.ts",
          mention: { text: "@main.ts", start: 5, end: 13 },
        },
        {
          data: "aGk=",
          mime: "text/plain",
          source: { type: "uri", uri: "file:///repo/app.ts?start=2&end=2" },
          name: "app.ts",
        },
        {
          data: "bm90ZXM=",
          mime: "text/markdown",
          source: { type: "uri", uri: "file:///repo/notes.md" },
          name: "notes.md",
          description: "the failing version",
        },
        {
          data: "c3JjLw==",
          mime: "application/x-directory",
          source: { type: "uri", uri: "file:///repo/src" },
          name: "src",
        },
        // The workspace root has no relative path.
        { data: "", mime: "application/x-directory", source: { type: "uri", uri: "file:///repo" }, name: "repo" },
        // An empty file is stored with empty data, not missing data.
        { data: "", mime: "text/plain", source: { type: "inline" }, name: "empty.txt" },
      ],
      agents: [{ name: "plan" }],
      skills: [{ id: "review", name: "Review" }],
      time: { created: 1 },
    } satisfies SessionMessageUser

    expect(extractPromptFromMessage(message, { directory: "/repo" })).toMatchObject([
      { type: "text", content: "日本 " },
      { type: "file", content: "@main.ts", url: "file:///repo/main.ts" },
      { type: "text", content: " " },
      { type: "agent", content: "@plan", name: "plan" },
      { type: "text", content: " " },
      { type: "skill", content: "@review", id: "review" },
      { type: "image", filename: "empty.txt", mime: "text/plain", blob: { url: "data:text/plain;base64," } },
      { type: "path", filename: "report.zip", path: "/repo/report.zip" },
    ])

    // Unmentioned file references return as context chips, not mention text, as the TUI keeps them.
    const context = extractPromptContext(message, { directory: "/repo" })

    expect(context.files).toEqual([
      { type: "file", path: "notes.md", name: "notes.md", description: "the failing version" },
      // A directory keeps its URI rather than turning into a snapshot of its listing.
      { type: "file", path: "src", name: "src" },
      { type: "file", path: "/repo", name: "repo" },
    ])
    // Resubmitting the restored context sends each file once, under the URI, name, and description it had.
    expect(
      buildPromptRequest({
        prompt: [],
        context: [...context.comments, ...context.files].map((item) => ({ ...item, key: contextItemKey(item) })),
        images: [],
        text: "",
        sessionDirectory: "/repo",
      }).files.map((file) => [file.uri, file.name, file.description]),
    ).toEqual([
      ["file:///repo/app.ts?start=2&end=2", "app.ts", undefined],
      ["file:///repo/notes.md", "notes.md", "the failing version"],
      ["file:///repo/src", "src", undefined],
      ["file:///repo", "repo", undefined],
    ])
  })

  test("restores skill mentions as structured Composer parts", () => {
    const message = {
      id: "msg_1",
      type: "user",
      text: "Use @review",
      skills: [{ id: "review", name: "Review", mention: { text: "@review", start: 4, end: 11 } }],
      time: { created: 1 },
    } satisfies SessionMessageUser

    expect(extractPromptFromMessage(message)).toMatchObject([
      { type: "text", content: "Use " },
      {
        type: "skill",
        id: "review",
        name: "Review",
        content: "@review",
      },
    ])
  })

  test("restores experimental-media-uri attachments, whose bytes stay on the server", () => {
    const imageHash = "a".repeat(64)

    const message = {
      id: "msg_media",
      type: "user",
      text: "inspect @src/app.ts",
      files: [
        {
          uri: `media:${imageHash}`,
          mime: "image/png",
          source: { type: "inline" },
          width: 640,
          height: 480,
          bytes: 4096,
          name: "screen.png",
        },
        {
          uri: `media:${"b".repeat(64)}`,
          mime: "text/plain",
          bytes: 128,
          source: { type: "uri", uri: "file:///repo/src/app.ts?start=3&end=7" },
          name: "app.ts",
          mention: { text: "@src/app.ts", start: 8, end: 19 },
        },
        {
          uri: `media:${"c".repeat(64)}`,
          mime: "text/plain",
          bytes: 256,
          source: { type: "uri", uri: "file:///repo/src/context.ts" },
          name: "context.ts",
        },
      ],
      time: { created: 1 },
    } satisfies PromptSource & { type: "user"; time: { created: number } }

    expect(extractPromptFromMessage(message, { directory: "/repo" })).toMatchObject([
      { type: "text", content: "inspect " },
      {
        type: "file",
        content: "@src/app.ts",
        path: "src/app.ts",
        url: "file:///repo/src/app.ts?start=3&end=7",
        selection: { startLine: 3, endLine: 7 },
      },
      {
        type: "image",
        filename: "screen.png",
        mime: "image/png",
        blob: { id: `media:${imageHash}`, url: "" },
      },
    ])
    // Revert, fork and recall put this prompt into a persisted draft, so it must encode.
    expect(() => Schema.encodeSync(Prompt)(extractPromptFromMessage(message, { directory: "/repo" }))).not.toThrow()

    expect(extractPromptContext(message, { directory: "/repo" }).files).toEqual([
      { type: "file", path: "src/context.ts", name: "context.ts" },
    ])
  })

  test("restores mentioned inline media and path attachments and round-trips through buildPromptRequest", () => {
    const message = {
      id: "msg_att",
      type: "user",
      text: "Compare @shot.png and @shot.png with @clip.mp4\nAttached file: `/tmp/clip.mp4`",
      metadata: {
        displayText: "Compare @shot.png and @shot.png with @clip.mp4",
        comments: [],
        attachments: [
          {
            name: "clip.mp4",
            mime: "video/mp4",
            path: "/tmp/clip.mp4",
            mentions: [{ start: 37, end: 46, text: "@clip.mp4" }],
          },
        ],
      },
      files: [
        {
          data: "AAA",
          mime: "image/png",
          source: { type: "inline" },
          name: "shot.png",
          mention: { start: 8, end: 17, text: "@shot.png" },
        },
        {
          data: "AAA",
          mime: "image/png",
          source: { type: "inline" },
          name: "shot.png",
          mention: { start: 22, end: 31, text: "@shot.png" },
        },
      ],
      time: { created: 1 },
    } satisfies SessionMessageUser

    const restored = extractPromptFromMessage(message)
    expect(restored).toEqual([
      { type: "text", content: "Compare ", start: 0, end: 8 },
      {
        type: "attachment",
        attachmentID: "msg_att:file:0",
        filename: "shot.png",
        mime: "image/png",
        content: "@shot.png",
        start: 8,
        end: 17,
      },
      { type: "text", content: " and ", start: 17, end: 22 },
      {
        type: "attachment",
        attachmentID: "msg_att:file:0",
        filename: "shot.png",
        mime: "image/png",
        content: "@shot.png",
        start: 22,
        end: 31,
      },
      { type: "text", content: " with ", start: 31, end: 37 },
      {
        type: "attachment",
        attachmentID: "msg_att:path:0",
        filename: "clip.mp4",
        mime: "video/mp4",
        content: "@clip.mp4",
        start: 37,
        end: 46,
      },
      {
        type: "image",
        id: "msg_att:file:0",
        filename: "shot.png",
        mime: "image/png",
        blob: { id: "data:image/png;base64,AAA", url: "data:image/png;base64,AAA" },
      },
      {
        type: "path",
        id: "msg_att:path:0",
        filename: "clip.mp4",
        mime: "video/mp4",
        path: "/tmp/clip.mp4",
      },
    ])

    const request = buildPromptRequest({
      prompt: restored,
      context: [],
      images: [
        {
          type: "image",
          id: "msg_att:file:0",
          filename: "shot.png",
          mime: "image/png",
          dataUrl: "data:image/png;base64,AAA",
        },
      ],
      text: "Compare @shot.png and @shot.png with @clip.mp4",
      sessionDirectory: "/repo",
    })

    expect(request.files).toEqual([
      {
        uri: "data:image/png;base64,AAA",
        mime: "image/png",
        name: "shot.png",
        mention: { start: 8, end: 17, text: "@shot.png" },
      },
      {
        uri: "data:image/png;base64,AAA",
        mime: "image/png",
        name: "shot.png",
        mention: { start: 22, end: 31, text: "@shot.png" },
      },
    ])
    expect(request.attachments).toEqual([
      {
        name: "clip.mp4",
        mime: "video/mp4",
        path: "/tmp/clip.mp4",
        mentions: [{ start: 37, end: 46, text: "@clip.mp4" }],
      },
    ])
  })
})

describe("attachmentMentionLabels", () => {
  test("disambiguates duplicate attachment filenames without colliding with existing names", () => {
    const labels = attachmentMentionLabels([
      { type: "path", id: "1", filename: "shot.png", mime: "image/png", path: "/a/shot.png" },
      { type: "path", id: "2", filename: "shot-2.png", mime: "image/png", path: "/a/shot-2.png" },
      { type: "path", id: "3", filename: "shot.png", mime: "image/png", path: "/b/shot.png" },
      { type: "path", id: "4", filename: ".env", mime: "text/plain", path: "/a/.env" },
      { type: "path", id: "5", filename: ".env", mime: "text/plain", path: "/b/.env" },
    ])

    expect(Object.fromEntries(labels)).toEqual({
      "1": "shot.png",
      "2": "shot-2.png",
      "3": "shot-3.png",
      "4": ".env",
      "5": ".env-2",
    })
  })

  test("preserves existing pill labels and avoids colliding with them after siblings are removed", () => {
    const labels = attachmentMentionLabels(
      [
        { type: "path", id: "b", filename: "shot.png", mime: "image/png", path: "/b/shot.png" },
        { type: "path", id: "c", filename: "shot.png", mime: "image/png", path: "/c/shot.png" },
      ],
      [
        {
          type: "attachment",
          attachmentID: "b",
          filename: "shot.png",
          mime: "image/png",
          content: "@shot-2.png",
          start: 0,
          end: 11,
        },
      ],
    )

    expect(Object.fromEntries(labels)).toEqual({
      b: "shot-2.png",
      c: "shot.png",
    })
  })
})

describe("removeAttachmentParts", () => {
  const shot = { type: "path" as const, id: "shot", filename: "shot.png", mime: "image/png", path: "/shot.png" }
  const other = { type: "path" as const, id: "other", filename: "other.png", mime: "image/png", path: "/other.png" }

  const mention = (attachment: typeof shot) => ({
    type: "attachment" as const,
    attachmentID: attachment.id,
    filename: attachment.filename,
    mime: attachment.mime,
    content: `@${attachment.filename}`,
    start: 0,
    end: 0,
  })

  const text = (content: string) => ({ type: "text" as const, content, start: 0, end: 0 })

  // "@shot.png compare @shot.png with @other.png and @shot.png": mentions at 0, 18 and 48, @other.png at 33.
  const prompt = [
    mention(shot),
    text(" compare "),
    mention(shot),
    text(" with "),
    mention(other),
    text(" and "),
    mention(shot),
    shot,
    other,
  ]

  test("removes the attachment with every mention of it and closes up the space each mention was padded with", () => {
    expect(removeAttachmentParts(prompt, "shot", 0).prompt).toEqual([
      text("compare with "),
      mention(other),
      text(" and "),
      other,
    ])
  })

  test("moves the cursor back by what it removed before it, and out of a removed mention to where it was", () => {
    // Before @other.png, after it, inside the second mention, and at the end.
    expect([33, 43, 22, 57].map((cursor) => removeAttachmentParts(prompt, "shot", cursor).cursor)).toEqual([
      13, 23, 8, 28,
    ])
  })

  test("keeps the space between words a mention was typed against", () => {
    expect(removeAttachmentParts([text("see"), mention(shot), text(" here"), shot], "shot", 18)).toEqual({
      prompt: [text("see here")],
      cursor: 8,
    })
  })

  test("returns the prompt without the attachment, and the cursor as it was, when nothing mentions it", () => {
    expect(removeAttachmentParts([text("hello"), mention(other), shot, other], "shot", 3)).toEqual({
      prompt: [text("hello"), mention(other), other],
      cursor: 3,
    })
  })
})

describe("formatAttachmentSize", () => {
  test("uses decimal units from kilobytes up with one decimal place", () => {
    expect(formatAttachmentSize(0, "en")).toBe("0.0 kB")
    expect(formatAttachmentSize(420, "en")).toBe("0.4 kB")
    expect(formatAttachmentSize(1_500, "en")).toBe("1.5 kB")
    expect(formatAttachmentSize(999_990, "en")).toBe("1.0 MB")
    expect(formatAttachmentSize(2_048_000, "en")).toBe("2.0 MB")
    expect(formatAttachmentSize(3_200_000_000, "en")).toBe("3.2 GB")
    expect(formatAttachmentSize(2_048_000, "de")).toBe("2,0 MB")
  })
})
