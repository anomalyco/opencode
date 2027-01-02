import { expect, mock, test } from "bun:test"
import {
  createClipboard,
  type ClipboardReadOptions,
  type ClipboardReadResult,
  type ClipboardService as CoreClipboardService,
  type ClipboardWriteOptions,
  type ClipboardWriteResult,
  type HostClipboardService,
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

test("uses all available routes but skips the process host remotely", async () => {
  const writes = { host: 0, terminal: 0 }
  const host: HostClipboardService = {
    maxWriteBytes: 8 * 1024 * 1024,
    async read() {
      return { status: "empty" }
    },
    async writeText() {
      writes.host++
      return { status: "written" }
    },
    async clear() {
      return { status: "cleared" }
    },
    async dispose() {},
  }
  const clipboard = createClipboardAdapter(
    createClipboard({
      host,
      terminal: {
        remote: true,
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

  expect(await clipboard.write("hello")).toBeUndefined()
  expect(writes).toEqual({ host: 0, terminal: 1 })
})

// Supply tmux replies directly so both paths run on every host without touching a real clipboard.
test("writes directly through OpenTUI outside tmux", async () => {
  const tmux = mock(async () => "")
  const onWrite = mock()
  const clipboard = createClipboardAdapter(coreClipboard({ onWrite }), undefined, tmux)

  await clipboard.write("hello")
  expect(onWrite).toHaveBeenCalledWith("hello", { destination: "all-available", selection: "clipboard" })
  expect(tmux).not.toHaveBeenCalled()
})

test("copies through the viewing tmux client when no OpenTUI route is available", async () => {
  const tmux = mock(async () => "/dev/pts/7\texternal\t/dev/pts/3,/dev/pts/7\n")
  const clipboard = createClipboardAdapter(
    coreClipboard({
      write: { host: { status: "unsupported" }, terminal: { status: "not-attempted", capability: "unsupported" } },
    }),
    "%4",
    tmux,
  )

  await clipboard.write("hello\0 世界")
  expect(tmux).toHaveBeenCalledWith(["display-message", "-p", "-t", "%4", expect.any(String)])
  expect(tmux).toHaveBeenCalledWith(["load-buffer", "-w", "-t", "/dev/pts/7", "-"], "hello 世界")
})

test("forwards through tmux even when OpenTUI reports an OSC 52 attempt", async () => {
  // Over SSH, OpenTUI reports "attempted" as soon as it queues the sequence that tmux can drop.
  const tmux = mock(async () => "/dev/pts/7\texternal\t/dev/pts/7\n")
  const writes: string[] = []
  const clipboard = createClipboardAdapter(
    coreClipboard({
      write: { host: { status: "unsupported" }, terminal: { status: "attempted", capability: "supported" } },
      onWrite: (_, options) => writes.push(options.selection ?? "clipboard"),
    }),
    "%4",
    tmux,
  )

  await clipboard.write("hello", ["clipboard", "primary"])
  expect(tmux).toHaveBeenCalledWith(["load-buffer", "-w", "-t", "/dev/pts/7", "-"], "hello")
  expect(writes).toEqual(["clipboard", "primary"])
})

test.each([
  { reason: "primary-only selection", selection: "primary", client: "/dev/pts/7\texternal\t/dev/pts/7" },
  { reason: "disabled clipboard", selection: "clipboard", client: "/dev/pts/7\toff\t/dev/pts/7" },
  { reason: "detached pane", selection: "clipboard", client: "/dev/pts/7\texternal\t" },
] as const)("does not send text to tmux for a $reason", async ({ selection, client }) => {
  const tmux = mock(async () => client)
  const clipboard = createClipboardAdapter(coreClipboard({}), "%4", tmux)

  await clipboard.write("private", [selection])
  expect(tmux).not.toHaveBeenCalledWith(expect.anything(), "private")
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
  expect(writes).toEqual([["hello", { destination: "all-available", selection: "clipboard" }]])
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
