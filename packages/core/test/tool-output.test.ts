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
  limits?: Parameters<ToolOutput.Editor["configure"]>[0],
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

const textOf = (result: Tool.NormalizedResult) =>
  result.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n")

describe("ToolOutput", () => {
  it.live("keeps start and end lines around one cut marker and saves the full output", () =>
    withStore(
      (service, fs) =>
        Effect.gen(function* () {
          const output = { items: [1, 2, 3] }
          const lines = Array.from({ length: 100 }, (_, index) => `line ${index + 1}`)
          const full = lines.join("\n")
          const result = yield* service.truncate({ output, content: [{ type: "text", text: full }] })
          expect(result.output).toBe(output)
          const outputPath = result.metadata?.outputPath
          if (typeof outputPath !== "string") throw new Error("expected an output path")
          expect(result.metadata).toEqual({ truncated: true, outputPath })
          expect(yield* fs.readFileString(outputPath)).toBe(full)
          const cut = Buffer.byteLength(lines.slice(5, 95).join("\n") + "\n")
          expect(textOf(result)).toBe(
            [
              lines.slice(0, 5).join("\n"),
              `[lines 6-95 of 100 cut (${cut} bytes); full output saved to ${outputPath}]`,
              lines.slice(95).join("\n"),
            ].join("\n\n"),
          )
        }),
      { maxLines: 10, maxBytes: 100_000 },
    ),
  )

  it.live("keeps the preview when the full output cannot be saved", () =>
    withStore(
      (service, fs, root) =>
        Effect.gen(function* () {
          yield* fs.writeFileString(path.join(root, ToolOutput.DIRECTORY), "not a directory")
          const lines = Array.from({ length: 10 }, (_, index) => `line ${index + 1}`)
          const result = yield* service.truncate({ content: [{ type: "text", text: lines.join("\n") }] })
          expect(result.metadata).toEqual({ truncated: true })
          expect(textOf(result)).toMatch(
            /^line 1\nline 2\n\n\[lines 3-8 of 10 cut \(\d+ bytes\); full output could not be saved: E[A-Z]+: [^\n]+\]\n\nline 9\nline 10$/,
          )
        }),
      { maxLines: 4, maxBytes: 1_000 },
    ),
  )

  it.live("cuts a single long line on UTF-8 character boundaries", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const long = yield* output.truncate({
            content: [{ type: "text", text: "a".repeat(3000) + "b".repeat(3000) }],
          })
          expect(textOf(long)).toMatch(
            /^a{500}\n\n\[part of line 1 of 1 cut \(5 KB\); full output saved to .+\]\n\nb{500}$/,
          )
          const checks = yield* output.truncate({ content: [{ type: "text", text: "✓".repeat(1000) }] })
          expect(textOf(checks)).toMatch(
            /^✓{166}\n\n\[part of line 1 of 1 cut \(2 KB\); full output saved to .+\]\n\n✓{166}$/,
          )
          const emoji = yield* output.truncate({ content: [{ type: "text", text: "😀".repeat(1000) }] })
          expect(textOf(emoji)).toMatch(
            /^(😀){125}\n\n\[part of line 1 of 1 cut \(3 KB\); full output saved to .+\]\n\n(😀){125}$/,
          )
          expect(textOf(emoji).isWellFormed()).toBe(true)
        }),
      { maxLines: 100, maxBytes: 1_000 },
    ),
  )

  it.live("keeps start and end of single-line JSON longer than the byte limit", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const text = JSON.stringify({ items: Array.from({ length: 500 }, (_, index) => index), ok: true })
          const result = yield* output.truncate({ content: [{ type: "text", text }] })
          const shown = textOf(result)
          expect(shown.startsWith(`${text.slice(0, 500)}\n\n[part of line 1 of 1 cut (`)).toBe(true)
          expect(shown.endsWith(`\n\n${text.slice(-500)}`)).toBe(true)
          expect(shown.endsWith(',"ok":true}')).toBe(true)
        }),
      { maxLines: 100, maxBytes: 1_000 },
    ),
  )

  it.live("snaps to whole lines around a long line when they fill over half of each side", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const result = yield* output.truncate({
            content: [{ type: "text", text: ["a".repeat(300), "x".repeat(5000), "b".repeat(300)].join("\n") }],
          })
          expect(textOf(result)).toMatch(/^a{300}\n\n\[line 2 of 3 cut \(5 KB\); .+\]\n\nb{300}$/)
        }),
      { maxLines: 100, maxBytes: 1_000 },
    ),
  )

  it.live("handles very small line and byte limits cleanly", () =>
    withTempDir((tmp) => {
      const layer = AppNodeBuilder.build(LayerNode.group([ToolOutput.node, FSUtil.node]), [
        Global.node.replace(Global.layerWith({ data: tmp.path })),
      ])
      return Effect.gen(function* () {
        const output = yield* ToolOutput.Service

        yield* output.transform((editor) => editor.configure({ maxLines: 0, maxBytes: 1_000 }))
        const zero = yield* output.truncate({ content: [{ type: "text", text: "secret" }] })
        expect(textOf(zero)).toMatch(/^\[line 1 of 1 cut \(6 bytes\); full output saved to .+\]$/)

        yield* output.transform((editor) => editor.configure({ maxLines: 1, maxBytes: 1_000 }))
        const one = yield* output.truncate({ content: [{ type: "text", text: "one\ntwo\nthree" }] })
        expect(textOf(one)).toMatch(/^one\n\n\[lines 2-3 of 3 cut \(9 bytes\); full output saved to .+\]$/)

        yield* output.transform((editor) => editor.configure({ maxLines: 2, maxBytes: 1_000 }))
        const two = yield* output.truncate({ content: [{ type: "text", text: "one\ntwo\nthree" }] })
        expect(textOf(two)).toMatch(/^one\n\n\[line 2 of 3 cut \(4 bytes\); full output saved to .+\]\n\nthree$/)

        yield* output.transform((editor) => editor.configure({ maxLines: 100, maxBytes: 20 }))
        const tiny = yield* output.truncate({ content: [{ type: "text", text: "a".repeat(200) }] })
        expect(textOf(tiny)).toMatch(
          /^a{10}\n\n\[part of line 1 of 1 cut \(180 bytes\); full output saved to .+\]\n\na{10}$/,
        )

        yield* output.transform((editor) => editor.configure({ maxLines: 100, maxBytes: 0 }))
        const zeroBytes = yield* output.truncate({ content: [{ type: "text", text: "secret" }] })
        expect(textOf(zeroBytes)).toMatch(/^\[line 1 of 1 cut \(6 bytes\); full output saved to .+\]$/)
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("handles CRLF, blank lines and trailing newlines accurately", () =>
    withStore(
      (output) =>
        Effect.gen(function* () {
          const crlf = yield* output.truncate({ content: [{ type: "text", text: "one\r\ntwo\r\nthree\r\nfour" }] })
          expect(textOf(crlf)).toMatch(/^one\n\n\[lines 2-3 of 4 cut \(12 bytes\); .+\]\n\nfour$/)

          const blank = yield* output.truncate({ content: [{ type: "text", text: "a\n\n\nb" }] })
          expect(textOf(blank)).toMatch(/^a\n\n\[lines 2-3 of 4 cut \(2 bytes\); .+\]\n\nb$/)

          const trailing = yield* output.truncate({ content: [{ type: "text", text: "one\ntwo\nthree\nfour\n" }] })
          expect(textOf(trailing)).toMatch(/^one\n\n\[lines 2-3 of 4 cut \(10 bytes\); .+\]\n\nfour$/)
        }),
      { maxLines: 2, maxBytes: 1_000 },
    ),
  )

  it.live("joins text parts with a line break only where one is missing and keeps files in place", () =>
    withStore(
      (output, fs) =>
        Effect.gen(function* () {
          const file = { type: "file" as const, uri: "file:///image.png", mime: "image/png" }
          const result = yield* output.truncate({
            content: [{ type: "text", text: "one\ntwo" }, file, { type: "text", text: "three\nfour\nfive" }],
          })
          const outputPath = result.metadata?.outputPath
          if (typeof outputPath !== "string") throw new Error("expected an output path")
          expect(yield* fs.readFileString(outputPath)).toBe("one\ntwo\nthree\nfour\nfive")
          expect(result.content).toEqual([
            {
              type: "text",
              text: expect.stringMatching(/^one\ntwo\n\n\[line 3 of 5 cut \(6 bytes\); .+\]\n\nfour\nfive$/),
            },
            file,
          ])

          const alreadyBroken = yield* output.truncate({
            content: [
              { type: "text", text: "one\n" },
              { type: "text", text: "two" },
              { type: "text", text: "three" },
              { type: "text", text: "four" },
              { type: "text", text: "five" },
            ],
          })
          const brokenPath = alreadyBroken.metadata?.outputPath
          if (typeof brokenPath !== "string") throw new Error("expected an output path")
          expect(yield* fs.readFileString(brokenPath)).toBe("one\ntwo\nthree\nfour\nfive")
        }),
      { maxLines: 4, maxBytes: 100_000 },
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

  it.live("saves the full output given for a shortened text, with one note or marker", () =>
    withStore(
      (output, fs) =>
        Effect.gen(function* () {
          expect(yield* output.limits).toEqual({ maxLines: 4, maxBytes: 100_000 })
          const fits = yield* output.truncate({ content: [{ type: "text", text: "one\n[…]" }] }, { full: "one\ntwo" })
          const fitsPath = fits.metadata?.outputPath
          if (typeof fitsPath !== "string") throw new Error("expected an output path")
          expect(textOf(fits)).toBe(`one\n[…]\n[full output saved to ${fitsPath}]`)
          expect(yield* fs.readFileString(fitsPath)).toBe("one\ntwo")
          // No room for the note on a line of its own, so the text is cut and the marker carries the path.
          const full = yield* output.truncate({ content: [{ type: "text", text: "a\nb\nc\nd" }] }, { full: "all" })
          const fullPath = full.metadata?.outputPath
          if (typeof fullPath !== "string") throw new Error("expected an output path")
          expect(textOf(full).match(/full output saved to/g)).toHaveLength(1)
          expect(textOf(full)).toBe(`a\nb\n\n[line 3 of 4 cut (2 bytes); full output saved to ${fullPath}]\n\nd`)
          expect(yield* fs.readFileString(fullPath)).toBe("all")
        }),
      { maxLines: 4, maxBytes: 100_000 },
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
