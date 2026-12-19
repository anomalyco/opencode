import type { SessionMessageInfo } from "@opencode/client"
import { expect, test } from "bun:test"
import FastCheck from "fast-check"
import path from "node:path"
import {
  collectSessionMedia,
  isPlayableVideo,
  MEDIA_EXTENSIONS,
  mediaKind,
  mediaName,
  mediaPath,
  mentionedImages,
  mentionedVideos,
  pathFlavor,
  viewerMedia,
  type MediaItem,
} from "../../src/component/media/model"
import { formatDuration, posterTime } from "../../src/component/media/tile"
import {
  actualZoom,
  fillZoom,
  initialView,
  layoutView,
  panBy,
  sourcePoint,
  zoomAt,
} from "../../src/component/media/zoom"

const time = { created: 1 }
const holds = <T>(input: FastCheck.Arbitrary<T>, predicate: (value: T) => void) =>
  FastCheck.assert(FastCheck.property(input, predicate), { numRuns: 300 })

test.each([
  ["IMAGE/JPEG", undefined, "image", false],
  ["video/x-m4v", undefined, "video", true],
  ["video/webm", "clip.webm", "video", false],
  ["application/pdf", "clip.mp4", "other", false],
  ["application/octet-stream", "clip.MOV", "video", true],
  ["", "photo.webp", "image", false],
  ["", "notes.txt", "other", false],
  ["", undefined, "other", false],
] as const)("%p named %p is %p media, playable: %p", (mime, name, kind, playable) => {
  expect(mediaKind(mime, name)).toBe(kind)
  expect(isPlayableVideo({ kind, mime, name })).toBe(playable)
})

test("a poster sits inside its clip, from its start under 3 s to at most 30 s in, and a duration reads back whole", () => {
  const any = FastCheck.double({ min: -9, max: 1e6, noNaN: true })
  const seconds = FastCheck.oneof(any, FastCheck.constantFrom(2.5, 3, 59.5, 3599.5))
  holds(FastCheck.tuple(seconds, seconds), ([a, b]) => {
    const [short, long] = a <= b ? [a, b] : [b, a]
    const total = Math.max(0, Math.round(long))
    const label = formatDuration(long)
    expect(posterTime(short)).toBeLessThanOrEqual(posterTime(long))
    expect(posterTime(long)).toBeLessThanOrEqual(Math.min(30, long < 3 ? 0 : long))
    expect(posterTime(long) >= 0 && (long < 3 || posterTime(long) < long)).toBe(true)
    expect(label).toMatch(total < 3600 ? /^[1-5]?\d:[0-5]\d$/ : /^[1-9]\d*:[0-5]\d:[0-5]\d$/)
    expect(label.split(":").reduce((sum, field) => sum * 60 + Number(field), 0)).toBe(total)
  })
})

const servers = ["/work", "C:\\work", "\\\\wsl.localhost\\a"].map((directory) => ({ directory, home: "/home/me" }))
// Written paths that name no one server file: other schemes and hosts, globs, a fragment, a query, a bad escape, a dotfile.
const NOTHING = (
  "https://x/a(1)b.mp4 media:a.mp4 //cdn/a.mp4 \\\\host\\b.mp4 file://host/a.mp4 file:///bad%E0.mp4 file:///x.md?v=.mp4 " +
  "file:///a.mp4#t=1 *.mp4 **/*.mp4 clip?.mp4 .mp4"
).split(" ")
// A path as a word, in a span, or as a link target, where % is the path %-escaped.
const WORDS = ["{}", "({}),", "<{}>", "**{}**!", "--output={}", "{}。"]
const SPANS = ["`{}`", '"{}"', "'{}'"]
const LINKS = ["[demo.mp4](%)", "[x](<{}>)", '[x](% "T")']

// A mention and the files it names. A word with a space in it names its last word; a span with one names that too.
function mention(server: (typeof servers)[number]) {
  const flavor = pathFlavor(server.directory)
  const resolve = (file: string) => flavor.resolve(server.directory, file)
  const directories = FastCheck.array(FastCheck.constantFrom("out", "demo(1)", "René", "100%"), { maxLength: 2 })
  const extension = FastCheck.constantFrom(".mp4", ".MOV", ".m4v", ".png", ".mp4.txt", "")
  const parts = FastCheck.tuple(directories, FastCheck.constantFrom("a", "my clip"), extension)
  const written = FastCheck.tuple(parts, FastCheck.nat(5)).map(([[names, stem, ext], form]) => {
    const all = [...names, stem + ext]
    const [file, drive] = [all.join("/"), "C:\\" + all.join("\\")]
    const home = flavor === path.posix ? resolve(server.home + "/" + file) : undefined
    const url = "file:///" + all.map(encodeURIComponent).join("/")
    const back = all.join("\\")
    const forms: [string, string | undefined][] = [
      [file, resolve(file)],
      [back, resolve(back)],
    ]
    forms.push(["/" + file, resolve("/" + file)], ["~/" + file, home], [url, resolve("/" + file)])
    forms.push([drive, flavor === path.win32 ? resolve(drive) : undefined])
    return forms[form]!
  })
  const nothing = FastCheck.constantFrom(...NOTHING).map((text) => [text, undefined])
  const shape = FastCheck.constantFrom(...WORDS, ...SPANS, ...LINKS)
  return FastCheck.tuple(FastCheck.oneof(written, nothing), shape).map(([[text = "", file], form]) => {
    const tail = text.includes(" ") ? [resolve(text.split(" ").at(-1)!)] : []
    const escaped = text.startsWith("file:") ? text : text.replaceAll("%", "%25").replaceAll(" ", "%20")
    // Emphasis opens only before a word: before "/", "." or "\" a "*" is a glob's.
    const word = WORDS.includes(form) && (tail.length ? tail : form[0] === "*" && /^[*/.\\]/.test(text) ? [] : [file])
    const files = word || (LINKS.includes(form) ? [file] : [file, ...tail])
    return { text: form.includes("{}") ? form.replace("{}", text) : form.replace("%", escaped), files }
  })
}

const reply = FastCheck.constantFrom(...servers).chain((server) => {
  const filler = FastCheck.constantFrom("it's", "René's", "(see", "e.g.").map((text) => ({ text, files: [] }))
  const part = FastCheck.oneof(mention(server), filler)
  const parts = FastCheck.array(FastCheck.tuple(part, FastCheck.constantFrom(" ", "\n")))
  return parts.map((list) => {
    const text = list.map(([part, end]) => part.text + end).join("")
    return { server, text, files: list.flatMap(([part]) => part.files) }
  })
})

test("a reply names the playable videos its words, spans and link targets write, first mention first, however long", () =>
  holds(FastCheck.tuple(reply, FastCheck.constantFrom("(", "[", "*", ".", "<", "%", "a(", "\\")), ([input, junk]) => {
    const directory = input.server.directory
    const named = [...new Set(input.files)].flatMap((file = "") => {
      const mime = MEDIA_EXTENSIONS[pathFlavor(directory).extname(file).toLowerCase()]
      return mime?.startsWith("video/") && !file.startsWith("\\\\") ? [{ file, mime }] : []
    })
    const repeat = (line: string) => Array.from({ length: 10 }, () => line).join(" " + junk.repeat(200) + " ")
    // A home only for a server on this machine, which is a POSIX one here.
    const home = pathFlavor(directory) === path.posix ? input.server.home : undefined
    expect(mentionedVideos(input.text, directory, home)).toEqual(named)
    expect(mentionedVideos(input.text.split("\n").map(repeat).join("\n"), directory, home)).toEqual(named)
  }))

test("a reply's Markdown images resolve local paths, skip code examples and remote URLs, and keep first mention order", () => {
  const text = [
    "Before ![Before](./before.png)",
    "![Space](<shots/my shot.jpg> \"title\")",
    "![Encoded](./after%20shot.webp)",
    "![File](file:///work/file.png)",
    "![Home](~/home.png)",
    "![Remote](https://x/a.png) ![Data](data:image/png;base64,AAAA)",
    "`![Inline](./inline.png)`",
    "```md",
    "![Fence](./fence.png)",
    "```",
    "Again ![Before](/work/before.png) and ![Gif](anim.gif) ![Note](./notes.txt)",
  ].join("\n")
  expect(mentionedImages(text, "/work", "/home/me")).toEqual([
    { file: "/work/before.png", mime: "image/png" },
    { file: "/work/shots/my shot.jpg", mime: "image/jpeg" },
    { file: "/work/after shot.webp", mime: "image/webp" },
    { file: "/work/file.png", mime: "image/png" },
    { file: "/home/me/home.png", mime: "image/png" },
    { file: "/work/anim.gif", mime: "image/gif" },
  ])
  expect(mentionedImages("![Win](C:\\work\\win.png)", "C:\\work")).toEqual([
    { file: "C:\\work\\win.png", mime: "image/png" },
  ])
  expect(mentionedImages("![Escaped](\\![not](a.png)) ![UNC](\\\\host\\a.png)", "/work")).toEqual([])
  expect(
    mentionedImages("| Before | After |\n| --- | --- |\n| ![Before](./before.png) | ![After](./after.png) |", "/work"),
  ).toEqual([
    { file: "/work/before.png", mime: "image/png" },
    { file: "/work/after.png", mime: "image/png" },
  ])
})

test("a finished reply shows each local Markdown image once, under its text part and only when the file exists", () => {
  const directory = "/work"
  const location = { directory }
  const content = [
    { type: "text" as const, text: "![A](./a.png) ![Missing](./missing.png) ![B](<b b.png>)" },
    { type: "text" as const, text: "![A again](/work/a.png) ![C](./c.jpg)" },
  ]
  const message = (completed: number | undefined) => ({
    id: "msg",
    type: "assistant" as const,
    time: completed === undefined ? { created: 1 } : { created: 1, completed },
    agent: "build",
    model: { id: "model", providerID: "provider" },
    content,
  })
  const exists = (file: string) => ["/work/a.png", "/work/b b.png", "/work/c.jpg"].includes(file)
  expect(collectSessionMedia([message(2)], location, { exists }, false)).toEqual([
    {
      id: "msg:text:0:image:0",
      kind: "image",
      mime: "image/png",
      uri: "file:///work/a.png",
      name: "a.png",
      location,
    },
    {
      id: "msg:text:0:image:2",
      kind: "image",
      mime: "image/png",
      uri: "file:///work/b%20b.png",
      name: "b b.png",
      location,
    },
    {
      id: "msg:text:1:image:1",
      kind: "image",
      mime: "image/jpeg",
      uri: "file:///work/c.jpg",
      name: "c.jpg",
      location,
    },
  ])
  expect(collectSessionMedia([message(undefined)], location, { exists }, false)).toEqual([])
})

function fileUrl(file: string, raw = false) {
  const [, host = "", drive = "", rest = ""] = /^(?:\\\\([^\\]+)|([a-z]:))?[\\/](.*)$/i.exec(file)!
  const names = rest.split(host || drive ? "\\" : "/").map(encodeURIComponent)
  const url = "file://" + host + (drive && "/" + drive) + "/" + names.join("/")
  return raw ? url.replaceAll("%20", " ") : url
}

test("a server path survives a file URL however its names are escaped, and shows by its last name", () => {
  const name = FastCheck.constantFrom("my clip.mp4", "100%.png", "René", "a#b?.mov")
  const root = FastCheck.constantFrom("/", "C:\\", "d:\\", "\\\\server\\share\\")
  holds(FastCheck.tuple(root, FastCheck.array(name, { minLength: 1 }), FastCheck.boolean()), ([start, names, raw]) => {
    const file = start + names.join(start === "/" ? "/" : "\\")
    const uri = fileUrl(file, raw)
    const paths = [mediaPath({ uri }), mediaPath({ uri: "data:,", source: uri }), mediaPath({ path: "/a.mp4", uri })]
    expect([...paths, mediaName({ kind: "video", name: file })]).toEqual([file, file, "/a.mp4", names.at(-1)])
  })
  for (const uri of ["data:,", "media:" + "a".repeat(64), "https://x/a.mp4"]) expect(mediaPath({ uri })).toBeUndefined()
  expect([mediaName({ kind: "image" }), mediaName({ kind: "video", name: "" })]).toEqual(["Image", "Video"])
})

// A server's directory, videos a reply writes so they resolve to exactly those paths, and generated images, the last
// outside the directory. On a POSIX server, a backslash is part of a name.
const posix =
  "/work|/work/a.mp4|/work/my clip.mov|/work/100%.m4v|/work/a\\b.mp4|/srv/c.mp4|/work/cat (1).webp|/tmp/a.png"
const windows = "C:\\work|C:\\work\\a.mp4|C:\\work\\my clip.mov|D:\\b.m4v|C:\\work\\100%.png|C:\\Temp\\a.png"
type Content = Extract<SessionMessageInfo, { type: "assistant" }>["content"][number]
// An item, what it shows, and whether a remote server's session keeps it.
type Entry = [item: MediaItem, shows: string, remote?: boolean]

const transcript = FastCheck.constantFrom(posix, windows).chain((server) => {
  const [directory = "", ...paths] = server.split("|")
  const flavor = pathFlavor(directory)
  const videos = paths.filter((file) => /\.(mp4|mov|m4v)$/.test(file))
  const [inside = "", outside = ""] = paths.filter((file) => !videos.includes(file))
  const data = FastCheck.constantFrom("AAAA", "BBBB")
  const [flag, mime] = [FastCheck.boolean(), FastCheck.constantFrom("image/png", "video/mp4", "text/plain")]
  const clip = FastCheck.tuple(data, FastCheck.constantFrom(...videos), flag)
  const attachment = FastCheck.oneof(clip, FastCheck.tuple(data, mime))
  const forms = (file: string) => [fileUrl(file), "[x](<" + file + ">)", file.includes(" ") ? fileUrl(file) : file]
  const named = FastCheck.constantFrom(...videos, flavor.resolve(directory, "gone.mp4"))
  const mention = named.chain((file) => FastCheck.constantFrom(...forms(file)).map((text) => ({ text, file })))
  const tool = FastCheck.constantFrom("media:" + "a".repeat(64), "https://x/a.png")
  const part = FastCheck.oneof(FastCheck.array(mention, { maxLength: 3 }), tool)
  const reply = FastCheck.record({ parts: FastCheck.array(part, { maxLength: 4 }), done: flag })
  const notice = FastCheck.record({ image: FastCheck.constantFrom(inside, outside, "a.png"), done: flag })
  const message = FastCheck.oneof(FastCheck.array(attachment, { maxLength: 3 }), reply, notice)
  const served = (id: string, file: string, kind: MediaItem["kind"]): MediaItem => {
    const mime = MEDIA_EXTENSIONS[flavor.extname(file).toLowerCase()]!
    return { id, kind, mime, uri: fileUrl(file), name: flavor.basename(file), location: { directory } }
  }
  return FastCheck.array(message, { maxLength: 8 }).map((drafts) => {
    const entries: Entry[] = []
    const messages = drafts.map((draft, index): SessionMessageInfo => {
      const id = "m" + index
      if (Array.isArray(draft)) {
        const files = draft.map(([bytes, file, loose], at) => {
          const uri = "data:" + (loose === undefined ? file : "video/mp4") + ";base64," + bytes
          const source = loose === undefined ? undefined : fileUrl(loose ? file.replace(/^C/, "c") : file, loose)
          const [kind, mime] = [file === "image/png" ? "image" : "video", uri.slice(5, -12)] as const
          if (file !== "text/plain")
            entries.push([{ id: id + ":file:" + at, kind, mime, uri, source }, source ? file : uri])
          const from = source ? { type: "uri" as const, uri: source } : { type: "inline" as const }
          return { data: bytes, mime, source: from }
        })
        return { id, type: "user", time, text: "", files }
      }
      if ("image" in draft) {
        if (draft.done && draft.image !== "a.png")
          entries.push([served(id + ":generated", draft.image, "image"), draft.image, draft.image === inside])
        const state = draft.done ? "completed" : "error"
        const text = "Image request finished. Saved image: " + draft.image + " (p/m)."
        const metadata = { source: "experimental_image_generate", state, path: "/a" }
        return { id, type: "synthetic", time, text, metadata }
      }
      // A finished reply names each existing video once, at its first mention.
      const named = new Set<string>()
      let texts = 0
      const content = draft.parts.map((part, at): Content => {
        if (typeof part === "string") {
          if (part.startsWith("media:"))
            entries.push([{ id: id + ":tool:t" + at + ":1", kind: "image", mime: "image/png", uri: part }, part])
          const note = { type: "text" as const, text: "done" }
          const file = { type: "file" as const, uri: part, mime: "image/png" }
          const state = { status: "completed" as const, input: {}, content: [note, file] as [typeof note, typeof file] }
          return { type: "tool", id: "t" + at, name: "render", time, state }
        }
        const key = id + ":text:" + texts++ + ":"
        for (const [n, file] of [...new Set(part.map((mention) => mention.file))].entries()) {
          if (draft.done && videos.includes(file) && !named.has(file))
            entries.push([served(key + n, file, "video"), file])
          named.add(file)
        }
        return { type: "text", text: part.map((mention) => mention.text).join(" and ") }
      })
      const [model, completed] = [{ id: "m", providerID: "p" }, draft.done ? 2 : undefined]
      return { id, type: "assistant", time: { ...time, completed }, agent: "a", model, content }
    })
    return { directory, videos, messages, entries }
  })
})

test("a transcript's media are the model's on a local or remote server, and the viewer lists each file once, in order", () =>
  holds(transcript, (input) => {
    const items = input.entries.map(([item]) => item)
    const remote = input.entries.filter(([, , kept]) => kept !== false).map(([item]) => item)
    const exists = { exists: (file: string) => input.videos.includes(file) }
    const collect = (local: boolean) =>
      collectSessionMedia(input.messages, { directory: input.directory }, exists, local)
    expect([collect(true), collect(false)]).toEqual([items, remote])
    const shows = new Map(input.entries.map(([item, file]) => [item.id, file]))
    const same = (a: MediaItem) => (b: MediaItem) => shows.get(a.id) === shows.get(b.id)
    const firsts = items.filter((item, index) => items.findIndex(same(item)) === index)
    expect(viewerMedia(items)).toEqual({ items: firsts, index: firsts.length - 1 })
    for (const item of items) {
      const opened = viewerMedia(items, item)
      expect(shows.get(opened.items[opened.index]!.id)).toBe(shows.get(item.id))
    }
  }))

type Geometry = Parameters<typeof layoutView>[0]
type Box = Geometry["stage"]
type Region = { left: number; top: number; width: number; height: number }
const between = (min: number, max: number) => FastCheck.double({ min, max, noNaN: true })
const share = FastCheck.double({ min: 0, max: 1, maxExcluded: true, noNaN: true })
const side = (max: number) => FastCheck.integer({ min: 1, max })
const size = (max: number) => FastCheck.record({ width: side(max), height: side(max) })
const at = (share: number, length: number) => Math.floor(share * length)
const cell = (g: Geometry, x: number, y: number) => ({ x: at(x, g.stage.width), y: at(y, g.stage.height) })
const gaps = (box: Box, r: Region) => [r.left, r.top, box.width - r.left - r.width, box.height - r.top - r.height]

test("a layout crops whole pixels into whole cells, fits first, pans by the cells dragged unless an edge stops it, and zooms out to the fit from anywhere", () => {
  const geometry = FastCheck.record({ source: size(4_000), stage: size(200), cellAspect: between(1, 3) })
  const view = FastCheck.record({ zoom: between(-1, 100), x: between(-1e4, 1e4), y: between(-1e4, 1e4) })
  const drag = FastCheck.integer({ min: -100, max: 100 })
  const steps = FastCheck.array(FastCheck.tuple(between(0.25, 4), share, share, drag), { maxLength: 8 })
  holds(FastCheck.tuple(geometry, view, drag, drag, steps, between(1, 40)), ([g, input, dx, dy, path, pixels]) => {
    const layout = layoutView(g, input)
    const sizes = [layout.crop.width, layout.crop.height, layout.rect.width, layout.rect.height]
    const whole = [...gaps(g.source, layout.crop), ...gaps(g.stage, layout.rect), ...sizes.map((length) => length - 1)]
    const grows = layout.crop.width === g.source.width || layout.crop.height === g.source.height
    // The fit shows the whole source as large as fits, undistorted, and centered as OpenTUI does it.
    const fit = layoutView(g, initialView(g.source))
    const r = fit.rect
    const aspect = (g.source.width / g.source.height) * g.cellAspect
    const margins = [g.stage.width - r.width - 2 * r.left, g.stage.height - r.height - 2 * r.top]
    const fills = r.width === g.stage.width || r.height === g.stage.height
    const undistorted = Math.abs(r.width / aspect - r.height) <= 1 + 1 / aspect
    const zoomed = path.reduce((view, [f, x, y, by]) => panBy(g, zoomAt(g, view, f, cell(g, x, y)), by, by), input)
    const out = layoutView(g, zoomAt(g, zoomed, 1 / layoutView(g, zoomed).view.zoom, cell(g, (dx + 100) / 201, 0.5)))
    const zoom = actualZoom(g, pixels)
    const ratio = layoutView(g, { ...fit.view, zoom }).scale * pixels
    // A drag moves the image by its cells, or as far as the edge on that side lets it.
    const panned = layoutView(g, panBy(g, input, dx, dy))
    const shift = [layout.view.x - panned.view.x, (layout.view.y - panned.view.y) / g.cellAspect]
    const pans = [dx, dy].map((cells, axis) => {
      const moved = shift[axis]! * layout.scale
      const within = moved * cells >= 0 && Math.abs(moved) <= Math.abs(cells) + 1e-6
      return gaps(g.source, panned.crop)[cells > 0 ? axis : axis + 2]! > 0 ? Math.abs(moved - cells) < 1e-6 : within
    })
    expect({
      whole: whole.every((gap) => Number.isInteger(gap) && gap >= 0),
      zoom: layout.view.zoom,
      again: layoutView(g, layout.view),
      grows: grows || layout.view.zoom > fillZoom(g),
      fit: [fills, undistorted],
      centered: margins.every((margin) => margin === 0 || margin === 1),
      out: [out.crop, out.rect],
      actual: zoom === 1 ? ratio > 1 - 1e-9 : zoom === 32 ? ratio < 1 + 1e-9 : Math.abs(ratio - 1) < 1e-9,
      pans,
    }).toEqual({
      ...{ whole: true, zoom: Math.min(32, Math.max(1, input.zoom)), again: layout, grows: true, fit: [true, true] },
      ...{ centered: true, out: [{ left: 0, top: 0, ...g.source }, r], actual: true, pans: [true, true] },
    })
  })
})

test("key and wheel zoom steps that cancel out land on the fit exactly", () => {
  // Keys zoom by 3/2 and the wheel by 5/4, so steps that cancel out multiply back to 1 only within rounding. The
  // sequences, in any order, never pass below the fit, where the zoom clamps, nor reach the maximum.
  const g = { source: { width: 96, height: 48 }, stage: { width: 80, height: 28 }, cellAspect: 2 }
  const above = (factors: number[]) =>
    factors.every((_, index) => factors.slice(0, index + 1).reduce((sum, factor) => sum + Math.log(factor), 0) > -1e-9)
  const cancelling = FastCheck.array(FastCheck.constantFrom(1.5, 1.25), { minLength: 1, maxLength: 6 })
    .chain((up) => FastCheck.shuffledSubarray([...up, ...up.map((factor) => 1 / factor)], { minLength: up.length * 2 }))
    .filter(above)
  // Few orders drift, so this cheap property takes more runs than the rest.
  FastCheck.assert(
    FastCheck.property(cancelling, (factors) => {
      expect(factors.reduce((view, factor) => zoomAt(g, view, factor), initialView(g.source)).zoom).toBe(1)
    }),
    { numRuns: 3_000 },
  )
})

test("past the fill zoom a large source covers the stage, and zooming keeps the pixel under the pointer unless an edge stops it", () => {
  // A stage of terminal proportions over a source of 8 to 20 pixels a cell, so a pixel of rounding stays under a cell.
  const shape = FastCheck.tuple(size(200), between(1, 3), between(8, 20), between(8, 20))
  const large = shape.map(([stage, aspect, x, y]) => {
    const height = Math.max(stage.height, Math.ceil(stage.width / 8))
    const width = Math.max(stage.width, height, 10)
    const source = { width: Math.round(width * x), height: Math.round(height * aspect * y) }
    return { stage: { width, height }, cellAspect: aspect, source }
  })
  holds(FastCheck.tuple(large, between(1.25, 2), between(0.8, 1.25), share, share), ([g, depth, factor, x, y]) => {
    const before = layoutView(g, { ...initialView(g.source), zoom: Math.min(fillZoom(g) * depth, 32) })
    const pointer = cell(g, x, y)
    const after = layoutView(g, zoomAt(g, before.view, factor, pointer))
    const [anchor, moved] = [sourcePoint(before, pointer, g.source), sourcePoint(after, pointer, g.source)]
    // Within the pixel the crop rounds to and the cell its rect rounds to.
    const scale = Math.min(before.scale, after.scale)
    const kept =
      Math.abs(moved.x - anchor.x) <= 1 + 1 / scale && Math.abs(moved.y - anchor.y) <= g.cellAspect / scale + 1
    const covers = before.rect.width >= g.stage.width - 1 && before.rect.height >= g.stage.height - 1
    expect({ covers, kept: kept || gaps(g.source, after.crop).includes(0) }).toEqual({ covers: true, kept: true })
  })
})
