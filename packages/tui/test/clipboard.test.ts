import { expect, test } from "bun:test"
import {
  createClipboard,
  type ClipboardReadOptions,
  type ClipboardReadResult,
  type ClipboardService as CoreClipboardService,
  type ClipboardWriteOptions,
  type ClipboardWriteResult,
  type HostClipboardWriteResult,
} from "@opentui/core"
import { createClipboardAdapter } from "../src/clipboard"

function coreClipboard(options: {
  read?: ClipboardReadResult
  write?: ClipboardWriteResult
  onRead?: (input: ClipboardReadOptions) => void
  onWrite?: (text: string, input: ClipboardWriteOptions) => void
}): CoreClipboardService {
  return {
    async read(input) {
      options.onRead?.(input)
      return options.read ?? { status: "empty" }
    },
    async writeText(text, input) {
      options.onWrite?.(text, input)
      return (
        options.write ?? {
          host: { status: "written" },
          terminal: { status: "not-attempted", capability: "unknown" },
        }
      )
    },
    async clear() {
      return {
        host: { status: "cleared" },
        terminal: { status: "not-attempted", capability: "unknown" },
      }
    },
    async dispose() {},
  }
}

function countingClipboard(options: { remote?: boolean; hostWrite?: HostClipboardWriteResult } = {}) {
  const writes = { host: 0, terminal: 0 }
  const clipboard = createClipboardAdapter(
    createClipboard({
      host: {
        maxWriteBytes: 8 * 1024 * 1024,
        async read() {
          return { status: "empty" }
        },
        async writeText() {
          writes.host++
          return options.hostWrite ?? { status: "written" }
        },
        async clear() {
          return { status: "cleared" }
        },
        async dispose() {},
      },
      terminal: {
        remote: options.remote ?? false,
        writeText() {
          writes.terminal++
          return { status: "attempted", capability: "supported" }
        },
        clear() {
          return { status: "attempted", capability: "supported" }
        },
      },
    }),
  )
  return { clipboard, writes }
}

test("adapts OpenTUI image and text reads", async () => {
  const requests: ClipboardReadOptions[] = []
  const image = createClipboardAdapter(
    coreClipboard({
      read: {
        status: "read",
        representation: { mimeType: "image/png", bytes: new Uint8Array([0, 1, 2, 255]) },
      },
      onRead: (input) => requests.push(input),
    }),
  )
  const text = "line 1\r\n\t世界"
  const plain = createClipboardAdapter(
    coreClipboard({
      read: {
        status: "read",
        representation: { mimeType: "text/plain", bytes: new TextEncoder().encode(text) },
      },
    }),
  )

  expect(await image.read()).toEqual({ data: "AAEC/w==", mime: "image/png" })
  expect(await plain.read()).toEqual({ data: text, mime: "text/plain" })
  expect(requests).toEqual([{ preferredTypes: ["image/png", "text/plain"], selection: "clipboard" }])
})

test("writes to the process host without OSC 52 locally", async () => {
  const { clipboard, writes } = countingClipboard()

  expect(await clipboard.write("hello")).toBeUndefined()
  expect(writes).toEqual({ host: 1, terminal: 0 })
})

test("falls back to OSC 52 when the process host write fails", async () => {
  const { clipboard, writes } = countingClipboard({
    hostWrite: { status: "failed", error: new Error("native clipboard failed") },
  })

  expect(await clipboard.write("hello")).toBeUndefined()
  expect(writes).toEqual({ host: 1, terminal: 1 })
})

test("uses OSC 52 without the process host on remote sessions", async () => {
  const { clipboard, writes } = countingClipboard({ remote: true })

  expect(await clipboard.write("hello")).toBeUndefined()
  expect(writes).toEqual({ host: 0, terminal: 1 })
})

test("removes NUL characters before writing", async () => {
  const writes: string[] = []
  const clipboard = createClipboardAdapter(
    coreClipboard({
      onWrite: (text) => writes.push(text),
    }),
  )

  expect(await clipboard.write("before\0after")).toBeUndefined()
  expect(await clipboard.write("clean")).toBeUndefined()
  expect(writes).toEqual(["beforeafter", "clean"])
})

test("rejects only when no clipboard route accepted the write", async () => {
  const writes: [string, ClipboardWriteOptions][] = []
  const failure = new Error("native clipboard failed")
  const fallback = createClipboardAdapter(
    coreClipboard({
      write: {
        host: { status: "written" },
        terminal: { status: "local-failure", capability: "supported" },
      },
    }),
  )
  const clipboard = createClipboardAdapter(
    coreClipboard({
      write: {
        host: { status: "failed", error: failure },
        terminal: { status: "local-failure", capability: "supported" },
      },
      onWrite: (text, input) => writes.push([text, input]),
    }),
  )

  expect(await fallback.write("hello")).toBeUndefined()
  expect(await clipboard.write("hello").then(undefined, (error) => error)).toBe(failure)
  expect(writes).toEqual([["hello", { destination: "best-available", selection: "clipboard" }]])
})

test.each([
  { selections: undefined, failed: "primary", writes: ["clipboard"], rejects: false },
  { selections: ["clipboard", "primary"], failed: "primary", writes: ["clipboard", "primary"], rejects: false },
  { selections: ["clipboard", "primary"], failed: "clipboard", writes: ["clipboard", "primary"], rejects: true },
  { selections: ["primary"], failed: "clipboard", writes: ["primary"], rejects: false },
  { selections: ["primary"], failed: "primary", writes: ["primary"], rejects: true },
] as const)("the first selection decides the write: %o", async (input) => {
  const writes: string[] = []
  const failure = new Error("selection failed")
  const clipboard = createClipboardAdapter(
    createClipboard({
      host: {
        maxWriteBytes: 8 * 1024 * 1024,
        async read() {
          return { status: "empty" }
        },
        async writeText(_text, options) {
          writes.push(options?.selection ?? "clipboard")
          return options?.selection === input.failed ? { status: "failed", error: failure } : { status: "written" }
        },
        async clear() {
          return { status: "cleared" }
        },
        async dispose() {},
      },
      terminal: {
        remote: false,
        writeText() {
          return { status: "not-attempted", capability: "unsupported" }
        },
        clear() {
          return { status: "not-attempted", capability: "unsupported" }
        },
      },
    }),
  )

  const result = await clipboard.write("text", input.selections).then(undefined, (error) => error)
  expect(result).toBe(input.rejects ? failure : undefined)
  expect(writes).toEqual([...input.writes])
})

test.each([
  { selections: ["clipboard", "primary"], rejected: "primary", rejects: false },
  { selections: ["clipboard", "primary"], rejected: "clipboard", rejects: true },
] as const)("only rejects when the first selection rejects: %o", async (input) => {
  const writes: string[] = []
  const failure = new Error("selection rejected")
  const clipboard = createClipboardAdapter(
    coreClipboard({
      onWrite: (_text, options) => {
        const selection = options.selection ?? "clipboard"
        writes.push(selection)
        if (selection === input.rejected) throw failure
      },
    }),
  )

  const result = await clipboard.write("text", input.selections).then(undefined, (error) => error)
  expect(result).toBe(input.rejects ? failure : undefined)
  expect(writes).toEqual([...input.selections])
})

test("rejects reads when no clipboard route is supported", async () => {
  const clipboard = createClipboardAdapter(coreClipboard({ read: { status: "unsupported" } }))

  await expect(clipboard.read()).rejects.toThrow("Clipboard read is not supported on this system")
})
