import { describe, expect, test } from "bun:test"
import {
  assetMime,
  assetType,
  mentionedAssets,
  mentionedPrefixedAssets,
  mentionedReplyAssets,
  networkPath,
} from "../src/media.js"

const files = (text: string, directory = "/work/app", home = "/home/me") =>
  mentionedAssets([text], directory, home)[0]!.map((mention) => [mention.text, mention.candidates])

describe("mentionedAssets", () => {
  test("names images, videos and audio in code, words and links, each once", () => {
    expect(
      files("Saved `out/a.png`, then out/a.png again, [the clip](renders/clip.mp4) and voice.mp3. Not notes.md."),
    ).toEqual([
      ["out/a.png", ["/work/app/out/a.png"]],
      ["renders/clip.mp4", ["/work/app/renders/clip.mp4"]],
      ["voice.mp3", ["/work/app/voice.mp3"]],
    ])
  })

  test("tries the forms agents get wrong after the path as written", () => {
    expect(files("`/out/a.png` and `app/out/b.png` and `/tmp/app/c.png`")).toEqual([
      ["/out/a.png", ["/out/a.png", "/work/app/out/a.png"]],
      ["app/out/b.png", ["/work/app/app/out/b.png", "/work/app/out/b.png"]],
      ["/tmp/app/c.png", ["/tmp/app/c.png", "/work/app/tmp/app/c.png", "/work/app/c.png"]],
    ])
  })

  test("looks for a bare name in the folder named before it first", () => {
    expect(files("Wrote to `~/renders/`:\n- `a.png`\n- `/abs/b.png`")).toEqual([
      ["a.png", ["/home/me/renders/a.png", "/work/app/a.png"]],
      ["/abs/b.png", ["/abs/b.png", "/work/app/abs/b.png"]],
    ])
  })

  test("lists each text on its own, carrying a folder named in one into the next", () => {
    const fence = "`".repeat(3)
    expect(
      mentionedAssets(
        [
          "Wrote to `~/renders/`, see `a.png`.",
          "Again `a.png` and `b.png`.",
          fence + "sh\nopen c.png",
          "Then `d.png`.",
        ],
        "/work/app",
        "/home/me",
      ).map((mentions) => mentions.map((mention) => [mention.text, mention.candidates[0]])),
    ).toEqual([
      [["a.png", "/home/me/renders/a.png"]],
      [
        ["a.png", "/home/me/renders/a.png"],
        ["b.png", "/home/me/renders/b.png"],
      ],
      // A code block left open ends with its text.
      [],
      [["d.png", "/home/me/renders/d.png"]],
    ])
  })

  test("skips mentions, flags, globs, other schemes and other hosts", () => {
    expect(
      files(
        "`@shot.png` `-o.mp4` `*.png` https://x.dev/a.png media:abc.png //host/a.png `gpu:/a.png` file:///work/app/ok.png",
      ),
    ).toEqual([["file:///work/app/ok.png", ["/work/app/ok.png"]]])
  })

  test("names documents, and no text file", () => {
    expect(
      files("Wrote `report.pdf`, deck.pptx and [the sheet](out/q3.xlsx). Not `notes.md`, notes.txt or `src/app.ts`."),
    ).toEqual([
      ["report.pdf", ["/work/app/report.pdf"]],
      ["deck.pptx", ["/work/app/deck.pptx"]],
      ["out/q3.xlsx", ["/work/app/out/q3.xlsx"]],
    ])
  })

  test("reads Windows server paths in their own flavor", () => {
    expect(files("`C:\\proj\\out\\a.png`", "C:\\proj")).toEqual([["C:\\proj\\out\\a.png", ["C:\\proj\\out\\a.png"]]])
  })
})

const prefixed = (text: string) =>
  mentionedPrefixedAssets([text])[0]!.map((mention) => [mention.text, mention.environment, mention.path, mention.mime])

describe("mentionedPrefixedAssets", () => {
  test("names a file in another environment by the environment's name", () => {
    expect(
      prefixed(
        [
          "`linux:/work/a.png` `macbook-m5:~/renders/clip.mp4` `win:C:/Users/me/report.pdf`",
          "`win:C:\\Users\\me\\deck.pptx` `wrk_abc123:/out/shot.png` `local:/tmp/a.wav`",
        ].join("\n"),
      ),
    ).toEqual([
      ["linux:/work/a.png", "linux", "/work/a.png", "image/png"],
      ["macbook-m5:~/renders/clip.mp4", "macbook-m5", "~/renders/clip.mp4", "video/mp4"],
      ["win:C:/Users/me/report.pdf", "win", "C:/Users/me/report.pdf", "application/pdf"],
      [
        "win:C:\\Users\\me\\deck.pptx",
        "win",
        "C:\\Users\\me\\deck.pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
      ],
      ["wrk_abc123:/out/shot.png", "wrk_abc123", "/out/shot.png", "image/png"],
      ["local:/tmp/a.wav", "local", "/tmp/a.wav", "audio/wav"],
    ])
  })

  test("keeps each file once per text, and lists each text on its own", () => {
    const text = "`linux:/work/a.png`, again `linux:/work/a.png` and [the clip](linux:/work/a.png), then `linux:/work/b.png`."
    expect(mentionedPrefixedAssets([text, "`linux:/work/a.png`"]).map((mentions) => mentions.map((one) => one.path))).toEqual([
      ["/work/a.png", "/work/b.png"],
      ["/work/a.png"],
    ])
  })

  test("skips schemes, network paths, relative paths, globs, code blocks and text files", () => {
    const fence = "`".repeat(3)
    expect(
      prefixed(
        [
          "`https://x.dev/a.png` `file:///tmp/a.png` `media:abc.png` `data:image/png;base64,iVBORw0`",
          "`//host/a.png` `linux://host/a.png` `win:\\\\host\\share\\a.png` `linux:relative/a.png` `C:\\local\\a.png`",
          "`linux:/work/*.png` `linux:/work/notes.md` `linux:/work/a.png?x=1` `@linux:/work/b.png` `-linux:/work/c.png`",
          fence,
          "sh",
          "`linux:/work/blocked.mp4`",
          fence,
          "`local:/tmp/ok.wav`",
        ].join("\n"),
      ),
    ).toEqual([["local:/tmp/ok.wav", "local", "/tmp/ok.wav", "audio/wav"]])
  })
})

describe("mentionedReplyAssets", () => {
  test("keeps local and prefixed mentions in the order the reply names them", () => {
    const mentions = mentionedReplyAssets(
      ["First a.png, then linux:/work/b.png, then c.png, then wrk_abc123:/out/d.pdf"],
      "/work/app",
      "/home/me",
    )[0]!
    expect(
      mentions.map((mention) =>
        mention.kind === "local"
          ? [mention.kind, mention.text, mention.candidates[0]]
          : [mention.kind, mention.text, mention.environment, mention.path],
      ),
    ).toEqual([
      ["local", "a.png", "/work/app/a.png"],
      ["prefixed", "linux:/work/b.png", "linux", "/work/b.png"],
      ["local", "c.png", "/work/app/c.png"],
      ["prefixed", "wrk_abc123:/out/d.pdf", "wrk_abc123", "/out/d.pdf"],
    ])
  })

  test("deduplicates local and prefixed mentions and tracks local folders in one pass", () => {
    const mentions = mentionedReplyAssets(
      ["Wrote to `/work/out/`: `a.png`, `linux:/work/b.png`, `a.png`, and `linux:/work/b.png`."],
      "/work/app",
      "/home/me",
    )[0]!
    expect(
      mentions.map((mention) =>
        mention.kind === "local"
          ? [mention.kind, mention.text, mention.candidates[0]]
          : [mention.kind, mention.text, mention.environment, mention.path],
      ),
    ).toEqual([
      ["local", "a.png", "/work/out/a.png"],
      ["prefixed", "linux:/work/b.png", "linux", "/work/b.png"],
    ])
  })

  test("accepts workspaces and local paths as prefixes, rejecting URLs, shares and uppercase machine names", () => {
    const text = [
      "`wrk_abc123:/out/a.png` `local:/tmp/b.png` `local:~/c.png`",
      "`https://x.dev/a.png` `file:///tmp/a.png` `data:image/png;base64,iVBORw0` `media:abc.png`",
      "`linux://host/a.png` `win:\\\\host\\share\\a.png` `GPU:/a.png`",
    ].join(" ")
    const mentions = mentionedReplyAssets([text], "/work/app", "/home/me")[0]!
    expect(
      mentions
        .filter((mention) => mention.kind === "prefixed")
        .map((mention) => [mention.text, mention.environment, mention.path]),
    ).toEqual([
      ["wrk_abc123:/out/a.png", "wrk_abc123", "/out/a.png"],
      ["local:/tmp/b.png", "local", "/tmp/b.png"],
      ["local:~/c.png", "local", "~/c.png"],
    ])
  })
})

test("leaves code blocks out", () => {
  const fence = "`".repeat(3)
  expect(files(["Made `a.png`.", fence + "sh", "ffmpeg -i in.mov out.mp4", fence, "And `b.png`."].join("\n"))).toEqual([
    ["a.png", ["/work/app/a.png"]],
    ["b.png", ["/work/app/b.png"]],
  ])
})

describe("assetType", () => {
  test("reads the mime type, or the name when the mime type is generic", () => {
    expect(assetType("image/png")).toBe("image")
    expect(assetType("video/quicktime")).toBe("video")
    expect(assetType("audio/mpeg")).toBe("audio")
    expect(assetType("text/plain", "a.png")).toBeUndefined()
    expect(assetType("application/octet-stream", "a.mov")).toBe("video")
    expect(assetType("audio/ogg; codecs=opus")).toBe("audio")
    expect(assetType("", "IMG_0001.HEIC")).toBe("image")
    expect(assetType("", "take.mkv")).toBe("video")
    expect(assetType("", "memo.caf")).toBe("audio")
  })

  test("reads documents, and no text file, by mime type or name", () => {
    const documents = {
      "a.pdf": "application/pdf",
      "a.doc": "application/msword",
      "a.docx": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
      "a.xls": "application/vnd.ms-excel",
      "a.xlsx": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
      "a.ppt": "application/vnd.ms-powerpoint",
      "a.pptx": "application/vnd.openxmlformats-officedocument.presentationml.presentation",
      "a.rtf": "application/rtf",
      "a.odt": "application/vnd.oasis.opendocument.text",
      "a.ods": "application/vnd.oasis.opendocument.spreadsheet",
      "a.odp": "application/vnd.oasis.opendocument.presentation",
      "a.epub": "application/epub+zip",
      "a.pages": "application/vnd.apple.pages",
      "a.numbers": "application/vnd.apple.numbers",
      "a.key": "application/vnd.apple.keynote",
      "a.zip": "application/zip",
    }
    for (const [name, mime] of Object.entries(documents)) {
      expect(assetMime(name.toUpperCase())).toBe(mime)
      expect(assetType(mime)).toBe("document")
      expect(assetType("application/octet-stream", name)).toBe("document")
    }
    for (const mime of [
      "application/x-iwork-pages-sffpages",
      "application/x-iwork-numbers-sffnumbers",
      "application/x-iwork-keynote-sffkey",
      "application/x-iwork-keynote-sffkeynote",
    ])
      expect(assetType(mime)).toBe("document")
    expect(assetType("text/rtf")).toBe("document")
    expect(assetType("application/x-zip-compressed")).toBe("document")
    for (const name of ["a.md", "a.txt", "a.ts", "a.json", "a.html"]) {
      expect(assetMime(name)).toBeUndefined()
      expect(assetType("", name)).toBeUndefined()
    }
    expect(assetType("text/markdown", "a.md")).toBeUndefined()
    expect(assetType("text/plain", "a.pdf")).toBeUndefined()
    expect(assetType("application/json")).toBeUndefined()
  })
})
test("tells paths on another host from the server's own", () => {
  expect(["\\\\host\\share\\a.png", "//host/share/a.png", "\\\\?\\C:\\a.png"].map(networkPath)).toEqual([
    true,
    true,
    true,
  ])
  expect(["/work/a.png", "C:\\work\\a.png", "a.png"].map(networkPath)).toEqual([false, false, false])
})
