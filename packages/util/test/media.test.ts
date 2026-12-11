import { describe, expect, test } from "bun:test"
import { assetType, mentionedAssets, networkPath } from "../src/media.js"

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

  test("reads Windows server paths in their own flavor", () => {
    expect(files("`C:\\proj\\out\\a.png`", "C:\\proj")).toEqual([["C:\\proj\\out\\a.png", ["C:\\proj\\out\\a.png"]]])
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
})

test("tells paths on another host from the server's own", () => {
  expect(["\\\\host\\share\\a.png", "//host/share/a.png", "\\\\?\\C:\\a.png"].map(networkPath)).toEqual([
    true,
    true,
    true,
  ])
  expect(["/work/a.png", "C:\\work\\a.png", "a.png"].map(networkPath)).toEqual([false, false, false])
})
