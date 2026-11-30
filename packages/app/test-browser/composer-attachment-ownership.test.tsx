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

  test("marks only local native images that the model reads and fit inline for file URIs", async () => {
    await new Promise<void>((resolveTest, rejectTest) => {
      createRoot((dispose) => {
        const first = target()
        let input = { image: true, pdf: true }

        const attachments = createComposerAttachments({
          capture: () => first.capture,
          editor: () => document.createElement("div"),
          focusEditor() {},
          addPart: () => false,
          setDraggingType() {},
          directory: () => "C:/repo",
          destination: () => ({
            input,
            local: true,
            upload: () => Promise.reject(new Error("native attachments must not upload")),
          }),
          isDialogActive: () => false,
          duplicate() {},
          onError: rejectTest,
          onUploadError: rejectTest,
          getPathForFile: (file) => `C:/repo/${file.name}`,
          store: () => Promise.reject(new Error("native attachments must not store")),
        })

        const small = new File(["image"], "small.png", { type: "image/png" })
        const large = new File([new Uint8Array(20 * 1024 * 1024 + 1)], "large.png", { type: "image/png" })

        void (async () => {
          await attachments.addAttachments([small, large])
          input = { image: false, pdf: false }
          await attachments.addAttachments([new File(["image"], "unsupported.png", { type: "image/png" })])
        })().then(() => {
          const paths = first.prompt.prompt.filter((part) => part.type === "path")

          expect(paths.map((part) => ({ filename: part.filename, media: part.media }))).toEqual([
            { filename: "small.png", media: "file" },
            { filename: "large.png", media: undefined },
            { filename: "unsupported.png", media: undefined },
          ])
          dispose()
          resolveTest()
        }, rejectTest)
      })
    })
  })

  test("keeps remote native images inline without uploading", async () => {
    await new Promise<void>((resolveTest, rejectTest) => {
      createRoot((dispose) => {
        const first = target()

        const attachments = createComposerAttachments({
          capture: () => first.capture,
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
          store: () => Promise.resolve({ id: "blob-remote", url: "blob:remote" }),
        })

        void attachments.addAttachments([new File(["image"], "image.png", { type: "image/png" })]).then(() => {
          expect(first.prompt.prompt.some((part) => part.type === "image" && part.blob.id === "blob-remote")).toBe(true)
          expect(first.prompt.prompt.some((part) => part.type === "path")).toBe(false)
          dispose()
          resolveTest()
        }, rejectTest)
      })
    })
  })

  test("keeps clipboard images without a local source path inline", async () => {
    await new Promise<void>((resolveTest, rejectTest) => {
      createRoot((dispose) => {
        const first = target()

        const attachments = createComposerAttachments({
          capture: () => first.capture,
          editor: () => document.createElement("div"),
          focusEditor() {},
          addPart: () => false,
          setDraggingType() {},
          directory: () => "C:/repo",
          destination: () => ({
            input: { image: true, pdf: true },
            local: true,
            upload: () => Promise.reject(new Error("native attachments must not upload")),
          }),
          isDialogActive: () => false,
          duplicate() {},
          onError: rejectTest,
          onUploadError: rejectTest,
          getPathForFile: () => "",
          store: () => Promise.resolve({ id: "blob-clip", url: "blob:clip" }),
        })

        void attachments.addAttachments([new File(["image"], "clipboard.png", { type: "image/png" })], undefined, true).then(() => {
          expect(first.prompt.prompt.some((part) => part.type === "image" && part.blob.id === "blob-clip")).toBe(true)
          expect(first.prompt.prompt.some((part) => part.type === "path")).toBe(false)
          dispose()
          resolveTest()
        }, rejectTest)
      })
    })
  })
})
