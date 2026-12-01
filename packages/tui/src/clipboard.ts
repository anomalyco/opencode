import {
  createClipboard,
  createHostClipboard,
  createRendererClipboardAdapter,
  decodePasteBytes,
  type ClipboardService as CoreClipboardService,
  type RendererClipboardBoundary,
} from "@opentui/core"
import type { ClipboardContent, ClipboardService } from "./context/clipboard"

export type OwnedClipboardService = Required<ClipboardService> & Readonly<{ dispose(): Promise<void> }>

export type ClipboardRepresentation = Readonly<{ mimeType: string; bytes: Uint8Array }>

/**
 * Last-resort access to the host clipboard through the desktop's command-line
 * tools. Used when the native backend has no usable protocol, for example on
 * Nix, where OpenTUI cannot load `libxcb.so.1` for its X11 fallback.
 */
export type ClipboardTools = Readonly<{
  read(preferredTypes: readonly string[]): Promise<ClipboardRepresentation | undefined>
  /** Returns false when no system helper is available; rejects on a failed write. */
  write(text: string): Promise<boolean>
}>

export type ClipboardAdapterOptions = Readonly<{
  /** Replaces the system tools. Injectable so tests never touch the clipboard. */
  tools?: ClipboardTools
}>

export function createTuiClipboard(renderer: RendererClipboardBoundary): OwnedClipboardService {
  return createClipboardAdapter(
    createClipboard({
      host: createHostClipboard(),
      terminal: createRendererClipboardAdapter(renderer),
    }),
    { tools: linuxClipboardTools() },
  )
}

export function createClipboardAdapter(
  clipboard: CoreClipboardService,
  options: ClipboardAdapterOptions = {},
): OwnedClipboardService {
  return {
    async read(): Promise<ClipboardContent | undefined> {
      const result = await clipboard.read({
        preferredTypes: ["image/png", "text/plain"],
        selection: "clipboard",
      })
      if (result.status === "unsupported" && options.tools) {
        // A native backend can be missing even though the desktop serves the
        // clipboard over its own tools. Treat their empty clipboard as empty.
        const representation = await options.tools.read(["image/png", "text/plain"])
        return representation ? toClipboardContent(representation) : undefined
      }
      if (result.status !== "read") {
        if (result.status === "failed") throw result.error
        if (result.status === "timed-out") throw new Error("Clipboard read timed out")
        if (result.status === "unsupported") throw new Error("Clipboard read is not supported on this system")
        if (result.status === "limit-exceeded") {
          throw new RangeError("Clipboard content exceeded configured read or image conversion limits")
        }
        return undefined
      }

      return toClipboardContent(result.representation)
    },
    async write(text) {
      // OpenTUI rejects NUL before any destination; host clipboard text cannot contain it.
      const content = text.replaceAll("\0", "")
      const result = await clipboard.writeText(content, {
        destination: "all-available",
        selection: "clipboard",
      })
      if (options.tools && (result.host.status === "unsupported" || result.host.status === "failed")) {
        try {
          if (await options.tools.write(content)) return
        } catch (error) {
          if (result.terminal.status !== "attempted" || result.terminal.capability !== "supported") throw error
        }
      }
      if (result.host.status === "written" || result.terminal.status === "attempted") return
      if (result.host.status === "failed") throw result.host.error
      throw new Error(`Clipboard write failed (host: ${result.host.status}, terminal: ${result.terminal.status})`)
    },
    dispose() {
      return clipboard.dispose()
    },
  }
}

function toClipboardContent(representation: ClipboardRepresentation): ClipboardContent | undefined {
  if (representation.mimeType === "image/png") {
    return {
      data: Buffer.from(representation.bytes).toString("base64"),
      mime: representation.mimeType,
    }
  }
  if (representation.mimeType === "text/plain") {
    if (representation.bytes.length === 0) return undefined
    return {
      data: decodePasteBytes(representation.bytes),
      mime: representation.mimeType,
    }
  }
  throw new Error(`Unexpected clipboard MIME type: ${representation.mimeType}`)
}

const LINUX_READ_TIMEOUT_MS = 1_500
const LINUX_WRITE_TIMEOUT_MS = 3_000
const LINUX_MAX_READ_BYTES = 8 * 1024 * 1024

type LinuxClipboardRead = Readonly<{ command: string[]; mimeType: string }>

function linuxClipboardTools(): ClipboardTools | undefined {
  if (process.platform !== "linux") return undefined
  return {
    read: readLinuxClipboard,
    write: writeLinuxClipboard,
  }
}

async function readLinuxClipboard(preferredTypes: readonly string[]): Promise<ClipboardRepresentation | undefined> {
  for (const read of linuxClipboardReads(preferredTypes)) {
    const result = await runLinuxClipboard(read.command, {
      timeoutMs: LINUX_READ_TIMEOUT_MS,
      maxBytes: LINUX_MAX_READ_BYTES,
    })
    if (result && result.bytes.byteLength > 0) return { mimeType: read.mimeType, bytes: result.bytes }
  }
  return undefined
}

function linuxClipboardReads(preferredTypes: readonly string[]): LinuxClipboardRead[] {
  const reads: LinuxClipboardRead[] = []
  const wayland = Boolean(process.env.WAYLAND_DISPLAY)
  const x11 = Boolean(process.env.DISPLAY)
  for (const mimeType of preferredTypes) {
    // wl-paste appends a newline to text reads unless asked not to; xclip does not.
    if (wayland) {
      reads.push({
        command: ["wl-paste", ...(mimeType === "text/plain" ? ["--no-newline"] : ["--type", mimeType])],
        mimeType,
      })
    }
    if (x11) {
      // The default xclip target is UTF8_STRING, which is what text offers usually use.
      reads.push({
        command: ["xclip", "-selection", "clipboard", ...(mimeType === "text/plain" ? [] : ["-t", mimeType]), "-o"],
        mimeType,
      })
    }
  }
  return reads
}

let linuxClipboardWriteQueue: Promise<void> = Promise.resolve()

function writeLinuxClipboard(text: string): Promise<boolean> {
  const write = linuxClipboardWriteQueue.then(() => writeLinuxClipboardRaw(text))
  linuxClipboardWriteQueue = write.then(
    () => {},
    () => {},
  )
  return write
}

async function writeLinuxClipboardRaw(text: string): Promise<boolean> {
  const writes: string[][] = []
  if (process.env.WAYLAND_DISPLAY) writes.push(["wl-copy"])
  if (process.env.DISPLAY) writes.push(["xclip", "-selection", "clipboard", "-i"])
  let failure: unknown
  for (const command of writes) {
    if (!Bun.which(command[0]!)) continue
    try {
      await runLinuxClipboardWrite(command, text)
      return true
    } catch (error) {
      failure ??= error
    }
  }
  if (failure !== undefined) throw failure
  return false
}

async function runLinuxClipboardWrite(command: string[], text: string) {
  const child = Bun.spawn(command, {
    stdin: new TextEncoder().encode(text),
    stdout: "ignore",
    stderr: "pipe",
  })
  const reader = child.stderr.getReader()
  const diagnostic = readClipboardDiagnostic(reader).catch(() => "")
  let timedOut = false
  const timeout = setTimeout(() => {
    timedOut = true
    child.kill()
    void reader.cancel().catch(() => {})
  }, LINUX_WRITE_TIMEOUT_MS)

  try {
    const exit = await child.exited
    if (exit === 0 && !timedOut) return
    const detail = await diagnostic
    if (timedOut) throw new Error(`${command[0]} timed out writing to the clipboard`)
    throw new Error(detail || `${command[0]} exited with status ${exit} writing to the clipboard`)
  } finally {
    clearTimeout(timeout)
    // A background selection owner may inherit stderr after the helper exits.
    if (!timedOut) void reader.cancel().catch(() => {})
  }
}

async function readClipboardDiagnostic(reader: ReadableStreamDefaultReader<Uint8Array>) {
  const decoder = new TextDecoder()
  let text = ""
  let remaining = 1024
  while (true) {
    const { done, value } = await reader.read()
    if (done) return (text + decoder.decode()).trim()
    if (remaining === 0) continue
    text += decoder.decode(value.subarray(0, remaining), { stream: true })
    remaining -= Math.min(value.byteLength, remaining)
  }
}

async function runLinuxClipboard(
  command: string[],
  options: Readonly<{ timeoutMs: number; maxBytes: number }>,
): Promise<{ bytes: Uint8Array } | undefined> {
  if (!Bun.which(command[0]!)) return undefined
  let child
  try {
    child = Bun.spawn(command, {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
    })
  } catch {
    return undefined
  }

  let timedOut = false
  const timeout = setTimeout(() => {
    timedOut = true
    child.kill()
  }, options.timeoutMs)

  try {
    const chunks: Uint8Array[] = []
    let total = 0
    let overflow = false
    const reader = child.stdout!.getReader()
    while (true) {
      const { done, value } = await reader.read()
      if (done) break
      if (!value || value.byteLength === 0) continue
      total += value.byteLength
      if (total > options.maxBytes) {
        overflow = true
        child.kill()
        break
      }
      chunks.push(value)
    }

    const exit = await child.exited
    if (timedOut || overflow || exit !== 0) return undefined

    const bytes = new Uint8Array(total)
    let offset = 0
    for (const chunk of chunks) {
      bytes.set(chunk, offset)
      offset += chunk.byteLength
    }
    return { bytes }
  } finally {
    clearTimeout(timeout)
  }
}
