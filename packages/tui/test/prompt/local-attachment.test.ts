import { describe, expect, test } from "bun:test"
import FastCheck from "fast-check"
import { truncate } from "node:fs/promises"
import path from "node:path"
import { pathToFileURL } from "node:url"
import {
  MAX_LOCAL_ATTACHMENT_BYTES,
  normalizePastedFilepath,
  oversizedPastedVideo,
  parsePastedFilepaths,
  promptFilesForServer,
  readKeptAttachments,
  readLocalAttachmentWith,
  resolvePastedAttachments,
} from "../../src/component/prompt/local-attachment"
import type { LocalFiles } from "../../src/component/prompt/local-attachment"
import type { PromptFile } from "../../src/prompt/history"
import { tmpdir } from "../fixture/fixture"

function files(input: { mime: string; text?: string; bytes?: Uint8Array }): LocalFiles {
  return {
    mime: async () => input.mime,
    readText: async () => input.text ?? "",
    readBytes: async () => input.bytes ?? new Uint8Array(),
  }
}

describe("prompt local attachments", () => {
  test("parses multi-file drops from POSIX, URI-list, and Windows terminals", () => {
    expect(parsePastedFilepaths("'/tmp/one image.png' /tmp/two\\ image.webp", "linux")).toEqual([
      "/tmp/one image.png",
      "/tmp/two image.webp",
    ])
    expect(parsePastedFilepaths("file:///tmp/one%20image.png\r\nfile:///tmp/two.webp", "linux")).toEqual([
      "/tmp/one image.png",
      "/tmp/two.webp",
    ])
    expect(parsePastedFilepaths("# dropped files\nfile:///tmp/one.png\nfile:///tmp/two.webp", "linux")).toEqual([
      "/tmp/one.png",
      "/tmp/two.webp",
    ])
    expect(parsePastedFilepaths("/tmp/one\\\\image.png /tmp/two.webp", "linux")).toEqual([
      "/tmp/one\\image.png",
      "/tmp/two.webp",
    ])
    expect(parsePastedFilepaths('"C:\\one image.png" "C:\\two.webp"', "win32")).toEqual([
      "C:\\one image.png",
      "C:\\two.webp",
    ])
    expect(parsePastedFilepaths("file:///C:/one%20image.png\r\nfile://server/share/two.webp", "win32")).toEqual([
      "C:\\one image.png",
      "\\\\server\\share\\two.webp",
    ])
    expect(parsePastedFilepaths('"/tmp/O\'Brien.png" /tmp/two.webp', "linux")).toEqual([
      "/tmp/O'Brien.png",
      "/tmp/two.webp",
    ])
  })

  test("maps pasted Windows drive paths to their WSL mount outside Windows", () => {
    expect(normalizePastedFilepath("C:\\Users\\me\\ScreenClip\\{GUID}.png", "linux")).toBe(
      "/mnt/c/Users/me/ScreenClip/{GUID}.png",
    )
    expect(normalizePastedFilepath('"D:/shots/one image.png"', "linux")).toBe("/mnt/d/shots/one image.png")
    expect(normalizePastedFilepath("C:\\Users\\me\\a.png", "win32")).toBe("C:\\Users\\me\\a.png")
  })

  test("rejects unbounded and malformed multi-file drops", () => {
    expect(parsePastedFilepaths("'/tmp/one.png /tmp/two.png", "linux")).toEqual([])
    expect(
      parsePastedFilepaths(Array.from({ length: 33 }, (_, index) => `/tmp/${index}.png`).join(" "), "linux"),
    ).toEqual([])
  })

  test("reads SVG attachments as text", async () => {
    expect(await readLocalAttachmentWith(files({ mime: "image/svg+xml", text: "<svg />" }), "/tmp/image.svg")).toEqual({
      type: "text",
      mime: "image/svg+xml",
      content: "<svg />",
    })
  })

  test("reads image and PDF attachments as bytes", async () => {
    const content = new Uint8Array([1, 2, 3])
    expect(await readLocalAttachmentWith(files({ mime: "application/pdf", bytes: content }), "/tmp/file.pdf")).toEqual({
      type: "binary",
      mime: "application/pdf",
      content,
    })
  })

  test("ignores unsupported and unreadable local files", async () => {
    expect(await readLocalAttachmentWith(files({ mime: "text/plain" }), "/tmp/file.txt")).toBeUndefined()
    expect(
      await readLocalAttachmentWith(
        {
          ...files({ mime: "image/png" }),
          readBytes: async () => Promise.reject(new Error("missing")),
        },
        "/tmp/missing.png",
      ),
    ).toBeUndefined()
    expect(
      await readLocalAttachmentWith(files({ mime: "image/png", bytes: new Uint8Array(2) }), "/tmp/large.png", 1),
    ).toBeUndefined()
  })

  test("resolves a single image path before splitting spaces", async () => {
    await using tmp = await tmpdir()
    const file = path.join(tmp.path, "one image.png")
    await Bun.write(file, new Uint8Array([1, 2, 3]))

    for (const input of [file, `'${file}'`, pathToFileURL(file).href]) {
      expect(await resolvePastedAttachments(input, process.platform)).toEqual([
        { type: "file", uri: "data:image/png;base64,AQID", filename: "one image.png", path: file },
      ])
    }
  })

  test("resolves quoted paths and URI lists as ordered attachments", async () => {
    await using tmp = await tmpdir()
    const image = path.join(tmp.path, "one image.png")
    const pdf = path.join(tmp.path, "two file.pdf")
    await Promise.all([Bun.write(image, new Uint8Array([1, 2, 3])), Bun.write(pdf, new Uint8Array([4, 5, 6]))])

    for (const input of [
      `'${image}' "${pdf}"`,
      `# dropped files\r\n${pathToFileURL(image).href}\r\n${pathToFileURL(pdf).href}`,
    ]) {
      expect(await resolvePastedAttachments(input, process.platform)).toEqual([
        { type: "file", uri: "data:image/png;base64,AQID", filename: "one image.png", path: image },
        { type: "file", uri: "data:application/pdf;base64,BAUG", filename: "two file.pdf", path: pdf },
      ])
    }
  })

  test("falls back to plain text for unsupported or incomplete drops", async () => {
    await using tmp = await tmpdir()
    const image = path.join(tmp.path, "image.png")
    const text = path.join(tmp.path, "notes.txt")
    await Promise.all([Bun.write(image, new Uint8Array([1])), Bun.write(text, "notes")])

    for (const input of [
      "",
      "plain\r\ntext",
      "https://example.com/image.png",
      "C:\\missing\\image.png",
      text,
      `${image} ${text}`,
      `${image} ${path.join(tmp.path, "missing.png")}`,
    ]) {
      expect(await resolvePastedAttachments(input, process.platform)).toBeUndefined()
    }
  })

  test("returns synchronously when no attachment is possible, async when it might be", async () => {
    expect(resolvePastedAttachments("just some plain text", process.platform)).toBeUndefined()

    const pending = resolvePastedAttachments("/nonexistent/pasted.png", process.platform)
    expect(pending).toBeInstanceOf(Promise)
    await expect(pending).resolves.toBeUndefined()
  })

  test("resolves SVG files as text with the original content", async () => {
    await using tmp = await tmpdir()
    const file = path.join(tmp.path, "image.svg")
    const content = "<svg />\r\n"
    await Bun.write(file, content)

    expect(await resolvePastedAttachments(file, process.platform)).toEqual([
      { type: "text", content, filename: "image.svg" },
    ])
  })

  test("shares the byte budget across binary and SVG attachments", async () => {
    await using tmp = await tmpdir()
    const image = path.join(tmp.path, "image.png")
    const svg = path.join(tmp.path, "image.svg")
    const content = "<svg>\u00e9</svg>"
    await Promise.all([
      Bun.write(image, new Uint8Array(MAX_LOCAL_ATTACHMENT_BYTES - Buffer.byteLength(content))),
      Bun.write(svg, content),
    ])

    expect(await resolvePastedAttachments(`${image} ${svg}`, process.platform)).toMatchObject([
      { type: "file", filename: "image.png" },
      { type: "text", content, filename: "image.svg" },
    ])
    await Bun.write(svg, content + " ")
    expect(await resolvePastedAttachments(`${image} ${svg}`, process.platform)).toBeUndefined()

    await Bun.write(image, new Uint8Array(MAX_LOCAL_ATTACHMENT_BYTES + 1))
    expect(await resolvePastedAttachments(image, process.platform)).toBeUndefined()
  })

  test("a paste attaches only when every file is attachable and fits the limits, and names the video that does not", async () => {
    await using tmp = await tmpdir()
    let run = 0
    // Rich media is on more often, as a paste needs it to hold a video.
    const video = FastCheck.oneof({ weight: 3, arbitrary: FastCheck.constant(true) }, FastCheck.constant(false))
    await FastCheck.assert(
      FastCheck.asyncProperty(FastCheck.array(pasted, { minLength: 1, maxLength: 4 }), video, async (items, video) => {
        const root = path.join(tmp.path, String(run++))
        const files = items.map((item, index) => ({ ...item, path: path.join(root, index + item.name + item.type) }))
        for (const file of files) if (file.exists) await sized(file.path, file.size)
        const text = files.map((file) => `'${file.path}'`).join(" ")
        let total = 0
        const breaking = files.find((file) => (total += file.size) > LIMIT)
        const attachable = files.every((file) => file.exists && file.type !== ".txt")
        const attachments = await resolvePastedAttachments(text, process.platform, video)
        // A video stays its path, read when the prompt is sent; an image or a PDF carries its bytes, an SVG its text.
        expect([
          attachments?.map((item) => (item.type === "text" ? item.content.length : bytes(item.uri))),
          video ? await oversizedPastedVideo(text, process.platform) : undefined,
        ]).toEqual([
          attachable && !breaking && (video || !files.some(isVideo))
            ? files.map((file) => (isVideo(file) ? pathToFileURL(file.path).href : file.size))
            : undefined,
          video && attachable && isVideo(breaking) ? breaking!.path : undefined,
        ])
      }),
      { numRuns: 300 },
    )
  })

  test("sending reads every kept file again or names it as left out, and never sends another server's file", async () => {
    await using tmp = await tmpdir()
    // A pasted video, the TUI's own copy of a restored one, one too large to send, one that is gone, and a directory.
    const local = [
      { path: path.join(tmp.path, "clip.MOV"), size: 2, uri: "data:video/quicktime;base64,AAA=" },
      { path: path.join(tmp.path, "0a.x-msvideo"), size: 1, uri: "data:video/x-msvideo;base64,AA==" },
      { path: path.join(tmp.path, "large.mp4"), size: LIMIT + 1 },
      { path: path.join(tmp.path, "gone.mp4") },
      { path: tmp.path },
    ]
    for (const file of local) if (file.size) await sized(file.path, file.size)
    // Kept as its local path, pasted with the bytes it captured, a message's media, or a file the server read from its own
    // machine, maybe recalled from an entry that recorded which server.
    const file = FastCheck.constantFrom(...local).chain((local) =>
      FastCheck.constantFrom<PromptFile>(
        { uri: pathToFileURL(local.path).href, path: local.path, name: "my clip" },
        { uri: pathToFileURL(local.path).href, path: local.path },
        { uri: "data:image/png;base64,AAAA", path: local.path },
        { uri: "media:msg/0" },
        ...[undefined, "", SERVER, OTHER].map((server) => ({ uri: "file:///srv/clip.webm", server })),
      ),
    )
    const input = FastCheck.tuple(FastCheck.array(file, { maxLength: 6 }), FastCheck.boolean(), servers)
    await FastCheck.assert(
      FastCheck.asyncProperty(input, async ([files, localServer, server]) => {
        // Only a `file:` uri is read again. A server's own file goes to a remote server only when it came from it, or
        // nothing says where it came from.
        const outcomes = files.map((file) => {
          const sent = localServer || server === undefined || file.server === undefined || file.server === server
          if (!file.uri.startsWith("file:") || (!file.path && sent)) return file
          const source = local.find((item) => item.path === file.path)
          return source?.uri ? { ...file, uri: source.uri } : (file.name ?? path.basename(file.path ?? file.uri))
        })
        expect(await readKeptAttachments(files, localServer, server)).toEqual({
          files: outcomes.filter((outcome) => typeof outcome !== "string"),
          unreadable: outcomes.filter((outcome) => typeof outcome === "string"),
        })
      }),
      { numRuns: 200 },
    )
  })

  test("bounds the number of resolved paths", async () => {
    await using tmp = await tmpdir()
    const file = path.join(tmp.path, "image.png")
    await Bun.write(file, new Uint8Array([1]))

    expect(await resolvePastedAttachments(Array(32).fill(file).join(" "), process.platform)).toHaveLength(32)
    expect(await resolvePastedAttachments(Array(33).fill(file).join(" "), process.platform)).toBeUndefined()
  })

  test("keeps pasted bytes with source paths only for a local server", async () => {
    await using tmp = await tmpdir()
    const image = path.join(tmp.path, "scrëen shot.png")
    const photo = path.join(tmp.path, "photo.jpg")
    const pdf = path.join(tmp.path, "report.pdf")
    await Promise.all([
      Bun.write(image, new Uint8Array([1, 2, 3])),
      Bun.write(photo, new Uint8Array([7, 8, 9])),
      Bun.write(pdf, new Uint8Array([4, 5, 6])),
    ])
    const pasted = await resolvePastedAttachments(`'${image}' ${photo} "${pdf}"`, process.platform)
    if (!pasted) throw new Error("expected attachments")
    const files: PromptFile[] = [
      ...pasted.map((file, index) => ({
        uri: file.uri ?? "",
        name: file.filename,
        path: file.path,
        mention: { start: index * 10, end: index * 10 + 9, text: `[Image ${index + 1}]` },
      })),
      { uri: "data:image/png;base64,Cg==", name: "clipboard" },
    ]

    const mentions = files.map((file) => file.mention)
    const kept = path.join(tmp.path, "prompt-media")

    await Bun.write(image, new Uint8Array([10, 11, 12]))
    expect(promptFilesForServer(files, true, kept)).toEqual([
      {
        uri: "data:image/png;base64,AQID",
        source: { type: "uri", uri: pathToFileURL(image).href },
        name: "scrëen shot.png",
        mention: mentions[0],
      },
      {
        uri: "data:image/jpeg;base64,BwgJ",
        source: { type: "uri", uri: pathToFileURL(photo).href },
        name: "photo.jpg",
        mention: mentions[1],
      },
      {
        uri: "data:application/pdf;base64,BAUG",
        source: { type: "uri", uri: pathToFileURL(pdf).href },
        name: "report.pdf",
        mention: mentions[2],
      },
      { uri: "data:image/png;base64,Cg==", name: "clipboard" },
    ])
    expect(promptFilesForServer(files, false, kept)).toEqual([
      { uri: "data:image/png;base64,AQID", name: "scrëen shot.png", mention: mentions[0] },
      { uri: "data:image/jpeg;base64,BwgJ", name: "photo.jpg", mention: mentions[1] },
      { uri: "data:application/pdf;base64,BAUG", name: "report.pdf", mention: mentions[2] },
      { uri: "data:image/png;base64,Cg==", name: "clipboard" },
    ])

    await Bun.file(image).delete()
    expect(promptFilesForServer(files, true, kept)?.[0]).toEqual({
      uri: "data:image/png;base64,AQID",
      source: { type: "uri", uri: pathToFileURL(image).href },
      name: "scrëen shot.png",
      mention: mentions[0],
    })

    // The TUI's own copy of a restored video is no source the model should hear about.
    const restored = { uri: "data:video/mp4;base64,AQID", name: "clip.mp4", path: path.join(kept, "0f.mp4") }
    expect(promptFilesForServer([restored], true, kept)).toEqual([{ uri: restored.uri, name: "clip.mp4" }])
  })
})

const SERVER = "https://devbox.example:4096"
const OTHER = "https://other.example"
// Rich media is off when the server is undefined.
const servers = FastCheck.constantFrom(undefined, "", SERVER, OTHER)
const LIMIT = MAX_LOCAL_ATTACHMENT_BYTES
const sized = (file: string, size: number) => Bun.write(file, "").then(() => truncate(file, size))
const bytes = (uri: string) => (uri.startsWith("data:") ? Buffer.from(uri.split(",")[1]!, "base64").length : uri)
const near = (size: number) => FastCheck.integer({ min: size - 1, max: size + 1 })
const isVideo = (file?: { type: string }) => !!file && /^\.(mp4|mov|m4v)$/i.test(file.type)

// A pasted file: its type, and its size within a byte of a few bytes, of half the limit (more often, so two videos cross
// it), of the limit beside a few bytes, or of the limit. Only a video is that large within the limit, which keeps reads
// short. A name the filesystem rejects never exists.
const pasted = FastCheck.record({
  name: FastCheck.oneof(
    { weight: 9, arbitrary: FastCheck.constantFrom("a", "my clip") },
    FastCheck.constantFrom("a".repeat(8192), "clip\0"),
  ),
  type: FastCheck.constantFrom(".png", ".svg", ".pdf", ".mp4", ".MOV", ".m4v", ".png", ".mp4", ".txt"),
  size: FastCheck.oneof(...[2, LIMIT / 2, LIMIT / 2, LIMIT - 2, LIMIT].map(near)),
}).map((file) => ({
  ...file,
  exists: file.name.length < 8 && !file.name.includes("\0"),
  size: isVideo(file) || file.size <= 3 ? file.size : LIMIT + 1,
}))
