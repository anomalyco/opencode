import { GlobalRegistrator } from "@happy-dom/global-registrator"
import { afterAll, afterEach, beforeAll, describe, expect, jest, test } from "bun:test"
import {
  createMarkdownImages,
  localImagePath,
  localLinkPath,
  mediaFolderPath,
  mediaMentionPath,
  mediaMentions,
} from "./markdown-image"

test.each([
  ["./out/report.html", "./out/report.html"],
  ["docs/guide.md#usage", "docs/guide.md"],
  ["src/app.ts#L42", "src/app.ts#L42"],
  ["src/app.ts#L42-L58", "src/app.ts#L42-L58"],
  ["file:///tmp/demo.mp4", "/tmp/demo.mp4"],
  ["file:///C:/tmp/demo%20clip.mp4", "C:/tmp/demo clip.mp4"],
  ["src/app.ts?plain=1", "src/app.ts"],
  ["app.tsx:42", "app.tsx#L42"],
  ["app.tsx:42-50", "app.tsx#L42-L50"],
  ["foo.ts:0", "foo.ts"],
  ["src\\Makefile:10", "src/Makefile#L10"],
  ["lnx:/home/me/out/video.mp4", "lnx:/home/me/out/video.mp4"],
  ["lnx:/home/me/src/app.ts:42", "lnx:/home/me/src/app.ts#L42"],
  ["win:C:\\Users\\me\\a%20b.png", "win:C:/Users/me/a b.png"],
])("recognizes local link %s", (href, path) => {
  expect(localLinkPath(href)).toBe(path)
})

test.each(["#section", "?query", "https://example.com/report.html", "mailto:dev@example.com", "tel:5551234", "", "  "])(
  "keeps non-local link %s",
  (href) => {
    expect(localLinkPath(href)).toBeUndefined()
  },
)

test.each([
  ["C:/tmp/chart.png", "C:/tmp/chart.png"],
  ["C:\\tmp\\chart.png", "C:/tmp/chart.png"],
  ["D:/charts/chart.png", "D:/charts/chart.png"],
  ["Z:\\charts\\chart.png", "Z:/charts/chart.png"],
  ["file:///C:/tmp/chart%20one.png", "C:/tmp/chart one.png"],
  ["file:///d:/charts/chart%20one.png", "d:/charts/chart one.png"],
  ["file:///tmp/chart.png", "/tmp/chart.png"],
  ["file://localhost/tmp/chart.png", "/tmp/chart.png"],
  ["/tmp/chart.png", "/tmp/chart.png"],
  ["./images/chart%20one.svg", "./images/chart one.svg"],
  ["chart.png", "chart.png"],
  ["./chart%25.png", "./chart%.png"],
  ["gpu:~/charts/chart%20one.png", "gpu:~/charts/chart one.png"],
  ["win:C:%5Ccharts%5Cchart.png", "win:C:/charts/chart.png"],
])("recognizes local image %s", (source, path) => {
  expect(localImagePath(source)).toBe(path)
})

test.each([
  "https://example.com/chart.png",
  "http://example.com/chart.png",
  "//example.com/chart.png",
  "\\\\server\\share\\chart.png",
  "file://server/share/chart.png",
  "data:image/png;base64,AA==",
  "blob:https://example.com/image",
  "javascript:alert(1)",
  "custom:image.png",
  "gpu:chart.png",
  "local:/tmp/chart.png",
  "win:\\\\server\\share\\chart.png",
  "C:chart.png",
  "chart%00.png",
  "chart%ZZ.png",
  "",
])("does not read non-local or invalid source %s", (source) => {
  expect(localImagePath(source)).toBeUndefined()
})

test.each([
  ["out/demo.mp4", "out/demo.mp4"],
  [" C:\\tmp\\shot.png ", "C:/tmp/shot.png"],
  ["/tmp/voice.mp3", "/tmp/voice.mp3"],
  ["@shot.png", undefined],
  ["-o.mp4", undefined],
  ["src/app.ts", undefined],
  ["https://example.com/a.png", undefined],
  ["a b.png", undefined],
])("reads inline code %s as media %s", (code, path) => {
  expect(mediaMentionPath(code)).toBe(path)
})

test.each([
  ["/private/var/T/opencode/", "/private/var/T/opencode/"],
  ["~/shots/", "~/shots/"],
  ["C:\\work\\out\\", "C:/work/out/"],
  ["/private/var/T/opencode", undefined],
  ["out/", undefined],
  ["/my folder/", undefined],
  ["//host/share/", undefined],
])("the folder %s names is %s", (code, folder) => {
  expect(mediaFolderPath(code)).toBe(folder)
})

test("finds the media a Markdown source names, each once, outside fenced code", () => {
  const source = [
    "Saved `out/demo.mp4` and `out/shot.png`, see `src/app.ts`.",
    "```sh",
    "ffmpeg -i in.mov `out/fenced.mp4`",
    "```",
    "Again `out/demo.mp4`, then `out/voice.mp3`.",
    "~~~",
    "`out/unclosed.png`",
  ].join("\n")

  expect(mediaMentions(source)).toEqual(["out/demo.mp4", "out/shot.png", "out/voice.mp3"])
})

describe("createMarkdownImages", () => {
  const labels = { toggle: (files: string) => `Media for ${files}`, more: (count: number) => `Show ${count} more` }
  // Happy DOM's fetch cannot read `blob:` URLs; Bun's can, and fails once the URL is revoked.
  const nativeFetch = fetch

  // Lets the read's promise chain settle; fake timers do not drive microtasks.
  const settle = (ticks = 10): Promise<void> =>
    ticks === 0 ? Promise.resolve() : Promise.resolve().then(() => settle(ticks - 1))

  beforeAll(() => GlobalRegistrator.register())

  afterAll(() => GlobalRegistrator.unregister())

  afterEach(() => jest.useRealTimers())

  test("retries a failed read and shows the image without another update", async () => {
    jest.useFakeTimers()
    const reads: string[] = []

    const images = createMarkdownImages(async (path) => {
      reads.push(path)

      if (reads.length === 1) throw new Error("not written yet")

      return new Blob(["png"], { type: "image/png" })
    })

    const root = document.createElement("div")
    root.innerHTML = '<img data-local-image="./out/chart.png" alt="chart">'
    document.body.replaceChildren(root)
    const image = root.querySelector("img")!

    images.update(root)
    await settle()
    expect(image.getAttribute("src")).toBeNull()

    jest.advanceTimersToNextTimer()
    await settle()
    const url = image.getAttribute("src")
    expect(reads).toEqual(["./out/chart.png", "./out/chart.png"])
    expect(url).toStartWith("blob:")
    expect(await nativeFetch(url!).then((response) => response.text())).toBe("png")

    images.dispose()
    await expect(nativeFetch(url!)).rejects.toThrow()
  })

  test("shows media under the line that names it first, each file once, and leaves a missing file out", async () => {
    const reads: string[] = []
    const embedded: number[] = []
    const code = (path: string) => `<code data-local-media="${path}">${path}</code>`

    const images = createMarkdownImages(
      async (path) => {
        reads.push(path)

        // As the app's reader does, a missing file rejects.
        if (path === "out/missing.mp4") throw new Error("File not found")

        return new Blob(["media"], { type: "video/mp4" })
      },
      () => embedded.push(root.querySelectorAll("[data-markdown-embed]").length),
    )

    images.configure({ placement: "line", limit: Infinity, gap: 4, loneHeight: 360, labels })

    const root = document.createElement("div")
    root.innerHTML = [
      `<div data-markdown-block><p id="first">${code("out/demo.mp4")} ${code("out/missing.mp4")} ${code("out/shot.png")}</p><p id="plain">text</p></div>`,
      // The absolute spelling of a file already shown does not show it again.
      `<div data-markdown-block><ul><li id="item">${code("out/demo.mp4")} ${code("/work/app/out/demo.mp4")} ${code("out/voice.mp3")}<ul><li>nested</li></ul></li></ul></div>`,
      // A video written as a Markdown image is not read as one, and does not keep its file out of a gallery.
      '<div data-markdown-block><p><img data-local-image="out/shot.png" alt="shot"><img data-local-image="out/demo.mp4" alt="demo"></p></div>',
    ].join("")
    document.body.replaceChildren(root)

    images.update(root)
    expect(root.querySelectorAll("[data-markdown-embed]")).toHaveLength(0)
    await settle()

    expect(reads.toSorted()).toEqual([
      "/work/app/out/demo.mp4",
      "out/demo.mp4",
      "out/missing.mp4",
      "out/shot.png",
      "out/voice.mp3",
    ])

    // A paragraph's gallery follows it; a list item's sits inside the item, above its nested list.
    const first = root.querySelector("#first")!.nextElementSibling!
    const item = root.querySelector("#item")!
    expect(first.hasAttribute("data-markdown-gallery")).toBe(true)
    expect(first.nextElementSibling?.id).toBe("plain")
    expect(Array.from(item.children, (child) => child.tagName)).toEqual(["CODE", "CODE", "CODE", "BUTTON", "DIV", "UL"])

    // The button after the line's last mention folds its gallery away, and brings it back.
    const toggle = item.querySelector<HTMLButtonElement>('[data-slot="markdown-gallery-toggle"]')!
    const gallery = item.querySelector<HTMLElement>("[data-markdown-gallery]")!
    toggle.click()
    expect(gallery.hidden).toBe(true)
    expect(toggle.getAttribute("aria-expanded")).toBe("false")
    toggle.click()
    expect(gallery.hidden).toBe(false)
    expect(root.querySelectorAll("[data-markdown-gallery]")).toHaveLength(2)
    expect(
      Array.from(root.querySelectorAll("[data-markdown-embed]"), (embed) => [
        embed.tagName,
        embed.getAttribute("data-markdown-embed"),
        embed.closest("[data-markdown-gallery]") === first,
      ]),
    ).toEqual([
      ["VIDEO", "out/demo.mp4", true],
      ["AUDIO", "out/voice.mp3", false],
    ])
    expect(root.querySelector("video")?.getAttribute("src")).toStartWith("blob:")
    expect(root.querySelector('img[alt="demo"]')?.hasAttribute("src")).toBe(false)
    // Video and audio play where they stand.
    expect(root.querySelector("video")?.hasAttribute("controls")).toBe(true)
    expect(root.querySelector("audio")?.hasAttribute("controls")).toBe(true)
    expect(embedded.at(-1)).toBe(2)

    // A line that stops naming media loses its gallery; the others keep their elements.
    const video = root.querySelector("video")
    item.querySelectorAll("code").forEach((mention) => mention.removeAttribute("data-local-media"))
    images.update(root)
    expect(root.querySelector("audio")).toBeNull()
    expect(root.querySelectorAll("[data-markdown-gallery]")).toHaveLength(1)
    expect(root.querySelector("video")).toBe(video)

    // A block rendered again drops its gallery, and the next update puts it back under the same line.
    const block = root.children[0]
    block.innerHTML = `<p id="first">${code("out/demo.mp4")}</p>`
    images.update(root)
    expect(root.querySelector("#first")!.nextElementSibling?.hasAttribute("data-markdown-gallery")).toBe(true)
    expect(root.querySelectorAll("video")).toHaveLength(1)

    // At the end, every file gathers in one gallery inside the last block.
    images.configure({ placement: "end", limit: Infinity, gap: 4, loneHeight: 360, labels })
    expect(root.querySelectorAll("[data-markdown-gallery]")).toHaveLength(1)
    expect(root.lastElementChild?.lastElementChild?.hasAttribute("data-markdown-gallery")).toBe(true)

    // Without a placement mentions show nothing.
    images.configure({ placement: "none", limit: Infinity, gap: 4, loneHeight: 360, labels })
    expect(root.querySelector("[data-markdown-gallery]")).toBeNull()

    images.dispose()
    expect(root.querySelector("[data-markdown-gallery]")).toBeNull()
  })

  test("looks for a relative file in the folder the reply named before it, then where it is written", async () => {
    const reads: string[] = []
    const code = (path: string) => `<code data-local-media="${path}">${path}</code>`

    const images = createMarkdownImages(async (path) => {
      reads.push(path)

      // As the app's reader does, a missing file rejects.
      if (path === "/tmp/pack/one.png" || path === "two.png") return new Blob(["media"], { type: "image/png" })

      throw new Error(`no file ${path}`)
    })

    images.configure({ placement: "line", limit: Infinity, gap: 4, loneHeight: 360, labels })

    const root = document.createElement("div")
    root.innerHTML = `<div data-markdown-block><p>${code("early.png")} in <code>/tmp/pack/</code>:</p><ul><li>${code("one.png")}</li><li>${code("two.png")}</li><li>${code("/abs/three.png")}</li></ul></div>`
    document.body.replaceChildren(root)

    images.update(root)
    await settle()

    // A file named before the folder, and an absolute one, are read as written.
    expect(reads).toEqual(["early.png", "/tmp/pack/one.png", "/tmp/pack/two.png", "/abs/three.png", "two.png"])
    expect(
      Array.from(root.querySelectorAll<HTMLElement>("[data-markdown-embed]"), (embed) => embed.dataset.markdownEmbed),
    ).toEqual(["one.png", "two.png"])
    images.dispose()
  })

  // Happy DOM loads no media, so a test gives an image its size and fires its load as a browser would.
  const load = (image: HTMLImageElement, width = 400, height = 300) => {
    Object.defineProperty(image, "naturalWidth", { value: width })
    Object.defineProperty(image, "naturalHeight", { value: height })
    image.dispatchEvent(new Event("load"))
  }

  const mention = (path: string) => `<code data-local-media="${path}">${path}</code>`

  test("keeps a fold for its own reply, through a remount, and stops what was playing", async () => {
    const mount = async (scope: string) => {
      const images = createMarkdownImages(async () => new Blob(["audio"], { type: "audio/mpeg" }))
      images.configure({ placement: "line", limit: Infinity, gap: 4, loneHeight: 360, labels, scope })
      const root = document.createElement("div")
      root.innerHTML = `<div data-markdown-block><p>${mention("out/voice.mp3")}</p></div>`
      document.body.append(root)
      images.update(root)
      await settle()

      return {
        images,
        toggle: root.querySelector<HTMLButtonElement>('[data-slot="markdown-gallery-toggle"]')!,
        gallery: root.querySelector<HTMLElement>("[data-markdown-gallery]")!,
      }
    }

    document.body.replaceChildren()
    const first = await mount("msg_fold:0")
    expect(first.toggle.getAttribute("aria-label")).toBe("Media for voice.mp3")
    expect(first.toggle.getAttribute("aria-controls")).toBe(first.gallery.id)

    const audio = first.gallery.querySelector("audio")!
    const pause = jest.spyOn(audio, "pause").mockImplementation(() => {})
    first.toggle.click()
    expect(first.gallery.hidden).toBe(true)
    expect(pause).toHaveBeenCalled()

    // The same reply mounted again stays folded; another reply naming the same file does not.
    const again = await mount("msg_fold:0")
    const other = await mount("msg_other:0")
    expect(again.gallery.hidden).toBe(true)
    expect(again.toggle.getAttribute("aria-expanded")).toBe("false")
    expect(other.gallery.hidden).toBe(false)
    ;[first, again, other].forEach((mounted) => mounted.images.dispose())
  })

  test("waits for every file's shape before it shows, opens past its limit from +N, and drops a file it cannot show", async () => {
    const images = createMarkdownImages(async () => new Blob(["png"], { type: "image/png" }))
    images.configure({ placement: "line", limit: 1, gap: 4, loneHeight: 360, labels, scope: "msg_wait:0" })
    const root = document.createElement("div")
    root.innerHTML = `<div data-markdown-block><p>${mention("a.png")} ${mention("b.png")} ${mention("c.png")}</p></div>`
    document.body.replaceChildren(root)

    images.update(root)
    await settle()
    const gallery = root.querySelector<HTMLElement>("[data-markdown-gallery]")!
    const embed = (path: string) => root.querySelector<HTMLImageElement>(`img[data-markdown-embed="${path}"]`)!

    Object.defineProperty(gallery.querySelector('[data-slot="markdown-gallery-bento"]'), "clientWidth", { value: 600 })

    // Read but not yet decoded: nothing shows, not even the fold button.
    expect(gallery.hidden).toBe(true)
    expect(root.querySelector('[data-slot="markdown-gallery-toggle"]')).toBeNull()

    // One file with its shape is not enough while another is still decoding.
    load(embed("a.png"))
    load(embed("b.png"))
    expect(gallery.hidden).toBe(true)

    // A file the browser cannot decode leaves no tile behind, and the gallery opens without it.
    embed("c.png").dispatchEvent(new Event("error"))
    expect(root.querySelector('img[data-markdown-embed="c.png"]')).toBeNull()
    expect(gallery.hidden).toBe(false)
    expect(root.querySelector('[data-slot="markdown-gallery-toggle"]')).not.toBeNull()

    // "+N" opens the rest and hands the focus to the first file it revealed.
    const more = root.querySelector<HTMLButtonElement>('[data-slot="markdown-gallery-more"]')!
    expect(more.getAttribute("aria-label")).toBe("Show 1 more")
    expect(embed("b.png").hasAttribute("data-placed")).toBe(false)
    const focus = jest.spyOn(embed("b.png"), "focus")
    more.click()
    expect(embed("b.png").hasAttribute("data-placed")).toBe(true)
    expect(focus).toHaveBeenCalledWith({ preventScroll: true })
    expect(root.querySelector('[data-slot="markdown-gallery-more"]')).toBeNull()
    images.dispose()
  })

  test("plays a video with no picture as audio", async () => {
    const images = createMarkdownImages(async () => new Blob(["mp4"], { type: "video/mp4" }))
    images.configure({ placement: "line", limit: Infinity, gap: 4, loneHeight: 360, labels, scope: "msg_voiced:0" })
    const root = document.createElement("div")
    root.innerHTML = `<div data-markdown-block><p>${mention("out/voice.mp4")}</p></div>`
    document.body.replaceChildren(root)

    images.update(root)
    await settle()
    const gallery = root.querySelector<HTMLElement>("[data-markdown-gallery]")!
    expect(gallery.hidden).toBe(true)

    // Happy DOM reports no picture, as a browser does for a recording of sound alone.
    root.querySelector("video")!.dispatchEvent(new Event("loadedmetadata"))
    expect(root.querySelector("video")).toBeNull()
    expect(root.querySelector("audio")?.getAttribute("data-markdown-embed")).toBe("out/voice.mp4")
    expect(gallery.hidden).toBe(false)
    images.dispose()
  })

  test("keeps a gallery at the end of a reply in its last complete block while the reply streams", async () => {
    const images = createMarkdownImages(async () => new Blob(["audio"], { type: "audio/mpeg" }))
    images.configure({ placement: "end", limit: Infinity, gap: 4, loneHeight: 360, labels, scope: "msg_end:0" })
    const root = document.createElement("div")
    root.innerHTML = `<div data-markdown-block id="one"><p>${mention("out/voice.mp3")}</p></div><div data-markdown-block data-markdown-mode="live" id="two"><p>still writ</p></div>`
    document.body.replaceChildren(root)

    images.update(root)
    await settle()
    const gallery = root.querySelector<HTMLElement>("[data-markdown-gallery]")!
    expect(gallery.parentElement?.id).toBe("one")

    // A block that completes takes the gallery along, the same element, so what plays keeps playing.
    root.querySelector("#two")!.removeAttribute("data-markdown-mode")
    images.update(root)
    expect(root.querySelector("[data-markdown-gallery]")).toBe(gallery)
    expect(gallery.parentElement?.id).toBe("two")
    images.dispose()
  })

  test("stands a gallery mounted again at its size before its files load", async () => {
    const read = async () => new Blob(["png"], { type: "image/png" })

    const mount = async () => {
      const images = createMarkdownImages(read)
      images.configure({ placement: "line", limit: Infinity, gap: 4, loneHeight: 360, labels, scope: "msg_again:0" })
      const root = document.createElement("div")
      root.innerHTML = `<div data-markdown-block><p>${mention("a.png")}</p></div>`
      document.body.replaceChildren(root)
      images.update(root)
      await settle()

      return {
        images,
        image: root.querySelector<HTMLImageElement>('img[data-markdown-embed="a.png"]')!,
        gallery: root.querySelector<HTMLElement>("[data-markdown-gallery]")!,
      }
    }

    const first = await mount()
    expect(first.gallery.hidden).toBe(true)
    load(first.image)
    first.images.dispose()

    // The same reader knows the file's shape, so the gallery opens without waiting for the image to decode.
    const again = await mount()
    expect(again.gallery.hidden).toBe(false)
    again.images.dispose()
  })

  test("reads a video or audio file that timed out only once", async () => {
    jest.useFakeTimers()
    const reads: string[] = []

    const images = createMarkdownImages((path) => {
      reads.push(path)

      return new Promise<Blob | undefined>(() => {})
    })

    images.configure({ placement: "line", limit: Infinity, gap: 4, loneHeight: 360, labels, scope: "msg_slow:0" })
    const root = document.createElement("div")
    root.innerHTML = `<div data-markdown-block><p>${mention("out/huge.mp4")}</p></div>`
    document.body.replaceChildren(root)

    images.update(root)
    jest.advanceTimersByTime(10 * 60_000)
    await settle()
    expect(reads).toEqual(["out/huge.mp4"])
    images.dispose()
  })
  test("looks for given files in the folders their replies named", async () => {
    const reads: string[] = []

    const images = createMarkdownImages(async (path) => {
      reads.push(path)

      return new Blob(["png"], { type: "image/png" })
    })

    const host = document.createElement("div")
    host.dataset.mediaHost = ""
    document.body.replaceChildren(host)

    images.show(host, ["one.png", "two.png"], new Map([["one.png", "/tmp/pack/one.png"]]))
    await settle()
    expect(reads).toEqual(["/tmp/pack/one.png", "two.png"])
    images.dispose()
  })

  test("shows given files in a host whatever the placement, and nothing before it is configured", async () => {
    const images = createMarkdownImages(async () => new Blob(["media"], { type: "video/mp4" }))
    const root = document.createElement("div")
    root.innerHTML =
      '<div data-markdown-block><p><code data-local-media="out/demo.mp4">out/demo.mp4</code></p><ul><li>after</li></ul></div>'
    const host = document.createElement("div")
    host.dataset.mediaHost = ""
    document.body.replaceChildren(root, host)

    images.update(root)
    await settle()
    expect(root.querySelector("[data-markdown-gallery]")).toBeNull()

    images.show(host, ["out/a.mp4", "/work/app/out/a.mp4", "out/b.mp3"])
    await settle()
    expect(host.children).toHaveLength(1)
    expect(
      Array.from(host.querySelectorAll("[data-markdown-embed]"), (embed) => embed.getAttribute("data-markdown-embed")),
    ).toEqual(["out/a.mp4", "out/b.mp3"])

    images.show(host, [])
    expect(host.children).toHaveLength(0)

    // At the end means after a block's own lists too.
    images.configure({ placement: "end", limit: Infinity, gap: 4, loneHeight: 360, labels })
    images.update(root)
    await settle()
    expect(Array.from(root.children[0].children, (child) => child.tagName)).toEqual(["P", "UL", "DIV"])
    images.dispose()
  })
})
