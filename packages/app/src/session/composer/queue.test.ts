import { describe, expect, test } from "bun:test"
import type { SessionInboxInfo } from "@opencode/client/promise"
import { Session } from "@opencode/schema/session"
import { extractPromptFromMessage } from "@/composer/prompt"
import { blobDataUrl, setMediaBlobLoader } from "@/runtime/persistence/drafts"
import { buildPromptRequest } from "@/composer/request"
import { undoQueuedPrompt } from "./queue"
import { isPristine, queuedPrompt, queuedPromptAttachments, queuedPromptRows, type SentEdit } from "./queue-machine"

const queued = [
  {
    id: "msg_original",
    sessionID: "ses_1",
    time: { created: 1 },
    type: "user",
    delivery: "queue",
    payload: { text: "original" },
  },
  {
    id: "msg_replacement",
    sessionID: "ses_1",
    time: { created: 2 },
    type: "user",
    delivery: "queue",
    payload: { text: "edited" },
  },
] satisfies SessionInboxInfo[]

const other = { ...queued[0], id: "msg_other", payload: { text: "other" } }

const later = { ...queued[0], id: "msg_later", payload: { text: "later" } }

const laterCopy = { ...later, id: "msg_later_copy" }

const sent = (change: Partial<SentEdit> = {}): SentEdit => ({
  original: "msg_original",
  delivery: "queue",
  text: "edited",
  attachments: 1,
  moved: { msg_original: "msg_replacement", msg_later: "msg_later_copy" },
  admitted: false,
  ...change,
})

const row = (item: (typeof queued)[number], pending?: boolean) => ({
  id: item.id,
  text: item.payload.text,
  quotes: 0,
  attachments: 0,
  pending,
})

const edited = (id: string) => ({ id, text: "edited", quotes: 0, attachments: 1, pending: true })

// One edit's life in the strip: sent from the composer, re-admitted by the server, its originals
// cancelled last first, then settled once the server's queue reflects it, or rolled back on failure.
describe("queuedPromptRows", () => {
  const quote = { type: "quote" as const, text: "Earlier answer" }

  const annotation = {
    type: "note" as const,
    origin: "browser",
    label: "Save button",
    icon: "select-element",
    subject: 'the "Save" button',
    comment: "",
  }

  const file = { path: "src/app.ts", comment: "Keep this" }

  const files = [
    {
      data: "aGk=",
      mime: "text/plain",
      source: { type: "uri" as const, uri: "file:///repo/src/app.ts" },
      name: "app.ts",
    },
  ]

  test.each([
    {
      name: "text with a quote",
      displayText: "Summarize this",
      comments: [quote],
      files: [],
      visible: { text: "Summarize this", quotes: 1, attachments: 0 },
    },
    {
      name: "text with an annotation without a comment",
      displayText: "Inspect this",
      comments: [annotation],
      files: [],
      visible: { text: "Inspect this", quotes: 1, attachments: 0 },
    },
    {
      name: "quote-only context without model framing",
      displayText: "",
      comments: [quote],
      files: [],
      visible: { text: "", preview: { type: "quote", text: "Earlier answer" }, quotes: 0, attachments: 0 },
    },
    {
      name: "trimmed text with mixed comments without double counting the context file",
      displayText: "  Check these\n",
      comments: [quote, annotation, file],
      files,
      visible: { text: "Check these", quotes: 2, attachments: 1 },
    },
    {
      name: "pending edited text with the original preserved comments",
      displayText: "Original text",
      comments: [quote, annotation, file],
      files,
      pending: true,
      visible: { text: "edited", quotes: 2, attachments: 1 },
    },
    {
      name: "pending context-only edit retains its raw edited text",
      displayText: "",
      comments: [quote],
      files: [],
      pending: true,
      visible: { text: "edited", quotes: 0, attachments: 1 },
    },
    {
      name: "a quote's comment with the quote",
      displayText: "",
      comments: [{ ...quote, comment: " Is this still true? " }],
      files: [],
      visible: {
        text: "",
        preview: { type: "quote", text: "Earlier answer", comment: "Is this still true?" },
        quotes: 0,
        attachments: 0,
      },
    },
    {
      name: "a note in place of text",
      displayText: "",
      comments: [annotation],
      files: [],
      visible: {
        text: "",
        preview: { type: "note", label: "Save button", icon: "select-element" },
        quotes: 0,
        attachments: 0,
      },
    },
    {
      name: "the first quote in place of text, with the other quotes and notes counted",
      displayText: "",
      comments: [annotation, quote, { ...quote, text: "Later answer" }],
      files,
      visible: { text: "", preview: { type: "quote", text: "Earlier answer" }, quotes: 2, attachments: 1 },
    },
  ])("shows $name", ({ displayText, comments, files, pending, visible }) => {
    const item = {
      ...queued[0],
      payload: {
        text: "Raw model-visible framing and context",
        files: [...files],
        metadata: { displayText, comments: [...comments] },
      },
    } satisfies SessionInboxInfo

    expect(queuedPromptRows([item], pending ? [sent()] : [])).toStrictEqual([
      { id: item.id, pending: pending || undefined, ...visible },
    ])
  })

  test.each([
    [
      "shows a sent edit on the original row and marks the rows it rewrites as pending",
      [other, queued[0], later],
      [sent()],
      [row(other), edited("msg_original"), row(later, true)],
    ],
    [
      "hides re-admitted copies while their originals are listed",
      [other, queued[0], later, queued[1], laterCopy],
      [sent()],
      [row(other), edited("msg_original"), row(later, true)],
    ],
    [
      "keeps the order as the originals are cancelled last first",
      [other, queued[0], queued[1], laterCopy],
      [sent({ admitted: true })],
      [row(other), edited("msg_original"), row(laterCopy, true)],
    ],
    [
      "shows the edit on its replacement once the original is gone",
      [other, queued[1], laterCopy],
      [sent({ admitted: true })],
      [row(other), edited("msg_replacement"), row(laterCopy, true)],
    ],
    [
      "drops the original row once a steered edit is admitted",
      [queued[0], other],
      [sent({ delivery: "steer", moved: { msg_original: "msg_replacement" }, admitted: true })],
      [row(other)],
    ],
    ["shows the server's queue once the edit settles", [other, queued[1]], [], [row(other), row(queued[1])]],
    ["restores the original row when a failed edit settles", [queued[0], other], [], [row(queued[0]), row(other)]],
  ])("%s", (_name, items, edits, visible) => {
    expect(queuedPromptRows(items, edits)).toEqual(visible)
  })

  test("shows each of several edits in flight on its own row", () => {
    const second = sent({ original: "msg_other", text: "other edited", moved: { msg_other: "msg_other_copy" } })

    expect(queuedPromptRows([queued[0], other, later], [sent(), second])).toEqual([
      edited("msg_original"),
      { id: "msg_other", text: "other edited", quotes: 0, attachments: 1, pending: true },
      row(later, true),
    ])
  })

  test("hides prompts the server confirmed gone until its events catch up", () => {
    expect(queuedPromptRows([queued[0], other], [], ["msg_original"])).toEqual([row(other)])
  })
})

describe("queuedPromptAttachments", () => {
  test("returns inline attachments as composer image parts", () => {
    const item = {
      ...queued[0],
      payload: {
        text: "",
        files: [
          { data: "aGk=", mime: "image/png", source: { type: "inline" as const }, name: "shot.png" },
          { data: "aGk=", mime: "application/pdf", source: { type: "inline" as const } },
          {
            data: "YmJi",
            mime: "image/png",
            source: { type: "inline" as const },
            name: "hero.png",
            mention: { start: 0, end: 9, text: "@hero.png" },
          },
          {
            data: "YmJi",
            mime: "image/png",
            source: { type: "inline" as const },
            name: "hero.png",
            mention: { start: 14, end: 23, text: "@hero.png" },
          },
        ],
      },
    } satisfies SessionInboxInfo

    expect(queuedPromptAttachments(item)).toEqual([
      {
        type: "image",
        id: "msg_original:file:0",
        filename: "shot.png",
        mime: "image/png",
        blob: { id: "data:image/png;base64,aGk=", url: "data:image/png;base64,aGk=" },
      },
      {
        type: "image",
        id: "msg_original:file:1",
        filename: "attachment",
        mime: "application/pdf",
        blob: { id: "data:application/pdf;base64,aGk=", url: "data:application/pdf;base64,aGk=" },
      },
      {
        type: "image",
        id: "msg_original:file:2",
        filename: "hero.png",
        mime: "image/png",
        blob: { id: "data:image/png;base64,YmJi", url: "data:image/png;base64,YmJi" },
      },
    ])
    expect(queuedPromptRows([item])[0]?.attachments).toBe(3)
  })

  test("restores app, TUI, and path attachment mentions as structured pills for queue edits", () => {
    const sessionID = Session.ID.make("ses_0123456789abcdefghijklmnop")
    const prefix = `@session:${sessionID} `
    const displayText = `${prefix}@shot-2.png and [Image 1] with @clip-2.mp4`

    const item = {
      ...queued[0],
      payload: {
        text: displayText + "\nAttached file (@clip-2.mp4): `/tmp/clip.mp4`",
        files: [
          {
            data: "AAA",
            mime: "image/png",
            source: { type: "inline" as const },
            name: "shot.png",
            mention: { start: prefix.length, end: prefix.length + 11, text: "@shot-2.png" },
          },
          {
            data: "BBB",
            mime: "image/png",
            source: { type: "inline" as const },
            name: "tui.png",
            mention: { start: prefix.length + 16, end: prefix.length + 25, text: "[Image 1]" },
          },
        ],
        metadata: {
          displayText,
          comments: [],
          attachments: [
            {
              name: "clip.mp4",
              mime: "video/mp4",
              path: "/tmp/clip.mp4",
              mentions: [{ start: prefix.length + 31, end: prefix.length + 42, text: "@clip-2.mp4" }],
            },
          ],
        },
      },
    } satisfies SessionInboxInfo

    const restored = queuedPrompt(item)
    expect(isPristine(item, restored)).toBe(true)

    // Degrading a pill to plain text is no longer pristine and does not re-link on buildPromptRequest.
    const plain = restored.map((part) =>
      part.type === "attachment" && part.content === "@shot-2.png"
        ? { type: "text" as const, content: part.content, start: part.start, end: part.end }
        : part,
    )

    expect(isPristine(item, plain)).toBe(false)

    const request = buildPromptRequest({
      prompt: restored,
      context: [],
      images: restored.flatMap((part) => (part.type === "image" ? [{ ...part, dataUrl: part.blob.url }] : [])),
      text: displayText,
      sessionDirectory: "/repo",
    })

    expect(request.displayText).toBe(displayText)
    expect(request.files).toEqual([
      {
        uri: "data:image/png;base64,AAA",
        mime: "image/png",
        name: "shot.png",
        mention: { start: prefix.length, end: prefix.length + 11, text: "@shot-2.png" },
      },
      {
        uri: "data:image/png;base64,BBB",
        mime: "image/png",
        name: "tui.png",
        mention: { start: prefix.length + 16, end: prefix.length + 25, text: "[Image 1]" },
      },
    ])
    expect(request.attachments).toEqual([
      {
        name: "clip.mp4",
        mime: "video/mp4",
        path: "/tmp/clip.mp4",
        mentions: [{ start: prefix.length + 31, end: prefix.length + 42, text: "@clip-2.mp4" }],
      },
    ])
    expect(request.text).toContain("Attached file (@clip-2.mp4): `/tmp/clip.mp4`")

    const unlinked = buildPromptRequest({
      prompt: plain,
      context: [],
      images: plain.flatMap((part) => (part.type === "image" ? [{ ...part, dataUrl: part.blob.url }] : [])),
      text: displayText,
      sessionDirectory: "/repo",
    })

    expect(unlinked.files[0]).toEqual({ uri: "data:image/png;base64,AAA", mime: "image/png", name: "shot.png" })
  })

  test("undoQueuedPrompt pins media:<hash> attachments locally before inbox.cancel sweeps the server blob", async () => {
    const hash = "e".repeat(64)
    const mediaUri = `media:${hash}`
    const pngBase64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    const pngBytes = Uint8Array.from(Buffer.from(pngBase64, "base64"))
    const blobs = new Map<string, Uint8Array>([[hash, pngBytes]])
    const events: string[] = []

    const extracted = extractPromptFromMessage({
      id: "msg_queued_media",
      text: "queued with image",
      files: [
        {
          uri: mediaUri,
          mime: "image/png",
          source: { type: "inline" },
          width: 1,
          height: 1,
          bytes: pngBytes.byteLength,
          name: "shot.png",
        },
      ],
    })

    expect(extracted.find((part) => part.type === "image")).toMatchObject({
      blob: { id: `media:${hash}`, url: "" },
    })
    expect(JSON.stringify(extracted)).not.toContain("/api/")

    // The server's media cache, as `client.tsx` registers it: a URL for the bytes while the server still has them.
    setMediaBlobLoader("queue-test", async (uri) => {
      events.push(`load:${uri}`)
      const found = blobs.get(uri.slice("media:".length))

      return found ? `data:image/png;base64,${Buffer.from(found).toString("base64")}` : undefined
    })

    try {
      const result = await undoQueuedPrompt({
        prompt: extracted,
        cancelInboxItem: async () => {
          events.push("cancelInboxItem")
          // The cancel releases the item's blob refs and sweeps the blob nothing else references.
          blobs.delete(hash)

          return "withdrawn"
        },
      })

      expect(events).toEqual([`load:${mediaUri}`, "cancelInboxItem"])
      expect(blobs.has(hash)).toBe(false)

      expect(result.type).toBe("withdrawn")
      const imagePart = result.type === "withdrawn" ? result.prompt.find((part) => part.type === "image") : undefined
      expect(imagePart?.type).toBe("image")

      if (imagePart?.type !== "image") return
      expect(imagePart.blob.id).not.toStartWith("media:")
      expect(await blobDataUrl(imagePart.blob, imagePart.mime)).toBe(`data:image/png;base64,${pngBase64}`)

      // Media nothing serves anymore fails the pin, so the item is never cancelled.
      const cancels = events.length

      await expect(
        undoQueuedPrompt({
          prompt: extracted,
          cancelInboxItem: async () => {
            events.push("cancelInboxItem")

            return "withdrawn"
          },
        }),
      ).rejects.toBeInstanceOf(Error)
      expect(events.slice(cancels)).toEqual([`load:${mediaUri}`])

      // An undo stopped while its media loads (past its bound, or on unmount) leaves the item queued.
      const stopped = new AbortController()
      blobs.set(hash, pngBytes)
      setMediaBlobLoader("queue-test", async (uri) => {
        stopped.abort()

        return `data:image/png;base64,${Buffer.from(blobs.get(uri.slice("media:".length))!).toString("base64")}`
      })
      const before = events.length

      await expect(
        undoQueuedPrompt({
          prompt: extracted,
          signal: stopped.signal,
          cancelInboxItem: async () => {
            events.push("cancelInboxItem")

            return "withdrawn"
          },
        }),
      ).rejects.toMatchObject({ name: "AbortError" })
      expect(events.slice(before)).toEqual([])
    } finally {
      setMediaBlobLoader("queue-test", undefined)
    }
  })
})
