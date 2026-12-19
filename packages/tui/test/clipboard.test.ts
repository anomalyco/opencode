import { expect, test } from "bun:test"
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { pathToFileURL } from "node:url"
import {
  createClipboard,
  type ClipboardReadOptions,
  type ClipboardReadResult,
  type ClipboardService as CoreClipboardService,
  type ClipboardWriteOptions,
  type ClipboardWriteResult,
  type HostClipboardService,
} from "@opentui/core"
import {
  createClipboardAdapter,
  linuxClipboardTools,
  linuxClipboardWriteCommands,
  xclipSupportsMimeType,
} from "../src/clipboard"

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

test("rejects reads when no clipboard route is supported", async () => {
  const clipboard = createClipboardAdapter(coreClipboard({ read: { status: "unsupported" } }))

  await expect(clipboard.read()).rejects.toThrow("Clipboard read is not supported on this system")
})

const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47])

test("reads through the system tools when the native clipboard is unsupported", async () => {
  const reads: (readonly string[])[] = []
  const clipboard = createClipboardAdapter(coreClipboard({ read: { status: "unsupported" } }), {
    tools: {
      async read(types) {
        reads.push(types)
        return { mimeType: "image/png", bytes: png }
      },
      async write() {
        return false
      },
    },
  })

  expect(await clipboard.read()).toEqual({ data: Buffer.from(png).toString("base64"), mime: "image/png" })
  expect(reads).toEqual([["image/png", "text/plain"]])
})

test("treats an empty system clipboard as nothing to paste", async () => {
  const clipboard = createClipboardAdapter(coreClipboard({ read: { status: "unsupported" } }), {
    tools: {
      async read() {
        return undefined
      },
      async write() {
        return false
      },
    },
  })

  expect(await clipboard.read()).toBeUndefined()
})

test("keeps the unsupported read error when no system helper can run", async () => {
  const clipboard = createClipboardAdapter(coreClipboard({ read: { status: "unsupported" } }), {
    tools: {
      async read() {
        return false
      },
      async write() {
        return false
      },
    },
  })

  await expect(clipboard.read()).rejects.toThrow("Clipboard read is not supported on this system")
})

test("surfaces a system tool read failure", async () => {
  const clipboard = createClipboardAdapter(coreClipboard({ read: { status: "unsupported" } }), {
    tools: {
      async read() {
        throw new Error("wl-paste timed out reading from the clipboard")
      },
      async write() {
        return false
      },
    },
  })

  await expect(clipboard.read()).rejects.toThrow("wl-paste timed out reading from the clipboard")
})

test.skipIf(process.platform !== "linux")("reports that no Linux clipboard helper can run", async () => {
  const tools = linuxClipboardTools({})
  expect(tools).toBeDefined()
  expect(await tools!.read(["image/png", "text/plain"])).toBe(false)
})

test("passes an explicit text type to wl-copy", () => {
  expect(linuxClipboardWriteCommands({ WAYLAND_DISPLAY: "wayland-0" })).toEqual([
    ["wl-copy", "--type", "text/plain;charset=utf-8"],
  ])
  expect(linuxClipboardWriteCommands({ DISPLAY: ":0" })).toEqual([["xclip", "-selection", "clipboard", "-i"]])
  expect(linuxClipboardWriteCommands({})).toEqual([])
})

test("only reads xclip targets that the selection owner advertises", () => {
  const textTargets = new Set(["TARGETS", "UTF8_STRING"])
  expect(xclipSupportsMimeType(textTargets, "image/png")).toBe(false)
  expect(xclipSupportsMimeType(textTargets, "text/plain")).toBe(true)
  expect(xclipSupportsMimeType(new Set(["STRING"]), "text/plain")).toBe(true)
  expect(xclipSupportsMimeType(new Set(["image/png"]), "image/png")).toBe(true)
  expect(xclipSupportsMimeType(new Set(), "text/plain")).toBe(false)
})

test.skipIf(process.platform !== "linux")(
  "kills clipboard helpers that ignore SIGTERM on timeout",
  async () => {
    const bin = mkdtempSync(join(tmpdir(), "opencode-clipboard-term-"))
    try {
      const shim = `#!/bin/sh\ntrap '' TERM\ni=0\nwhile [ "$i" -lt 15 ]; do sleep 1; i=$((i+1)); done\nexit 0\n`
      for (const name of ["wl-paste", "wl-copy"]) {
        const path = join(bin, name)
        writeFileSync(path, shim, { mode: 0o755 })
        chmodSync(path, 0o755)
      }
      const moduleUrl = pathToFileURL(join(import.meta.dir, "..", "src", "clipboard.ts")).href
      const worker = `
        const { linuxClipboardTools } = await import(${JSON.stringify(moduleUrl)})
        const tools = linuxClipboardTools({ WAYLAND_DISPLAY: "wayland-0" })
        const time = async (fn) => {
          const started = performance.now()
          let error = null
          try { await fn() } catch (caught) { error = caught instanceof Error ? caught.message : String(caught) }
          return { error, ms: Math.round(performance.now() - started) }
        }
        const read = await time(() => tools.read(["image/png", "text/plain"]))
        const write = await time(() => tools.write("x"))
        console.log(JSON.stringify({ read, write }))
      `
      const env: Record<string, string> = {
        ...process.env,
        PATH: `${bin}:${process.env.PATH ?? ""}`,
        WAYLAND_DISPLAY: "wayland-0",
      }
      delete env.DISPLAY
      const child = Bun.spawnSync([process.execPath, "-e", worker], {
        cwd: join(import.meta.dir, ".."),
        env,
        stdout: "pipe",
        stderr: "pipe",
        timeout: 10_000,
      })
      if (child.exitCode !== 0) {
        throw new Error(`worker failed: exit=${child.exitCode} stderr=${new TextDecoder().decode(child.stderr)}`)
      }
      const result = JSON.parse(new TextDecoder().decode(child.stdout)) as {
        read: { error: string | null; ms: number }
        write: { error: string | null; ms: number }
      }
      expect(result.read.error).toContain("timed out reading from the clipboard")
      expect(result.read.ms).toBeLessThan(4_000)
      expect(result.write.error).toContain("timed out writing to the clipboard")
      expect(result.write.ms).toBeLessThan(5_500)
    } finally {
      rmSync(bin, { recursive: true, force: true })
    }
  },
  15_000,
)

test("writes through the system tools when the native host has no backend", async () => {
  const writes: string[] = []
  const clipboard = createClipboardAdapter(
    coreClipboard({
      write: {
        host: { status: "unsupported" },
        terminal: { status: "not-attempted", capability: "unsupported" },
      },
    }),
    {
      tools: {
        async read() {
          return undefined
        },
        async write(text) {
          writes.push(text)
          return true
        },
      },
    },
  )

  expect(await clipboard.write("before\0after")).toBeUndefined()
  expect(writes).toEqual(["beforeafter"])
})

test("keeps the native failure when there is no system helper", async () => {
  const failure = new Error("native clipboard failed")
  const clipboard = createClipboardAdapter(
    coreClipboard({
      write: {
        host: { status: "failed", error: failure },
        terminal: { status: "local-failure", capability: "supported" },
      },
    }),
    {
      tools: {
        async read() {
          return undefined
        },
        async write() {
          return false
        },
      },
    },
  )

  await expect(clipboard.write("hello")).rejects.toThrow("native clipboard failed")
})

test.each(["unknown", "supported"] as const)("handles a rejected helper with %s OSC 52 support", async (capability) => {
  const clipboard = createClipboardAdapter(
    coreClipboard({
      write: { host: { status: "unsupported" }, terminal: { status: "attempted", capability } },
    }),
    {
      tools: {
        async read() {
          return undefined
        },
        async write() {
          throw new Error("Clipboard access denied")
        },
      },
    },
  )

  if (capability === "unknown") {
    await expect(clipboard.write("hello")).rejects.toThrow("Clipboard access denied")
  } else {
    await clipboard.write("hello")
  }
})

test("does not use the system tools when the native host writes", async () => {
  let writes = 0
  const clipboard = createClipboardAdapter(
    coreClipboard({
      write: { host: { status: "written" }, terminal: { status: "not-attempted", capability: "unknown" } },
    }),
    {
      tools: {
        async read() {
          return undefined
        },
        async write() {
          writes++
          return true
        },
      },
    },
  )

  expect(await clipboard.write("hello")).toBeUndefined()
  expect(writes).toBe(0)
})
