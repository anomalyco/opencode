import { describe, expect } from "bun:test"
import path from "path"
import { Clock, Effect } from "effect"
import { TestClock } from "effect/testing"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { ToolOutput } from "@opencode/core/tool-output"
import type { Tool } from "@opencode/core/tool"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { withTempDir } from "./fixture/tmpdir"
import { drain, trackSleeps } from "./lib/clock"
import { it } from "./lib/effect"

const withStore = <A, E, R>(
  body: (output: ToolOutput.Interface, fs: FSUtil.Interface, root: string) => Effect.Effect<A, E, R>,
  limits?: { maxLines?: number; maxBytes?: number; maxInlineFileBytes?: number },
) =>
  withTempDir((tmp) => {
    const layer = AppNodeBuilder.build(LayerNode.group([ToolOutput.node, FSUtil.node]), [
      Global.node.replace(Global.layerWith({ data: tmp.path })),
    ])
    return Effect.gen(function* () {
      const output = yield* ToolOutput.Service
      const fs = yield* FSUtil.Service
      if (limits) yield* output.transform((editor) => editor.configure(limits))
      return yield* body(output, fs, tmp.path)
    }).pipe(Effect.provide(layer))
  })

describe("ToolOutput", () => {
  it.live("writes oversized text and returns a bounded preview", () =>
    withStore(
      (service, fs) =>
        Effect.gen(function* () {
          const output = { items: [1, 2, 3] }
          const result = yield* service.truncate({ output, content: [{ type: "text", text: "one\ntwo\nthree" }] })
          expect(result.output).toBe(output)
          expect(result.metadata).toMatchObject({ truncated: true })
          const outputPath = result.metadata?.outputPath
          expect(typeof outputPath).toBe("string")
          if (typeof outputPath !== "string") return
          expect(yield* fs.readFileString(outputPath)).toBe("one\ntwo\nthree")
          expect(result.content).toEqual([
            { type: "text", text: "one\ntwo" },
            { type: "text", text: `[showing lines 1-2 of 3; full output saved to ${outputPath}]` },
          ])
        }),
      { maxLines: 2, maxBytes: 1_000 },
    ),
  )

  it.live("keeps the preview when the full output cannot be saved", () =>
    withStore(
      (service, fs, root) =>
        Effect.gen(function* () {
          yield* fs.writeFileString(path.join(root, ToolOutput.DIRECTORY), "not a directory")
          const result = yield* service.truncate({ content: [{ type: "text", text: "one\ntwo\nthree" }] })
          expect(result.metadata).toEqual({ truncated: true })
          expect(result.content).toEqual([
            { type: "text", text: "one\ntwo" },
            {
              type: "text",
              text: expect.stringMatching(
                /^\[showing lines 1-2 of 3; full output could not be saved: E[A-Z]+: [^\n]+\]$/,
              ),
            },
          ])
        }),
      { maxLines: 2, maxBytes: 1_000 },
    ),
  )

  it.live("cuts at the byte limit, inside a line when it falls there", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const result = yield* output.truncate({ content: [{ type: "text", text: "one\ntwo" }] })
          expect(result.content).toEqual([
            { type: "text", text: "one\nt" },
            {
              type: "text",
              text: expect.stringMatching(/^\[showing lines 1-2 of 2 \(last line cut\); full output saved to .+\]$/),
            },
          ])
        }),
      { maxLines: 100, maxBytes: 5 },
    ),
  )

  it.live("shows the start of a single line longer than the byte limit", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const text = JSON.stringify({ items: Array.from({ length: 50 }, (_, index) => index) })
          const result = yield* output.truncate({ content: [{ type: "text", text }] })
          expect(result.content).toEqual([
            { type: "text", text: text.slice(0, 20) },
            {
              type: "text",
              text: expect.stringMatching(
                new RegExp("^\\[showing lines 1-1 of 1 \\(last line cut\\); full output saved to .+\\]$"),
              ),
            },
          ])
        }),
      { maxLines: 100, maxBytes: 20 },
    ),
  )

  it.live("never splits a character or an emoji at the cut", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const family = "👨‍👩‍👧‍👦"
          const cases = [
            { text: "ab✓✓✓", shown: "ab✓" },
            { text: `ab${family}cd`, shown: "ab" },
            { text: "ab👍🏽cd", shown: "ab" },
            { text: "ab🇯🇵cd", shown: "ab" },
            { text: "ab𝒳𝒳", shown: "ab𝒳" },
          ]
          for (const item of cases) {
            const result = yield* output.truncate({ content: [{ type: "text", text: item.text }] })
            const first = result.content[0]
            expect(first).toEqual({ type: "text", text: item.shown })
            expect(first?.type === "text" && first.text.isWellFormed()).toBe(true)
          }
        }),
      { maxLines: 100, maxBytes: 7 },
    ),
  )

  it.live("keeps flags and long clusters whole however long the text before them", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const flags = yield* output.truncate({ content: [{ type: "text", text: "a" + "🇯🇵".repeat(40) }] })
          expect(flags.content[0]).toEqual({ type: "text", text: "a" + "🇯🇵".repeat(20) })
          const cluster = "👍" + "🏽\u0301".repeat(60)
          const long = yield* output.truncate({ content: [{ type: "text", text: `ab${cluster}z` }] })
          expect(long.content[0]).toEqual({ type: "text", text: "ab" })
        }),
      { maxLines: 100, maxBytes: 165 },
    ),
  )

  it.live("cuts inside a later text part and leaves out the parts after it", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const inside = yield* output.truncate({
            content: [
              { type: "text", text: "" },
              { type: "text", text: "abc" },
              { type: "text", text: "defgh" },
              { type: "text", text: "" },
            ],
          })
          expect(inside.content).toEqual([
            { type: "text", text: "" },
            { type: "text", text: "abc" },
            { type: "text", text: "de" },
            {
              type: "text",
              text: expect.stringMatching(/^\[showing lines 1-2 of 2 \(last line cut\);/),
            },
          ])
          const between = yield* output.truncate({
            content: [
              { type: "text", text: "abcde" },
              { type: "text", text: "fgh" },
            ],
          })
          expect(between.content).toEqual([
            { type: "text", text: "abcde" },
            { type: "text", text: expect.stringMatching(/^\[showing lines 1-1 of 2;/) },
          ])
        }),
      { maxLines: 100, maxBytes: 6 },
    ),
  )

  it.live("ends a line cut before its line break", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const crlf = yield* output.truncate({ content: [{ type: "text", text: "one\r\ntwo\r\nthree" }] })
          expect(crlf.content).toEqual([
            { type: "text", text: "one" },
            { type: "text", text: expect.stringMatching(/^\[showing lines 1-1 of 3;/) },
          ])
          const blank = yield* output.truncate({ content: [{ type: "text", text: "\nfoo\nbar" }] })
          expect(blank.content).toEqual([{ type: "text", text: expect.stringMatching(/^\[showing lines 1-1 of 3;/) }])
        }),
      { maxLines: 1, maxBytes: 1_000 },
    ),
  )

  it.live("counts a blank last line of the preview", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const result = yield* output.truncate({ content: [{ type: "text", text: "a\n\n\nb" }] })
          expect(result.content).toEqual([
            { type: "text", text: "a\n" },
            { type: "text", text: expect.stringMatching(/^\[showing lines 1-2 of 4;/) },
          ])
        }),
      { maxLines: 2, maxBytes: 1_000 },
    ),
  )

  it.live("shows nothing under a zero line limit", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const result = yield* output.truncate({ content: [{ type: "text", text: "secret" }] })
          expect(result.content).toEqual([{ type: "text", text: expect.stringMatching(/^\[showing 0 lines of 1;/) }])
        }),
      { maxLines: 0, maxBytes: 1_000 },
    ),
  )

  it.live("joins text parts with a line break only where one is missing", () =>
    withStore(
      (output, fs) =>
        Effect.gen(function* () {
          const result = yield* output.truncate({
            content: [
              { type: "text", text: "one\n" },
              { type: "text", text: "two" },
              { type: "text", text: "three" },
            ],
          })
          const outputPath = result.metadata?.outputPath
          expect(typeof outputPath).toBe("string")
          if (typeof outputPath !== "string") return
          expect(yield* fs.readFileString(outputPath)).toBe("one\ntwo\nthree")
          expect(result.content).toEqual([
            { type: "text", text: "one\n" },
            { type: "text", text: "two" },
            { type: "text", text: expect.stringMatching(/^\[showing lines 1-2 of 3;/) },
          ])
        }),
      { maxLines: 2, maxBytes: 1_000 },
    ),
  )

  it.live("keeps model-inline media untouched above the inline file cap while externalizing non-media blobs", () =>
    withStore((output, fs) =>
      Effect.gen(function* () {
        const mediaBytes = new Uint8Array(400 * 1024).fill(0x89)
        const image = {
          type: "file" as const,
          uri: `data:image/png;base64,${Buffer.from(mediaBytes).toString("base64")}`,
          mime: "image/png",
          name: "screenshot.png",
        }
        expect(Buffer.byteLength(image.uri, "utf-8")).toBeGreaterThan(ToolOutput.MAX_INLINE_FILE_BYTES)
        const mediaResult = yield* output.truncate({ content: [{ type: "text", text: "ok" }, image] })
        expect(mediaResult).toEqual({
          content: [{ type: "text", text: "ok" }, image],
          metadata: { truncated: false },
        })

        const blobBytes = new Uint8Array(400 * 1024).fill(0x41)
        const blob = {
          type: "file" as const,
          uri: `data:application/octet-stream;base64,${Buffer.from(blobBytes).toString("base64")}`,
          mime: "application/octet-stream",
          name: "dump.bin",
        }
        const blobResult = yield* output.truncate({ content: [{ type: "text", text: "ok" }, blob] })
        expect(blobResult.metadata).toEqual({ truncated: true })
        expect(blobResult.content[0]).toEqual({ type: "text", text: "ok" })
        const notice = blobResult.content[1]
        expect(notice?.type).toBe("text")
        if (notice?.type !== "text") return
        const match = /^\[file dump\.bin \(application\/octet-stream, 409600 bytes\); saved to (.+\.bin)\]$/.exec(
          notice.text,
        )
        expect(match).not.toBeNull()
        if (!match) return
        expect(yield* fs.readFile(match[1]!)).toEqual(blobBytes)
      }),
    ),
  )

  it.live("keeps small non-media inline data files and externalizes oversized ones to retained files", () =>
    withStore(
      (output, fs) =>
        Effect.gen(function* () {
          const smallBytes = new Uint8Array([1, 2, 3, 4])
          const small = {
            type: "file" as const,
            uri: `data:text/plain;base64,${Buffer.from(smallBytes).toString("base64")}`,
            mime: "text/plain",
            name: "note.txt",
          }
          const smallResult = yield* output.truncate({ content: [{ type: "text", text: "ok" }, small] })
          expect(smallResult).toEqual({
            content: [{ type: "text", text: "ok" }, small],
            metadata: { truncated: false },
          })

          const largeBytes = new Uint8Array(64).fill(0x41)
          const large = {
            type: "file" as const,
            uri: `data:text/plain;base64,${Buffer.from(largeBytes).toString("base64")}`,
            mime: "text/plain",
            name: "large.txt",
          }
          const largeResult = yield* output.truncate({ content: [{ type: "text", text: "ok" }, small, large] })
          expect(largeResult.metadata).toEqual({ truncated: true })
          expect(largeResult.content[0]).toEqual({ type: "text", text: "ok" })
          expect(largeResult.content[1]).toEqual(small)
          const notice = largeResult.content[2]
          expect(notice?.type).toBe("text")
          if (notice?.type !== "text") return
          const match = /^\[file large\.txt \(text\/plain, 64 bytes\); saved to (.+\.txt)\]$/.exec(notice.text)
          expect(match).not.toBeNull()
          if (!match) return
          expect(yield* fs.readFile(match[1]!)).toEqual(largeBytes)
        }),
      { maxLines: 100, maxBytes: 1_000, maxInlineFileBytes: 64 },
    ),
  )

  it.live("keeps a failure marker when an oversized non-media inline data file cannot be saved", () =>
    withStore(
      (output, fs, root) =>
        Effect.gen(function* () {
          yield* fs.writeFileString(path.join(root, ToolOutput.DIRECTORY), "not a directory")
          const largeBytes = new Uint8Array(64).fill(0x42)
          const result = yield* output.truncate({
            content: [
              {
                type: "file",
                uri: `data:application/octet-stream;base64,${Buffer.from(largeBytes).toString("base64")}`,
                mime: "application/octet-stream",
              },
            ],
          })
          expect(result.metadata).toEqual({ truncated: true })
          expect(result.content).toEqual([
            {
              type: "text",
              text: expect.stringMatching(
                /^\[file application\/octet-stream, 64 bytes; could not be saved: E[A-Z]+: [^\n]+\]$/,
              ),
            },
          ])
        }),
      { maxLines: 100, maxBytes: 1_000, maxInlineFileBytes: 32 },
    ),
  )

  it.live("keeps non-data file URIs untouched even under a tight inline file limit", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const ref = { type: "file" as const, uri: `media:${"a".repeat(64)}`, mime: "text/plain", name: "note.txt" }
          const result = yield* output.truncate({ content: [ref] })
          expect(result).toEqual({ content: [ref], metadata: { truncated: false } })
        }),
      { maxLines: 100, maxBytes: 1_000, maxInlineFileBytes: 16 },
    ),
  )

  it.live("truncates text and externalizes oversized non-media inline files in the same result", () =>
    withStore(
      (output, fs) =>
        Effect.gen(function* () {
          const raw = new Uint8Array(64).fill(0x43)
          const result = yield* output.truncate({
            content: [
              { type: "text", text: "one\ntwo\nthree" },
              {
                type: "file",
                uri: `data:application/json;base64,${Buffer.from(raw).toString("base64")}`,
                mime: "application/json",
              },
            ],
          })
          expect(result.metadata).toMatchObject({ truncated: true, outputPath: expect.any(String) })
          expect(result.content[0]).toEqual({ type: "text", text: "one\ntwo" })
          expect(result.content[1]).toEqual({
            type: "text",
            text: expect.stringMatching(/^\[showing lines 1-2 of 3; full output saved to /),
          })
          const fileNotice = result.content[2]
          expect(fileNotice?.type).toBe("text")
          if (fileNotice?.type !== "text") return
          const match = /^\[file application\/json, 64 bytes; saved to (.+\.json)\]$/.exec(fileNotice.text)
          expect(match).not.toBeNull()
          if (!match) return
          expect(yield* fs.readFile(match[1]!)).toEqual(raw)
        }),
      { maxLines: 2, maxBytes: 1_000, maxInlineFileBytes: 32 },
    ),
  )

  it.live("preserves mixed content ordering", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const file = { type: "file" as const, uri: "file:///image.png", mime: "image/png" }
          const result = yield* output.truncate({
            content: [{ type: "text", text: "before" }, file, { type: "text", text: "after\nomitted" }],
          })
          expect(result.content).toEqual([
            { type: "text", text: "before" },
            file,
            { type: "text", text: "after" },
            { type: "text", text: expect.stringMatching(/^\[showing lines 1-2 of 3; full output saved to /) },
          ])
        }),
      { maxLines: 2, maxBytes: 1_000 },
    ),
  )

  it.live("skips results that report a truncation state", () =>
    withStore((output) =>
      Effect.gen(function* () {
        const content: Tool.NormalizedResult["content"] = [{ type: "text", text: "one\ntwo" }]
        const truncated = { content, metadata: { truncated: true, source: "tool" } }
        const retained = { content, metadata: { truncated: false, source: "tool" } }
        expect(yield* output.truncate(truncated)).toBe(truncated)
        expect(yield* output.truncate(retained)).toBe(retained)
      }),
    ),
  )

  it.live("marks results that fit without changing their content", () =>
    withStore((output) =>
      Effect.gen(function* () {
        const content = [{ type: "text" as const, text: "small" }]
        expect(yield* output.truncate({ content })).toEqual({ content, metadata: { truncated: false } })
      }),
    ),
  )

  it.live("does not count a trailing newline as another line", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          expect(yield* output.truncate({ content: [{ type: "text", text: "one\ntwo\n" }] })).toEqual({
            content: [{ type: "text", text: "one\ntwo\n" }],
            metadata: { truncated: false },
          })
        }),
      { maxLines: 2, maxBytes: 1_000 },
    ),
  )

  it.live("reports a trailing newline omitted by the byte limit", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const result = yield* output.truncate({ content: [{ type: "text", text: "one\n" }] })
          expect(result.content).toEqual([
            { type: "text", text: "one" },
            {
              type: "text",
              text: expect.stringMatching(/^\[showing lines 1-1 of 1; full output saved to /),
            },
          ])
        }),
      { maxLines: 2, maxBytes: 3 },
    ),
  )

  it.live("uses file modification time when IDs wrap", () =>
    withStore((output, fs, root) =>
      Effect.gen(function* () {
        const directory = path.join(root, ToolOutput.DIRECTORY)
        const old = path.join(directory, ToolOutput.fileName(2 ** 36 - 1))
        const recent = path.join(directory, ToolOutput.fileName(2 ** 36 + 1))
        yield* fs.ensureDir(directory)
        yield* fs.writeFileString(old, "old")
        yield* fs.writeFileString(recent, "recent")
        yield* fs.utimes(old, new Date(), new Date(Date.now() - 8 * 24 * 60 * 60 * 1_000))
        yield* output.cleanup()
        expect(yield* fs.exists(old)).toBe(false)
        expect(yield* fs.exists(recent)).toBe(true)
      }),
    ),
  )

  it.effect("only keeps the hourly cleanup timer armed while retained files exist", () =>
    withTempDir((tmp) =>
      Effect.gen(function* () {
        const sleeps = yield* trackSleeps
        const layer = AppNodeBuilder.build(LayerNode.group([ToolOutput.node, FSUtil.node]), [
          Global.node.replace(Global.layerWith({ data: tmp.path })),
        ])
        yield* Effect.gen(function* () {
          const output = yield* ToolOutput.Service
          const fs = yield* FSUtil.Service
          const waitUntil = Effect.fnUntraced(function* <E>(predicate: Effect.Effect<boolean, E>) {
            const deadline = Date.now() + 10_000
            while (Date.now() < deadline) {
              if (yield* predicate) return
              yield* TestClock.withLive(Effect.sleep("1 millis"))
              yield* Effect.yieldNow
            }
            if (!(yield* predicate)) return yield* Effect.die(new Error("timed out waiting for tool-output sweeper"))
          })

          // Drain the initial empty-directory startup sweep and verify no timer was armed.
          yield* drain
          expect(sleeps.pending()).toBe(0)
          expect(sleeps.total()).toBe(0)

          // Saving a file wakes the hourly cleanup timer.
          const file = yield* output.save(new TextEncoder().encode("hello"), ".txt")
          yield* waitUntil(Effect.sync(() => sleeps.pending() === 1))
          expect(sleeps.pending()).toBe(1)

          // Backdate past the 7-day retention and advance 1 hour so the sweeper deletes it and parks again.
          yield* fs.utimes(file, new Date(), new Date(Date.now() - 8 * 24 * 60 * 60 * 1_000))
          yield* TestClock.adjust("1 hour")
          yield* waitUntil(fs.exists(file).pipe(Effect.map((exists) => !exists && sleeps.pending() === 0)))
          expect(yield* fs.exists(file)).toBe(false)
          expect(sleeps.pending()).toBe(0)

          const before = sleeps.total()
          yield* TestClock.adjust("3 hours")
          yield* drain
          expect(sleeps.pending()).toBe(0)
          expect(sleeps.total()).toBe(before)
        }).pipe(Effect.provide(layer), Effect.provideService(Clock.Clock, sleeps.clock))
      }),
    ),
  )
})
