import { describe, expect, test } from "bun:test"
import { measureEditText } from "@opentui/core"
import FastCheck from "fast-check"
import { mkdir, readdir, stat, utimes } from "node:fs/promises"
import path from "node:path"
import { pathToFileURL } from "node:url"
import { readKeptAttachments } from "../../src/component/prompt/local-attachment"
import {
  appendPrompt,
  isDuplicateEntry,
  keepPromptMedia,
  MAX_HISTORY_ENTRIES,
  parsePromptHistory,
  removePrompt,
  persistablePrompt,
  promptMediaDirectory,
  prunePromptMedia,
  type PromptFile,
  type PromptInfo,
} from "../../src/prompt/history"
import { tmpdir } from "../fixture/fixture"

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

  test("keeps each session, directory and unscoped entries within their cap and the stored total", () => {
    const scoped = Array.from({ length: 4 }, (_, session) =>
      Array.from({ length: MAX_HISTORY_ENTRIES + 2 }, (_, index) =>
        JSON.stringify({ ...entry(`${session}-${index}`), sessionID: `ses_${session}`, directory: `/proj/${session}` }),
      ),
    )
      .flat()
      .join("\n")
    const result = parsePromptHistory(scoped)
    expect(result).toHaveLength(4 * MAX_HISTORY_ENTRIES)
    expect(result[0]).toEqual({ ...entry("0-2"), sessionID: "ses_0", directory: "/proj/0" })
    expect(result.at(-1)).toEqual({
      ...entry(`3-${MAX_HISTORY_ENTRIES + 1}`),
      sessionID: "ses_3",
      directory: "/proj/3",
    })
    expect(result.filter((line) => line.sessionID === "ses_1")).toHaveLength(MAX_HISTORY_ENTRIES)
  })

  test("keeps legacy unscoped entries alongside scoped ones up to the stored total", () => {
    const entries = Array.from({ length: 60 }, (_, index) => JSON.stringify(entry(String(index)))).join("\n")
    const result = parsePromptHistory(entries)
    expect(result).toHaveLength(MAX_HISTORY_ENTRIES)
    expect(result[0]?.text).toBe("10")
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

  test("keeps an image or a video as its file and every other file as it was, and loads back what it saved", async () => {
    await using tmp = await tmpdir()
    // A file where the kept videos' directory belongs fails every write, so a video keeps its bytes.
    await Bun.write(promptMediaDirectory(path.join(tmp.path, "blocked")), "")
    const input = FastCheck.tuple(promptFiles, FastCheck.constantFrom("", SERVER), FastCheck.boolean())
    await FastCheck.assert(
      FastCheck.asyncProperty(input, async ([files, server, writable]) => {
        const state = writable ? tmp.path : path.join(tmp.path, "blocked")
        const save = (prompt: PromptInfo) => persistablePrompt(prompt, state, server)
        const load = (prompt: PromptInfo) => parsePromptHistory(JSON.stringify(prompt))[0]!
        const saved = save(entry("media", files))
        const restored = (list: PromptFile[]) => list.filter((_, index) => isRestored(files[index]!))
        expect({
          files: saved.files,
          // A kept video is named for its content, so saving again gives the same entry.
          again: [load(saved), save(entry("media", files)), save(saved)],
          // An entry written before servers were recorded loads with its server files' server unknown.
          legacy: load(entry("media", files)).files,
          read: (await readKeptAttachments(restored(saved.files!), true, server)).files.map((file) => file.uri),
        }).toEqual({
          files: files.map((file, index) => {
            if (isServerFile(file)) return { ...file, server: file.server ?? server }
            if (!/^data:(video|image)\//.test(file.uri) || !(writable || file.path)) return file
            const local = file.path ?? path.join(promptMediaDirectory(state), path.basename(saved.files![index]!.path!))
            return { ...file, uri: pathToFileURL(local).href, path: local }
          }),
          again: [saved, saved, saved],
          legacy: files.map((file) => (isServerFile(file) ? { ...file, server: file.server ?? "" } : file)),
          read: restored(files).map((file) => file.uri),
        })
      }),
      { numRuns: 200 },
    )
  })

  test("prunes exactly the kept videos past the grace window that no history or stash entry names", async () => {
    await using tmp = await tmpdir()
    let run = 0
    // Each kept video's age in hours and what names it.
    const hours = FastCheck.oneof(FastCheck.nat(23), FastCheck.integer({ min: 25, max: 96 }))
    const video = FastCheck.tuple(hours, FastCheck.constantFrom("history", "stash", "composer", "none"))
    const entryFile = FastCheck.constantFrom("present", "missing", "unreadable")
    const input = FastCheck.tuple(FastCheck.array(video, { maxLength: 6 }), entryFile, entryFile)
    await FastCheck.assert(
      FastCheck.asyncProperty(input, async ([videos, history, stash]) => {
        const state = path.join(tmp.path, String(run++))
        const files = videos.map((_, index) => path.join(promptMediaDirectory(state), `${index}.mp4`))
        // The user's own file, which putting it back in the composer leaves alone.
        const own = path.join(state, "clip.mp4")
        for (const [index, file] of [...files, own].entries()) {
          const time = new Date(Date.now() - (videos[index]?.[0] ?? 48) * 3_600_000)
          await Bun.write(file, "").then(() => utimes(file, time, time))
        }
        const by = (name: string) => files.filter((_, index) => videos[index]![1] === name)
        for (const [name, kind] of Object.entries({ history, stash })) {
          const target = path.join(state, `prompt-${name}.jsonl`)
          if (kind === "present") await Bun.write(target, JSON.stringify(kept(by(name))))
          if (kind === "unreadable") await mkdir(target)
        }
        keepPromptMedia(kept([...by("composer"), own]), state)
        await prunePromptMedia(state)
        // Nothing goes when an entry file cannot be read: it may name any of them.
        const present = { history: history === "present", stash: stash === "present", composer: true, none: false }
        const stays = videos.map(([age, name]) => age < 24 || present[name] || [history, stash].includes("unreadable"))
        expect([
          (await readdir(promptMediaDirectory(state)).catch(() => [])).toSorted(),
          Date.now() - (await stat(own)).mtimeMs > 47 * 3_600_000,
        ]).toEqual([files.filter((_, index) => stays[index]).map((file) => path.basename(file)), true])
      }),
      { numRuns: 100 },
    )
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

const SERVER = "https://devbox.example:4096"
// Every kind of prompt file: a video as bytes, as a restore gives it, with or without the file it was pasted from; a
// pasted video; a pasted image's bytes; a file the server read from its own machine, maybe recalled from an entry that
// recorded which server; and an @ mention. The video types include ones Bun names by extension.
const file = FastCheck.tuple(
  FastCheck.constantFrom("mp4", "quicktime", "x-m4v", "webm", "3gpp", "ogg", "x-matroska", "x-msvideo"),
  FastCheck.uint8Array({ maxLength: 12 }),
  FastCheck.constantFrom<PromptFile>(
    { uri: "", name: "clip.mp4", mention: { start: 0, end: 9, text: "[Video 1]" } },
    { uri: "", path: "/tmp/my clip.mp4" },
    { uri: pathToFileURL("/tmp/clip.mov").href, path: "/tmp/clip.mov" },
    { uri: "data:image/png;base64,AAAA", path: "/tmp/shot.png", name: "shot.png" },
    { uri: "data:image/png;base64,AAAA", name: "clipboard", mention: { start: 0, end: 9, text: "[Image 1]" } },
    { uri: "file:///srv/shot.png", mention: { start: 0, end: 9, text: "[Image 1]" } },
    ...["", SERVER, "https://other.example"].map((server) => ({ uri: "file:///srv/shot.png", server })),
    { uri: "file:///srv/a.ts", mention: { start: 0, end: 5, text: "@a.ts" } },
  ),
).map(([type, bytes, file]) =>
  file.uri ? file : { ...file, uri: `data:video/${type};base64,${Buffer.from(bytes).toString("base64")}` },
)
const promptFiles = FastCheck.array(file, { maxLength: 6 })
const reference = (file: string) => ({ uri: pathToFileURL(file).href, path: file })
const kept = (list: string[]) => entry("clips", list.map(reference))
const isServerFile = (file: PromptFile) => /^file:/.test(file.uri) && !file.path && !file.mention?.text.startsWith("@")
const isRestored = (file: PromptFile) => /^data:(video|image)\//.test(file.uri) && !file.path
