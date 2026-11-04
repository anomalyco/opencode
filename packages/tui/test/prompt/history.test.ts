import { describe, expect, test } from "bun:test"
import { measureEditText } from "@opentui/core"
import path from "node:path"
import { pathToFileURL } from "node:url"
import { readKeptAttachments } from "../../src/component/prompt/local-attachment"
import {
  appendPrompt,
  isDuplicateEntry,
  MAX_HISTORY_ENTRIES,
  parsePromptHistory,
  removePrompt,
  persistablePrompt,
  type PromptInfo,
} from "../../src/prompt/history"
import { tmpdir } from "../fixture/fixture"

const sha256 = (base64: string) => new Bun.CryptoHasher("sha256").update(Buffer.from(base64, "base64")).digest("hex")

const entry = (text: string, files: PromptInfo["files"] = []): PromptInfo => ({
  text,
  files,
  agents: [],
  pasted: [],
})

describe("prompt history", () => {
  test("recovers valid JSONL entries around corruption", () => {
    const control = entry("a\u001b[31mb\fc\0d\r\n")
    expect(parsePromptHistory(`${JSON.stringify(control)}\nnot-json\n${JSON.stringify(entry("two"))}\n`)).toEqual([
      control,
      entry("two"),
    ])
  })

  test("ignores the legacy parts shape", () => {
    expect(parsePromptHistory(JSON.stringify({ input: "old", parts: [] }))).toEqual([])
  })

  test("retains only the newest entries", () => {
    const input = Array.from({ length: MAX_HISTORY_ENTRIES + 5 }, (_, index) =>
      JSON.stringify(entry(String(index))),
    ).join("\n")
    const result = parsePromptHistory(input)
    expect(result).toHaveLength(MAX_HISTORY_ENTRIES)
    expect(result[0]?.text).toBe("5")
  })

  test("dedupes only identical consecutive entries", () => {
    expect(isDuplicateEntry(undefined, entry("hello"))).toBe(false)
    expect(isDuplicateEntry(entry("hello"), entry("hello"))).toBe(true)
    expect(isDuplicateEntry(entry("foo"), entry("bar"))).toBe(false)
    expect(isDuplicateEntry({ ...entry("ls"), mode: "normal" }, { ...entry("ls"), mode: "shell" })).toBe(false)
  })

  test("does not dedupe entries with different attachments", () => {
    const a = entry("describe this", [{ name: "a.png", uri: "data:image/png;base64,AAA" }])
    const b = entry("describe this", [{ name: "b.png", uri: "data:image/png;base64,BBB" }])
    expect(isDuplicateEntry(a, b)).toBe(false)
  })

  test("preserves duplicate attachment mentions for prompt restoration", () => {
    const value = entry("[Image 1] [Image 1]", [
      {
        name: "clipboard",
        uri: "data:image/png;base64,AAA",
        mention: { start: 0, end: 9, text: "[Image 1]" },
      },
      {
        name: "clipboard",
        uri: "data:image/png;base64,AAA",
        mention: { start: 10, end: 19, text: "[Image 1]" },
      },
    ])

    expect(parsePromptHistory(JSON.stringify(value))).toEqual([value])
  })

  test("keeps a video's local file instead of its bytes, and gives a video of any type without one a file", async () => {
    await using tmp = await tmpdir()
    const image = { uri: "data:image/png;base64,AAAA", path: "/tmp/shot.png" }
    const video = { uri: "data:video/mp4;base64,BBBB", path: "/tmp/my clip.mp4" }
    const restored = ["data:video/mp4;base64,CCCC", "data:video/webm;base64,DDDD", "data:video/x-matroska;base64,CCCC"]
    const files = [image, video, ...restored.map((uri) => ({ uri }))]
    const persisted = persistablePrompt(entry("media", files), tmp.path).files!

    expect(persisted.slice(0, 2)).toEqual([image, { ...video, uri: pathToFileURL(video.path).href }])
    const written = persisted.slice(2).map((file) => file.path!)
    expect(written.map((file) => path.relative(tmp.path, file))).toEqual([
      path.join("prompt-media", `${sha256("CCCC")}.mp4`),
      path.join("prompt-media", `${sha256("DDDD")}.webm`),
      path.join("prompt-media", `${sha256("CCCC")}.x-matroska`),
    ])
    expect(persisted.slice(2).map((file) => file.uri)).toEqual(written.map((file) => pathToFileURL(file).href))
    // Sending reads each file back as the type it was restored with.
    expect((await readKeptAttachments(persisted.slice(2))).files.map((file) => file.uri)).toEqual(restored)
  })

  test.each(["wcwidth", "unicode"] as const)("appends a prompt and shifts ranges by the %s offset", (widthMethod) => {
    const output = appendPrompt(
      { ...entry("日本👨‍👩‍👧\t\f"), pasted: [{ text: "long", source: { start: 0, end: 4, text: "日本" } }] },
      {
        ...entry("@a.ts [Pasted]", [{ uri: "file:///a.ts", mention: { start: 0, end: 5, text: "@a.ts" } }]),
        agents: [{ name: "build" }],
        pasted: [{ text: "more", source: { start: 6, end: 14, text: "[Pasted]" } }],
      },
      widthMethod,
    )

    const offset = measureEditText("日本👨‍👩‍👧\t\f\n\n", { widthMethod })
    expect(output).toEqual({
      text: "日本👨‍👩‍👧\t\f\n\n@a.ts [Pasted]",
      files: [{ uri: "file:///a.ts", mention: { start: offset, end: offset + 5, text: "@a.ts" } }],
      agents: [{ name: "build", mention: undefined }],
      skills: [],
      pasted: [
        { text: "long", source: { start: 0, end: 4, text: "日本" } },
        { text: "more", source: { start: offset + 6, end: offset + 14, text: "[Pasted]" } },
      ],
    })
    expect(appendPrompt(entry(""), entry("next"), widthMethod).text).toBe("next")
  })

  test.each(["wcwidth", "unicode"] as const)(
    "removes an appended prompt but keeps text typed after it",
    (widthMethod) => {
      const first = {
        ...entry("@a.ts keep", [{ uri: "file:///a.ts", mention: { start: 0, end: 5, text: "@a.ts" } }]),
        skills: [],
      }
      const removed = entry("undo", [{ uri: "file:///b.ts", mention: { start: 0, end: 4, text: "undo" } }])
      const appended = appendPrompt(first, removed, widthMethod)
      const at = first.text.length + 2

      expect(removePrompt(appended, removed, at, widthMethod)).toEqual(first)
      expect(removePrompt({ ...appended, text: appended.text + " tail" }, removed, at, widthMethod).text).toBe(
        first.text + "\n\n tail",
      )
      expect(removePrompt({ ...entry("undo tail"), files: [] }, entry("undo", []), 0, widthMethod).text).toBe(" tail")
    },
  )
})
