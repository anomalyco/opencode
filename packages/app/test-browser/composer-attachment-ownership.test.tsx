import { describe, expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createStore, unwrap } from "solid-js/store"
import { createComposerAttachments } from "@/composer/attachments/attachments"
import { uploads } from "@/composer/attachments/uploads"
import { createMemoryComposerState } from "@/composer/state"
import type { ComposerPrompt } from "@/composer/types"

function target() {
  const [store, setStore] = createStore<{ prompt: ComposerPrompt; cursor: number }>({
    prompt: [{ type: "text", content: "", start: 0, end: 0 }],
    cursor: 0,
  })

  return {
    prompt: store,
    capture: {
      current: () => store.prompt,
      cursor: () => store.cursor,
      set: (prompt: ComposerPrompt, cursor = store.cursor) => setStore({ prompt, cursor }),
    },
  }
}

describe("Composer attachment ownership", () => {
  test("keeps an async attachment with the Composer where it started", async () => {
    await new Promise<void>((resolveTest, rejectTest) => {
      createRoot((dispose) => {
        const first = target()
        const second = target()
        const stored = Promise.withResolvers<{ id: string; url: string }>()
        let active = first.capture

        const attachments = createComposerAttachments({
          capture: () => active,
          editor: () => document.createElement("div"),
          focusEditor() {},
          addPart: () => false,
          setDraggingType() {},
          directory: () => "C:/repo",
          destination: () => ({
            input: { image: true, pdf: true },
            local: false,
            upload: () => Promise.reject(new Error("native attachments must not upload")),
          }),
          isDialogActive: () => false,
          duplicate() {},
          onError: rejectTest,
          onUploadError: rejectTest,
          store: () => stored.promise,
        })

        const pending = attachments.addAttachments([new File(["image"], "image.png", { type: "image/png" })])
        active = second.capture
        stored.resolve({ id: "blob-1", url: "blob:test" })
        void pending.then(() => {
          expect(first.prompt.prompt.some((part) => part.type === "image" && part.blob.id === "blob-1")).toBe(true)
          expect(second.prompt.prompt.some((part) => part.type === "image")).toBe(false)
          dispose()
          resolveTest()
        }, rejectTest)
      })
    })
  })

  test("upload progress keeps each row's identity and writes only its own row", async () => {
    const scope = {}
    const reports: ((loaded: number) => void)[] = []

    const work = (report: (loaded: number) => void) => {
      reports.push(report)

      return new Promise<string>(() => {})
    }

    const first = uploads.track({ id: "one", scope, filename: "one.bin", mime: "", size: 100 }, work)
    const second = uploads.track({ id: "two", scope, filename: "two.bin", mime: "", size: 100 }, work)
    const rows = [...uploads.items()]

    reports[1]?.(40)
    expect(uploads.items()[0]).toBe(rows[0]!)
    expect(uploads.items()[1]).toBe(rows[1]!)
    expect(uploads.items().map((item) => item.loaded)).toEqual([0, 40])

    uploads.cancelScope(scope)
    expect(await Promise.all([first, second])).toEqual([undefined, undefined])
  })

  test("keeps an upload pending for its draft across a remount, and stops it when the draft closes", async () => {
    const draft = createRoot((dispose) => ({ state: createMemoryComposerState(), dispose }))
    const prompt = target()
    let signal: AbortSignal | undefined

    const mount = () =>
      createRoot((dispose) => ({
        dispose,
        attachments: createComposerAttachments({
          capture: () => ({ ...prompt.capture, scope: unwrap(draft.state.store[0]()) }),
          editor: () => document.createElement("div"),
          focusEditor() {},
          addPart: () => false,
          setDraggingType() {},
          directory: () => "C:/repo",
          destination: () => ({
            input: { image: false, pdf: false },
            local: false,
            upload: (_file, _report, abort) => {
              signal = abort

              return new Promise<string>(() => {})
            },
          }),
          isDialogActive: () => false,
          duplicate() {},
          onError() {},
          onUploadError() {},
        }),
      }))

    const first = mount()
    await first.attachments.addAttachments([new File([new Uint8Array([0, 1, 2])], "data.bin")])
    first.dispose()

    const second = mount()
    expect(second.attachments.pending().map((upload) => upload.filename)).toEqual(["data.bin"])

    draft.dispose()
    expect(second.attachments.pending()).toEqual([])
    expect(signal?.aborted).toBe(true)
    second.dispose()
  })

  test("inserts a linked @mention at the caret when pasting an image, but not on drop/picker or non-image pastes", async () => {
    await new Promise<void>((resolveTest, rejectTest) => {
      createRoot((dispose) => {
        const state = target()
        state.capture.set([{ type: "text", content: "Compare", start: 0, end: 7 }], 7)
        let blobCount = 0
        let mentionOnPaste = true

        const attachments = createComposerAttachments({
          capture: () => state.capture,
          editor: () => document.createElement("div"),
          focusEditor() {},
          addPart: () => false,
          setDraggingType() {},
          directory: () => "/repo",
          destination: () => ({
            input: { image: true, pdf: true },
            local: false,
            upload: () => Promise.reject(new Error("native attachments must not upload")),
          }),
          isDialogActive: () => false,
          duplicate() {},
          onError: rejectTest,
          onUploadError: rejectTest,
          store: async (file) => {
            const text = await file.text()

            if (text === "first") return { id: "blob-first", url: "blob:first" }
            const id = `blob-${++blobCount}`

            return { id, url: `blob:${id}` }
          },
          readClipboardImage: async () => new File(["native"], "shot.png", { type: "image/png" }),
          shouldMentionPaste: () => mentionOnPaste,
        })

        const transfer = (file?: File) => {
          const data = new DataTransfer()

          if (file) data.items.add(file)

          return data
        }

        void (async () => {
          // Pasting an image via clipboardData adds a leading space and linked @mention.
          await attachments.handlePaste(
            new ClipboardEvent("paste", {
              cancelable: true,
              clipboardData: transfer(new File(["first"], "shot.png", { type: "image/png" })),
            }),
          )

          // Pasting a second image with the same filename via native clipboard disambiguates to @shot-2.png.
          await attachments.handlePaste(new ClipboardEvent("paste", { cancelable: true, clipboardData: transfer() }))

          // Pasting a PDF attaches without creating a mention.
          await attachments.handlePaste(
            new ClipboardEvent("paste", {
              cancelable: true,
              clipboardData: transfer(new File(["%PDF"], "spec.pdf", { type: "application/pdf" })),
            }),
          )

          // Pasting an already-attached image reuses the existing attachment and inserts another mention.
          await attachments.handlePaste(
            new ClipboardEvent("paste", {
              cancelable: true,
              clipboardData: transfer(new File(["first"], "shot.png", { type: "image/png" })),
            }),
          )

          // Pasting an image while in shell mode attaches without inserting a mention.
          mentionOnPaste = false
          await attachments.handlePaste(
            new ClipboardEvent("paste", {
              cancelable: true,
              clipboardData: transfer(new File(["shell"], "shell.png", { type: "image/png" })),
            }),
          )
          mentionOnPaste = true

          // Adding an image through picker/drop attaches without creating a mention.
          await attachments.addAttachments([new File(["dropped"], "drop.png", { type: "image/png" })])

          const images = state.prompt.prompt.filter((part) => part.type === "image")
          expect(images.map((part) => part.filename)).toEqual([
            "shot.png",
            "shot.png",
            "spec.pdf",
            "shell.png",
            "drop.png",
          ])

          const inline = state.prompt.prompt.filter((part) => part.type !== "image" && part.type !== "path")
          expect(inline).toEqual([
            { type: "text", content: "Compare ", start: 0, end: 8 },
            {
              type: "attachment",
              attachmentID: images[0]!.id,
              filename: "shot.png",
              mime: "image/png",
              content: "@shot.png",
              start: 8,
              end: 17,
            },
            { type: "text", content: " ", start: 17, end: 18 },
            {
              type: "attachment",
              attachmentID: images[1]!.id,
              filename: "shot.png",
              mime: "image/png",
              content: "@shot-2.png",
              start: 18,
              end: 29,
            },
            { type: "text", content: " ", start: 29, end: 30 },
            {
              type: "attachment",
              attachmentID: images[0]!.id,
              filename: "shot.png",
              mime: "image/png",
              content: "@shot.png",
              start: 30,
              end: 39,
            },
            { type: "text", content: " ", start: 39, end: 40 },
          ])
          expect(state.prompt.cursor).toBe(40)
          dispose()
          resolveTest()
        })().catch((error) => {
          dispose()
          rejectTest(error)
        })
      })
    })
  })
})
