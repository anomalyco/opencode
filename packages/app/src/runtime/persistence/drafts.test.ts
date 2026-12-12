import { afterEach, beforeEach, describe, expect, jest, test } from "bun:test"
import {
  blobDataUrl,
  createDraftStore,
  draftTextChunk,
  draftTextThreshold,
  resolveBlobUrl,
  setMediaBlobLoader,
} from "./drafts"

function memoryDriver() {
  const documents = new Map<string, string>()
  const blobs = new Map<string, Blob>()
  let puts = 0

  return {
    documents,
    blobs,
    puts: () => puts,
    driver: {
      get: async (key: string) => documents.get(key) ?? null,
      // Like the real stores: report referenced blobs that are not held; a strict write with any
      // missing is refused.
      set: async (key: string, value: string, strict: boolean) => {
        const ids = new Set<string>()
        // oxlint-disable anti-slop/no-runtime-typeof, anti-slop/no-unknown-parameters -- mirrors the stores' scan of opaque serialized documents
        JSON.parse(value, (_key, item) => {
          if (item?.blob && typeof item.blob.id === "string") ids.add(item.blob.id)

          if (item?.blob && Array.isArray(item.blob.ids)) item.blob.ids.forEach((id: unknown) => ids.add(String(id)))
          // oxlint-enable anti-slop/no-runtime-typeof, anti-slop/no-unknown-parameters

          return item
        })
        const missing = [...ids].filter((id) => !blobs.has(id))

        if (!strict || missing.length === 0) documents.set(key, value)

        return missing
      },
      remove: async (key: string) => void documents.delete(key),
      putBlob: async (blob: Blob) => {
        puts++
        const id = `blob-${await blob.text().then((text) => Bun.hash(text).toString(16))}`
        blobs.set(id, blob)

        return id
      },
      getBlob: async (id: string) => blobs.get(id) ?? null,
    },
  }
}

const large = "x".repeat(draftTextThreshold)

const paste = Array.from({ length: 3 * draftTextChunk }, (_, i) => String.fromCharCode(97 + (i % 26))).join("")

describe("draft store text externalization", () => {
  test("large strings become chunk lists and small ones stay inline", async () => {
    const memory = memoryDriver()
    const store = createDraftStore(memory.driver)
    await store.setDocument("doc", {
      prompt: [
        { type: "text", content: paste },
        { type: "text", content: "hi" },
      ],
    })
    const stored = JSON.parse(memory.documents.get("doc")!)
    expect(stored.prompt[0].content.blob.kind).toBe("text")
    expect(stored.prompt[0].content.blob.ids).toHaveLength(3)
    expect(stored.prompt[1].content).toBe("hi")
    expect(memory.documents.get("doc")!.length).toBeLessThan(400)

    const chunks = await Promise.all(
      stored.prompt[0].content.blob.ids.map((id: string) => memory.blobs.get(id)!.text()),
    )

    expect(chunks.join("")).toBe(paste)
    await store.setItem("serialized", JSON.stringify({ prompt: [{ type: "text", content: large }] }))
    expect(JSON.parse(memory.documents.get("serialized")!).prompt[0].content.blob.ids).toHaveLength(1)
  })

  test("appending to a large string re-uploads only the final chunk", async () => {
    const memory = memoryDriver()
    const store = createDraftStore(memory.driver)
    await store.setDocument("doc", { prompt: [{ type: "text", content: paste }] })
    expect(memory.puts()).toBe(3)
    await store.setDocument("doc", { prompt: [{ type: "text", content: `${paste}!` }] })
    expect(memory.puts()).toBe(4)
    await store.setDocument("doc", { prompt: [{ type: "text", content: `${paste}!` }], cursor: 1 })
    expect(memory.puts()).toBe(4)
  })

  test("reads join the chunks again and reuse cached content", async () => {
    const memory = memoryDriver()
    const store = createDraftStore(memory.driver)
    await store.setDocument("doc", { prompt: [{ type: "text", content: paste }] })
    const fresh = createDraftStore(memory.driver)
    expect(JSON.parse((await fresh.getItem("doc"))!)).toEqual({ prompt: [{ type: "text", content: paste }] })
    memory.blobs.clear()
    expect(JSON.parse((await fresh.getItem("doc"))!)).toEqual({ prompt: [{ type: "text", content: paste }] })
  })

  test("a missing chunk decodes to empty text instead of failing the document", async () => {
    const memory = memoryDriver()
    memory.documents.set(
      "doc",
      JSON.stringify({ prompt: [{ type: "text", content: { blob: { kind: "text", ids: ["gone"] } } }] }),
    )
    const store = createDraftStore(memory.driver)
    expect(JSON.parse((await store.getItem("doc"))!)).toEqual({ prompt: [{ type: "text", content: "" }] })
  })

  test("a cached chunk id the store no longer holds is uploaded again on the next save", async () => {
    const memory = memoryDriver()
    const store = createDraftStore(memory.driver)
    await store.setDocument("doc", { prompt: [{ type: "text", content: large }] })
    const [id] = JSON.parse(memory.documents.get("doc")!).prompt[0].content.blob.ids
    await store.setDocument("doc", { prompt: [{ type: "text", content: `${large}!` }] })
    // Another tab collected the chunk for `large` while this tab still caches its id.
    memory.blobs.clear()
    // Undo republishes the cached id; the write reports it missing and the chunk is uploaded again.
    await store.setDocument("doc", { prompt: [{ type: "text", content: large }] })
    expect(memory.puts()).toBe(3)
    const fresh = createDraftStore(memory.driver)
    expect(JSON.parse((await fresh.getItem("doc"))!).prompt[0].content).toBe(large)
    expect(memory.blobs.has(id)).toBe(true)
  })

  test("an image reference whose blob was collected is restored from its object url", async () => {
    const memory = memoryDriver()
    const store = createDraftStore(memory.driver)
    const image = await store.putBlob(new Blob([new Uint8Array([1, 2, 3])], { type: "image/png" }))
    // The composer kept this reference (for example in its history) while the store collected the bytes.
    memory.blobs.clear()
    await store.setDocument("doc", { prompt: [{ type: "image", blob: { id: image.id, url: image.url } }] })
    expect(memory.blobs.has(image.id)).toBe(true)
    expect(new Uint8Array(await memory.blobs.get(image.id)!.arrayBuffer())).toEqual(new Uint8Array([1, 2, 3]))
  })

  test("a pasted file stays readable after its file on disk is deleted", async () => {
    // Clipboard tools hand over temp files and delete them on the next copy; reads then fail.
    class DiskFile extends File {
      gone = false

      private check() {
        if (this.gone) throw new DOMException("file is gone", "NotReadableError")
      }

      override arrayBuffer() {
        this.check()

        return super.arrayBuffer()
      }

      override text() {
        this.check()

        return super.text()
      }

      override stream() {
        this.check()

        return super.stream()
      }

      override slice(...args: Parameters<File["slice"]>) {
        this.check()

        return super.slice(...args)
      }
    }

    const memory = memoryDriver()
    const store = createDraftStore(memory.driver)
    const file = new DiskFile([new Uint8Array([1, 2, 3])], "1793877187508_d.png", { type: "image/png" })
    const image = await store.putBlob(file)
    file.gone = true
    // happy-dom's FileReader reads a blob's internal buffer, so only a public read can notice the deleted file.
    expect(new Uint8Array(await memory.blobs.get(image.id)!.arrayBuffer())).toEqual(new Uint8Array([1, 2, 3]))
    expect(await blobDataUrl(image, "image/png")).toBe("data:image/png;base64,AQID")
  })

  test("the previous document stays visible until missing blobs are restored", async () => {
    const memory = memoryDriver()
    const store = createDraftStore(memory.driver)
    await store.setDocument("doc", { prompt: [{ type: "text", content: large }] })
    await store.setDocument("doc", { prompt: [{ type: "text", content: `${large}!` }] })
    const before = memory.documents.get("doc")
    memory.blobs.clear()
    // Hold the repair upload: while it is pending, another reader must still see the old document.
    const gate = Promise.withResolvers<void>()
    const putBlob = memory.driver.putBlob
    memory.driver.putBlob = async (blob) => {
      await gate.promise

      return putBlob(blob)
    }

    const saving = store.setDocument("doc", { prompt: [{ type: "text", content: large }] })
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(memory.documents.get("doc")).toBe(before)
    gate.resolve()
    await saving
    expect(JSON.parse(memory.documents.get("doc")!).prompt[0].content.blob.ids).toHaveLength(1)
    const fresh = createDraftStore(memory.driver)
    expect(JSON.parse((await fresh.getItem("doc"))!).prompt[0].content).toBe(large)
  })

  test("references are renamed when a restored blob comes back under a different id", async () => {
    const memory = memoryDriver()
    // A store without WebCrypto assigns a fresh id to every upload.
    let counter = 0
    memory.driver.putBlob = async (blob) => {
      const id = `random-${counter++}`
      memory.blobs.set(id, blob)

      return id
    }

    const store = createDraftStore(memory.driver)
    const image = await store.putBlob(new Blob([new Uint8Array([7])], { type: "image/png" }))
    await store.setDocument("doc", {
      prompt: [
        { type: "text", content: paste },
        { type: "image", blob: image },
      ],
    })
    const original = JSON.parse(memory.documents.get("doc")!)
    memory.blobs.clear()
    await store.setDocument("doc", {
      prompt: [
        { type: "text", content: paste },
        { type: "image", blob: image },
      ],
    })
    const restored = JSON.parse(memory.documents.get("doc")!)
    expect(restored.prompt[0].content.blob.ids).not.toEqual(original.prompt[0].content.blob.ids)
    expect(restored.prompt[1].blob.id).not.toBe(original.prompt[1].blob.id)

    for (const id of [...restored.prompt[0].content.blob.ids, restored.prompt[1].blob.id])
      expect(memory.blobs.has(id)).toBe(true)
    const fresh = createDraftStore(memory.driver)
    const read = JSON.parse((await fresh.getItem("doc"))!)
    expect(read.prompt[0].content).toBe(paste)
    expect(read.prompt[1].blob.id).toBe(restored.prompt[1].blob.id)
    // The renamed ids are what later encodes publish, so saves of the still-live references (the
    // composer keeps the original image id) upload nothing and keep one stable image id.
    const puts = counter

    for (const cursor of [1, 2, 3]) {
      await store.setDocument("doc", {
        prompt: [
          { type: "text", content: paste },
          { type: "image", blob: image },
        ],
        cursor,
      })
      expect(JSON.parse(memory.documents.get("doc")!).prompt[1].blob.id).toBe(restored.prompt[1].blob.id)
    }

    expect(counter).toBe(puts)
  })

  test("chunk boundaries never split a surrogate pair", async () => {
    const memory = memoryDriver()
    const store = createDraftStore(memory.driver)
    const text = "x".repeat(draftTextChunk - 1) + "😀tail"
    await store.setDocument("doc", { prompt: [{ type: "text", content: text }] })
    const stored = JSON.parse(memory.documents.get("doc")!)
    const bytes = await Promise.all(stored.prompt[0].content.blob.ids.map((id: string) => memory.blobs.get(id)!.text()))
    expect(bytes.join("")).toBe(text)
    expect(bytes[0]!.length).toBe(draftTextChunk + 1)
    const fresh = createDraftStore(memory.driver)
    expect(JSON.parse((await fresh.getItem("doc"))!).prompt[0].content).toBe(text)
  })

  test("a failed chunk upload is retried on the next save instead of being reused", async () => {
    const memory = memoryDriver()
    let failNext = true
    const putBlob = memory.driver.putBlob
    memory.driver.putBlob = async (blob) => {
      if (failNext) {
        failNext = false
        throw new Error("offline")
      }

      return putBlob(blob)
    }

    const store = createDraftStore(memory.driver)
    await expect(store.setDocument("doc", { prompt: [{ type: "text", content: paste }] })).rejects.toThrow("offline")
    await store.setDocument("doc", { prompt: [{ type: "text", content: `${paste}!` }] })
    const fresh = createDraftStore(memory.driver)
    expect(JSON.parse((await fresh.getItem("doc"))!).prompt[0].content).toBe(`${paste}!`)
  })
})

describe("draft store image retention", () => {
  const image = (byte: number) => new Blob([new Uint8Array(6).fill(byte)], { type: "image/png" })

  const fresh = (grace = 0) => {
    const memory = memoryDriver()

    return { memory, store: createDraftStore(memory.driver, { grace }) }
  }

  // Release timers run on fake timers. A tick lets the store's pending promise work schedule its timers (setImmediate
  // stays real), then fires timers until none is left, letting the work each one starts finish.
  beforeEach(() => {
    jest.useFakeTimers()
  })

  afterEach(async () => {
    await tick()
    jest.useRealTimers()
  })

  const turn = () => new Promise((resolve) => setImmediate(resolve))

  const tick = async () => {
    await turn()

    while (jest.getTimerCount() > 0) {
      jest.runOnlyPendingTimers()
      await turn()
    }
  }

  // An image with no object URL left gets a new one when its bytes are uploaded again.
  const released = async (store: ReturnType<typeof createDraftStore>, byte: number, url: string) =>
    (await store.putBlob(image(byte))).url !== url

  test("an uploaded image no document references is released after the grace", async () => {
    const { store } = fresh()
    const orphan = await store.putBlob(image(1))
    await tick()
    expect(await released(store, 1, orphan.url)).toBe(true)
  })

  test("an image referenced within the grace is kept", async () => {
    const { store } = fresh(50)
    const pasted = await store.putBlob(image(2))
    await store.setDocument("pinned", { prompt: [{ type: "image", blob: pasted }] })
    jest.advanceTimersByTime(80)
    expect(await released(store, 2, pasted.url)).toBe(false)
  })

  test("saving a document without an image or removing the document releases it", async () => {
    const { store } = fresh()
    const dropped = await store.putBlob(image(3))
    const removed = await store.putBlob(image(4))
    await store.setDocument("edited", { prompt: [{ type: "image", blob: dropped }] })
    await store.setDocument("closed", { prompt: [{ type: "image", blob: removed }] })
    await tick()
    expect(await released(store, 3, dropped.url)).toBe(false)
    expect(await released(store, 4, removed.url)).toBe(false)
    await store.setDocument("edited", { prompt: [{ type: "text", content: "typed over it" }] })
    await store.removeItem("closed")
    await tick()
    expect(await released(store, 3, dropped.url)).toBe(true)
    expect(await released(store, 4, removed.url)).toBe(true)
  })

  test("an image referenced by two documents survives until both drop it", async () => {
    const { store } = fresh()
    const shared = await store.putBlob(image(5))
    await store.setDocument("composer", { prompt: [{ type: "image", blob: shared }] })
    await store.setDocument("history", { entries: [{ prompt: [{ type: "image", blob: shared }] }] })
    await store.setDocument("composer", { prompt: [] })
    await tick()
    expect(await released(store, 5, shared.url)).toBe(false)
    await store.setDocument("history", { entries: [] })
    await tick()
    expect(await released(store, 5, shared.url)).toBe(true)
  })

  test("loading a document pins the images it references without fetching their bytes", async () => {
    const { memory, store } = fresh()
    const reads: string[] = []
    const getBlob = memory.driver.getBlob
    memory.driver.getBlob = (id) => {
      reads.push(id)

      return getBlob(id)
    }

    const id = await memory.driver.putBlob(image(6))
    memory.documents.set("loaded", JSON.stringify({ prompt: [{ type: "image", blob: { id } }] }))
    const loaded = JSON.parse((await store.getItem("loaded"))!).prompt[0].blob
    expect(loaded).toEqual({ id })
    expect(reads).toEqual([])
    // The first consumer that shows or sends the image loads it; the pin from the load keeps it.
    const url = (await resolveBlobUrl(loaded))!
    expect(url.startsWith("blob:")).toBe(true)
    expect(reads).toEqual([id])
    expect(await resolveBlobUrl(loaded)).toBe(url)
    expect(reads).toEqual([id])
    await tick()
    expect(await released(store, 6, url)).toBe(false)
    await store.removeItem("loaded")
    await tick()
    expect(await released(store, 6, url)).toBe(true)
  })

  test("a reference to bytes the store no longer holds resolves to nothing", async () => {
    fresh()
    expect(await resolveBlobUrl({ id: "gone" })).toBeUndefined()
  })

  test("a save that takes longer than the grace keeps the image it writes", async () => {
    const { memory, store } = fresh(10)
    const pasted = await store.putBlob(image(7))
    const gate = Promise.withResolvers<void>()
    const set = memory.driver.set
    memory.driver.set = async (key, value, strict) => {
      await gate.promise

      return set(key, value, strict)
    }

    const saving = store.setDocument("slow", { prompt: [{ type: "image", blob: pasted }] })
    jest.advanceTimersByTime(40)
    gate.resolve()
    await saving
    await tick()
    expect(await released(store, 7, pasted.url)).toBe(false)
  })

  test("a load that resolves after a save replaced the image does not release the new one", async () => {
    const { memory, store } = fresh()
    const old = await memory.driver.putBlob(image(8))
    memory.documents.set("raced", JSON.stringify({ prompt: [{ type: "image", blob: { id: old } }] }))
    const gate = Promise.withResolvers<void>()
    const get = memory.driver.get
    memory.driver.get = async (key) => {
      const value = await get(key)
      await gate.promise

      return value
    }

    const loading = store.getItem("raced")
    const pasted = await store.putBlob(image(9))
    await store.setDocument("raced", { prompt: [{ type: "image", blob: pasted }] })
    gate.resolve()
    await loading
    await tick()
    expect(await released(store, 9, pasted.url)).toBe(false)
  })

  test("an image a store's document references resolves through that store after another store is created", async () => {
    const first = fresh()
    const id = await first.memory.driver.putBlob(image(10))
    first.memory.documents.set("loaded", JSON.stringify({ prompt: [{ type: "image", blob: { id } }] }))
    await first.store.getItem("loaded")
    fresh()
    expect((await resolveBlobUrl({ id }))?.startsWith("blob:")).toBe(true)
    expect(await resolveBlobUrl({ id: "gone" })).toBeUndefined()
  })
})

describe("draft store media refs", () => {
  const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
  const pngDataUrl = `data:image/png;base64,${png}`

  // A server's media blobs, served through the authenticated loader the way the media cache does.
  const serveMedia = (key: string, blobs: Map<string, string>) => {
    const loads: string[] = []
    setMediaBlobLoader(key, async (uri) => {
      loads.push(uri)

      return blobs.get(uri.slice("media:".length))
    })

    return { loads, close: () => setMediaBlobLoader(key, undefined) }
  }

  test("a media:<hash> ref is saved with its bytes, restored, and submitted as bytes after the server sweeps it", async () => {
    const hash = "a".repeat(64)
    const ref = `media:${hash}`
    const server = new Map([[hash, pngDataUrl]])
    const media = serveMedia("srv-draft-media", server)

    try {
      const memory = memoryDriver()
      const store = createDraftStore(memory.driver)
      // The composer holds the URL-neutral ref a restored message carries; `media:` is never fetched directly.
      const live = { id: ref, url: ref }
      await store.setDocument("doc", { prompt: [{ type: "image", mime: "image/png", blob: live }] })

      const stored = JSON.parse(memory.documents.get("doc")!).prompt[0].blob
      expect(stored.id).not.toContain("media:")
      expect(Buffer.from(await memory.blobs.get(stored.id)!.arrayBuffer()).toString("base64")).toBe(png)
      expect(media.loads).toEqual([ref])

      // Later saves reuse the draft's copy instead of loading the blob again.
      await store.setDocument("doc", { prompt: [{ type: "image", mime: "image/png", blob: live }], cursor: 1 })
      expect(JSON.parse(memory.documents.get("doc")!).prompt[0].blob.id).toBe(stored.id)
      expect(media.loads).toEqual([ref])

      // GC: the inbox item or message that referenced the blob is gone and the server swept it.
      server.delete(hash)

      const restored = JSON.parse((await createDraftStore(memory.driver).getItem("doc"))!).prompt[0].blob
      expect(restored.id).toBe(stored.id)
      expect(await blobDataUrl(restored, "image/png")).toBe(pngDataUrl)
      expect(await blobDataUrl(live, "image/png")).toBe(pngDataUrl)
      expect(media.loads).toEqual([ref])
    } finally {
      media.close()
    }
  })

  test("a media ref no server can serve saves without failing and submits as the ref", async () => {
    const ref = `media:${"b".repeat(64)}`
    const media = serveMedia("srv-draft-media-gone", new Map())
    const error = console.error
    console.error = () => {}

    try {
      const memory = memoryDriver()
      const store = createDraftStore(memory.driver)
      await store.setDocument("doc", { prompt: [{ type: "image", mime: "image/png", blob: { id: ref, url: ref } }] })
      expect(JSON.parse(memory.documents.get("doc")!).prompt[0].blob).toEqual({ id: ref })
      expect(await resolveBlobUrl({ id: ref, url: ref })).toBeUndefined()
      expect(await blobDataUrl({ id: ref, url: ref }, "image/png")).toBe(ref)
    } finally {
      console.error = error
      media.close()
    }
  })
})
