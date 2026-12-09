import { describe, expect, test } from "bun:test"
import { resolveObjectURL } from "node:buffer"
import { resolveBlobUrl, setMediaBlobLoader } from "../persistence/drafts"
import { createApiForServer } from "./api"
import { readLocalImage } from "./image"
import { createMediaCache } from "./media"
import { createToolFileCache } from "./tool-file"

function setup(
  respond: (init?: RequestInit) => Response | Promise<Response> = () => new Response(new Uint8Array([0, 127, 255])),
) {
  const requests: Array<{ url: URL; init?: RequestInit }> = []

  const api = createApiForServer({
    server: { url: "https://server.example:4096", password: "secret" },
    // SAFETY: the API client only calls fetch with a URL and init, which this stub accepts.
    fetch: (async (input: string | URL | Request, init?: RequestInit) => {
      requests.push({ url: new URL(input instanceof Request ? input.url : input), init })

      return respond(init)
    }) as typeof fetch,
  })

  return { api, requests }
}

describe("readLocalImage", () => {
  test.each([
    ["images/screen #1 + 50% ?.PNG", "/workspace/project", "images/screen%20%231%20%2B%2050%25%20%3F.PNG"],
    ["C:/tmp/opencode/screen #1.png", "C:/tmp/opencode/", "screen%20%231.png"],
    ["d:/screen.png", "d:/", "screen.png"],
    ["D:/charts/screen.png", "D:/charts/", "screen.png"],
    ["Z:/charts/screen.png", "Z:/charts/", "screen.png"],
    ["C:\\Users\\me\\screen #1.png", "C:/Users/me/", "screen%20%231.png"],
    ["/tmp/opencode/screen #1.png", "/tmp/opencode/", "screen%20%231.png"],
    ["/screen.png", "/", "screen.png"],
  ])("reads %s with the correct location and authentication", async (path, directory, encoded) => {
    const { api, requests } = setup()
    const signal = new AbortController().signal
    const blob = await readLocalImage(api, "/workspace/project", path, signal)

    expect(blob).toBeInstanceOf(Blob)
    expect(blob?.type).toBe("image/png")
    expect(new Uint8Array(await blob!.arrayBuffer())).toEqual(new Uint8Array([0, 127, 255]))
    expect(requests).toHaveLength(1)
    expect(requests[0].url.origin).toBe("https://server.example:4096")
    expect(requests[0].url.pathname).toBe(`/api/fs/read/${encoded}`)
    expect([...requests[0].url.searchParams]).toEqual([["location[directory]", directory]])
    expect(requests[0].init?.method).toBe("GET")
    expect(new Headers(requests[0].init?.headers).get("authorization")).toBe(`Basic ${btoa("opencode:secret")}`)
    expect(new Headers(requests[0].init?.headers).has("x-opencode-capabilities")).toBe(false)
    expect(requests[0].init?.signal).toBe(signal)
  })

  test("reads a machine path through the machine file route with authentication", async () => {
    const { api, requests } = setup()
    const blob = await readLocalImage(api, "/repo", "win:C:/Users/me/screen #1.png", new AbortController().signal)

    expect(blob?.type).toBe("image/png")
    expect(requests[0].url.pathname).toBe("/api/experimental/machine/file/read")
    expect([...requests[0].url.searchParams]).toEqual([["path", "win:C:/Users/me/screen #1.png"]])
    expect(new Headers(requests[0].init?.headers).get("authorization")).toBe(`Basic ${btoa("opencode:secret")}`)
  })

  test("preserves literal percent escapes and encodes the supplied relative location", async () => {
    const { api, requests } = setup()
    await readLocalImage(api, "C:/project #1 + 50%", "images/literal%20name.png", new AbortController().signal)

    expect(requests[0].url.href).toBe(
      "https://server.example:4096/api/fs/read/images/literal%2520name.png?location%5Bdirectory%5D=C%3A%2Fproject+%231+%2B+50%25",
    )
  })

  test.each([
    ["png", "image/png"],
    ["jpeg", "image/jpeg"],
    ["JPG", "image/jpeg"],
    ["gif", "image/gif"],
    ["webp", "image/webp"],
    ["SVG", "image/svg+xml"],
    ["avif", "image/avif"],
    ["bmp", "image/bmp"],
    ["ico", "image/x-icon"],
  ])("uses the MIME type for .%s rather than the response header", async (extension, type) => {
    const { api } = setup(
      () => new Response("image bytes", { headers: { "content-type": "application/octet-stream" } }),
    )

    const blob = await readLocalImage(api, "/repo", `image.${extension}`, new AbortController().signal)
    expect(blob?.type).toBe(type)
    expect(await blob?.text()).toBe("image bytes")
  })

  test.each([
    "https://example.com/image.png",
    "HTTP://example.com/image.png",
    "file:///tmp/image.png",
    "data:image/png;base64,image.png",
    "blob:https://example.com/image.png",
    "custom+scheme:image.png",
    "gpu:image.png",
    "gpu:~/image.txt",
    "C:image.png",
    "//server/share/image.png",
    "\\\\server\\share\\image.png",
    "//?/C:/image.png",
    "///server/share/image.png",
    "image.txt",
    "image.html",
    "image.constructor",
    "image.png.txt",
    "image",
    "images.png/image",
    "image.png/",
    "",
  ])("does not request unsupported input %s", async (path) => {
    const { api, requests } = setup()
    expect(await readLocalImage(api, "/repo", path, new AbortController().signal)).toBeUndefined()
    expect(requests).toHaveLength(0)
  })

  // oxlint-disable anti-slop-effect/no-manual-tagged-construction -- these are the JSON error bodies the server sends
  test.each([
    [400, { _tag: "RequestError", message: "Cannot read image" }],
    [401, { _tag: "RequestError", message: "Cannot read image" }],
    [404, { _tag: "FileNotFoundError", path: "image.png", message: "File not found: image.png" }],
  ])("propagates declared API errors (%s)", async (status, error) => {
    // oxlint-enable anti-slop-effect/no-manual-tagged-construction
    const { api } = setup(() => Response.json(error, { status }))
    await expect(readLocalImage(api, "/repo", "image.png", new AbortController().signal)).rejects.toMatchObject(error)
  })

  test("does not turn an unexpected HTTP status or a transport failure into a Blob", async () => {
    const unexpected = setup(() => new Response("Not an image", { status: 500 }))
    await expect(
      readLocalImage(unexpected.api, "/repo", "image.png", new AbortController().signal),
    ).rejects.toMatchObject({ reason: "UnexpectedStatus", cause: { status: 500 } })

    const error = new Error("Connection lost")
    const lost = setup(() => Promise.reject(error))
    await expect(readLocalImage(lost.api, "/repo", "image.png", new AbortController().signal)).rejects.toMatchObject({
      reason: "Transport",
      cause: error,
    })
  })

  test("forwards cancellation to an in-flight fetch", async () => {
    const controller = new AbortController()

    const { api, requests } = setup(
      (init) =>
        new Promise((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () => reject(init.signal?.reason), { once: true })
        }),
    )

    const result = readLocalImage(api, "/repo", "image.png", controller.signal)
    expect(requests[0].init?.signal).toBe(controller.signal)
    controller.abort()
    await expect(result).rejects.toMatchObject({ reason: "Transport", cause: controller.signal.reason })
  })

  test("createMediaCache keeps every object URL it handed out valid until dispose", async () => {
    const { api } = setup(() => new Response(new Uint8Array([137, 80, 78, 71])))
    const cache = createMediaCache(() => api)
    const hashes = Array.from({ length: 200 }, (_, index) => index.toString(16).padStart(64, "0"))
    const first = await cache.load(`media:${hashes[0]}`, "image/png")

    await Promise.all(hashes.map((hash) => cache.load(`media:${hash}`, "image/png")))

    expect(cache.peek(`media:${hashes[0]}`, "image/png")).toBe(first)
    expect(await resolveObjectURL(first!)?.bytes()).toEqual(new Uint8Array([137, 80, 78, 71]))
    cache.dispose()
    expect(cache.peek(`media:${hashes[0]}`, "image/png")).toBeUndefined()
    expect(resolveObjectURL(first!)).toBeUndefined()
  })

  test("createMediaCache fetches media:<hash> refs from /api/experimental/media/:hash with auth and checks disposed before createObjectURL", async () => {
    const hashA = "e".repeat(64)
    const hashB = "f".repeat(64)
    const { api, requests } = setup(() => new Response(new Uint8Array([137, 80, 78, 71])))
    const cache = createMediaCache(() => api)

    try {
      expect(cache.peek(`media:${hashA}`, "image/png")).toBeUndefined()

      const [first, second] = await Promise.all([
        cache.load(`media:${hashA}`, "image/png"),
        cache.load(`media:${hashA}`, "image/png"),
      ])

      expect(first).toStartWith("blob:")
      expect(second).toBe(first)
      expect(cache.peek(`media:${hashA}`, "image/png")).toBe(first)
      expect(requests).toHaveLength(1)
      expect(requests[0].url.pathname).toBe(`/api/experimental/media/${hashA}`)
      expect(new Headers(requests[0].init?.headers).get("authorization")).toBe(`Basic ${btoa("opencode:secret")}`)

      const urlB = await cache.load(`media:${hashB}`, "image/png")
      expect(urlB).toStartWith("blob:")
      expect(cache.peek(`media:${hashB}`, "image/png")).toBe(urlB)
      expect(cache.peek(`media:${hashA}`, "image/png")).toBe(first)
    } finally {
      cache.dispose()
    }

    // Disposing while a fetch is in flight does not create or cache an object URL
    let resolveFetch!: (response: Response) => void
    const delayed = setup(() => new Promise<Response>((resolve) => (resolveFetch = resolve)))
    const delayedCache = createMediaCache(() => delayed.api)
    const pending = delayedCache.load(`media:${hashA}`, "image/png")
    delayedCache.dispose()
    resolveFetch(new Response(new Uint8Array([1, 2, 3])))
    expect(await pending).toBeUndefined()
    expect(delayedCache.peek(`media:${hashA}`, "image/png")).toBeUndefined()

    // Per-server draft loader keying and cleanup
    setMediaBlobLoader("srv-1", async (uri) => `blob:srv1:${uri}`)
    setMediaBlobLoader("srv-2", async (uri) => `blob:srv2:${uri}`)
    expect(await resolveBlobUrl({ id: `media:${hashA}`, server: "srv-1" })).toBe(`blob:srv1:media:${hashA}`)
    expect(await resolveBlobUrl({ id: `media:${hashA}`, server: "srv-2" })).toBe(`blob:srv2:media:${hashA}`)
    setMediaBlobLoader("srv-2", undefined)
    expect(await resolveBlobUrl({ id: `media:${hashA}` })).toBe(`blob:srv1:media:${hashA}`)
    setMediaBlobLoader("srv-1", undefined)
    expect(await resolveBlobUrl({ id: `media:${hashA}` })).toBeUndefined()
  })

  test("createToolFileCache reads files the store dropped again from their message, once per message", async () => {
    const hash = "c".repeat(64)

    const message = {
      type: "assistant",
      id: "msg_1",
      content: [
        {
          type: "tool",
          id: "call_1",
          name: "execute",
          state: {
            status: "completed",
            input: {},
            content: [
              { type: "text", text: "2 screenshots" },
              { type: "file", mime: "image/png", uri: `data:image/png;base64,${btoa("\x89PNG")}` },
              { type: "file", mime: "image/png", uri: `media:${hash}` },
            ],
          },
          time: { created: 1 },
        },
      ],
      time: { created: 1, completed: 2 },
    }

    const { api, requests } = setup(() =>
      requests.at(-1)?.url.pathname.includes("/message/")
        ? Response.json({ data: message })
        : new Response(new Uint8Array([1, 2, 3])),
    )

    const media = createMediaCache(() => api)
    const cache = createToolFileCache(() => api, media)
    const input = { sessionID: "ses_1", messageID: "msg_1", callID: "call_1", mime: "image/png" }

    const [inline, stored] = await Promise.all([cache.load({ ...input, index: 1 }), cache.load({ ...input, index: 2 })])

    expect(requests.map((request) => request.url.pathname)).toEqual([
      "/api/session/ses_1/message/msg_1",
      `/api/experimental/media/${hash}`,
    ])
    expect(await resolveObjectURL(inline!)?.bytes()).toEqual(new Uint8Array([137, 80, 78, 71]))
    expect(await resolveObjectURL(stored!)?.bytes()).toEqual(new Uint8Array([1, 2, 3]))
    expect(cache.peek("call_1", 1)).toBe(inline)
    expect(await cache.load({ ...input, index: 0 })).toBeUndefined()
    cache.dispose()
    media.dispose()
    expect(resolveObjectURL(inline!)).toBeUndefined()
  })

  test.each([
    ["mp4", "video/mp4"],
    ["MOV", "video/quicktime"],
    ["webm", "video/webm"],
    ["mp3", "audio/mpeg"],
    ["wav", "audio/wav"],
    ["m4a", "audio/mp4"],
  ])("reads .%s media as %s", async (extension, type) => {
    const { api } = setup()

    const blob = await readLocalImage(api, "/repo", `out/clip.${extension}`, new AbortController().signal, {
      media: true,
    })

    expect(blob?.type).toBe(type)
  })

  test("reads no video or audio unless asked, as other hosts such as the composer only show images", async () => {
    const { api, requests } = setup()

    expect(await readLocalImage(api, "/repo", "out/clip.mp4", new AbortController().signal)).toBeUndefined()
    expect(requests).toHaveLength(0)
  })

  // Each row: the path an agent wrote, then every place read in order as [location, path] until one has the file.
  test.each([
    [
      "/out/demo.mp4",
      [
        ["/out/", "demo.mp4"],
        ["/work/app", "out/demo.mp4"],
      ],
    ],
    [
      "app/out/demo.mp4",
      [
        ["/work/app", "app/out/demo.mp4"],
        ["/work/app", "out/demo.mp4"],
      ],
    ],
    [
      "/sandbox/app/out/demo.mp4",
      [
        ["/sandbox/app/out/", "demo.mp4"],
        ["/work/app", "sandbox/app/out/demo.mp4"],
        ["/work/app", "out/demo.mp4"],
      ],
    ],
    ["out/demo.mp4", [["/work/app", "out/demo.mp4"]]],
  ])("looks for %s where agents commonly mean", async (path, places) => {
    // oxlint-disable anti-slop-effect/no-manual-tagged-construction -- the JSON error body the server sends
    const { api, requests } = setup(() =>
      requests.length < places.length
        ? Response.json({ _tag: "FileNotFoundError", path, message: `File not found: ${path}` }, { status: 404 })
        : new Response("video"),
    )
    // oxlint-enable anti-slop-effect/no-manual-tagged-construction

    const blob = await readLocalImage(api, "/work/app", path, new AbortController().signal, {
      lookup: true,
      media: true,
    })

    expect(await blob?.text()).toBe("video")
    expect(
      requests.map((request) => [
        request.url.searchParams.get("location[directory]"),
        decodeURIComponent(request.url.pathname.slice("/api/fs/read/".length)),
      ]),
    ).toEqual(places)
  })

  test("with the lookup, reads ~/ from the home folder the project path names", async () => {
    const { api, requests } = setup()
    const signal = new AbortController().signal
    await readLocalImage(api, "/Users/kit/work/app", "~/Desktop/shot.png", signal, { lookup: true })

    expect(requests).toHaveLength(1)
    expect(requests[0].url.searchParams.get("location[directory]")).toBe("/Users/kit/Desktop/")
    expect(requests[0].url.pathname).toBe("/api/fs/read/shot.png")

    // Without the lookup it is read as written, from the project.
    await readLocalImage(api, "/Users/kit/work/app", "~/Desktop/shot.png", signal)
    expect(requests[1].url.searchParams.get("location[directory]")).toBe("/Users/kit/work/app")
    expect(requests[1].url.pathname).toBe("/api/fs/read/~/Desktop/shot.png")
  })

  test("reads a file found nowhere as nothing when asked, and each place once", async () => {
    // oxlint-disable anti-slop-effect/no-manual-tagged-construction -- the JSON error body the server sends
    const { api, requests } = setup(() =>
      Response.json({ _tag: "FileNotFoundError", path: "demo.mp4", message: "File not found" }, { status: 404 }),
    )
    // oxlint-enable anti-slop-effect/no-manual-tagged-construction

    const signal = new AbortController().signal
    const options = { lookup: true, missingIsEmpty: true, media: true }

    // Inside the project, the path as written and the path under the project are one file.
    expect(await readLocalImage(api, "/work/app", "/work/app/out/demo.mp4", signal, options)).toBeUndefined()
    expect(
      requests.map((request) => [
        request.url.searchParams.get("location[directory]"),
        decodeURIComponent(request.url.pathname.slice("/api/fs/read/".length)),
      ]),
    ).toEqual([
      ["/work/app/out/", "demo.mp4"],
      ["/work/app", "work/app/out/demo.mp4"],
    ])

    // A file missing on another machine reads as nothing too.
    expect(await readLocalImage(api, "/work/app", "gpu:/work/out/demo.mp4", signal, options)).toBeUndefined()

    // Other failures still reject, so they are retried.
    const failing = setup(() => new Response("down", { status: 500 }))
    await expect(readLocalImage(failing.api, "/work/app", "out/demo.mp4", signal, options)).rejects.toMatchObject({
      reason: "UnexpectedStatus",
    })
  })

  test("without the lookup, reads a path that starts with a backslash from the project, as before", async () => {
    const { api, requests } = setup()
    await readLocalImage(api, "/work/app", "\\out\\a.png", new AbortController().signal)

    expect(requests[0]?.url.searchParams.get("location[directory]")).toBe("/work/app")
  })

  test("reports the error of the path as written when no place has the file", async () => {
    // oxlint-disable anti-slop-effect/no-manual-tagged-construction -- the JSON error bodies the server sends
    const { api, requests } = setup(() =>
      Response.json(
        { _tag: "FileNotFoundError", path: `place ${requests.length}`, message: "File not found" },
        { status: 404 },
      ),
    )
    // oxlint-enable anti-slop-effect/no-manual-tagged-construction

    const signal = new AbortController().signal

    await expect(
      readLocalImage(api, "/work/app", "/out/demo.mp4", signal, { lookup: true, media: true }),
    ).rejects.toMatchObject({
      path: "place 1",
    })
    expect(requests).toHaveLength(2)

    // Without the lookup only the path as written is read.
    await expect(readLocalImage(api, "/work/app", "/out/demo.mp4", signal, { media: true })).rejects.toMatchObject({
      path: "place 3",
    })
    expect(requests).toHaveLength(3)
  })
})
