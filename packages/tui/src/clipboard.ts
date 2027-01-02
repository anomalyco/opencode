import {
  createClipboard,
  createHostClipboard,
  createRendererClipboardAdapter,
  decodePasteBytes,
  type ClipboardService as CoreClipboardService,
  type RendererClipboardBoundary,
} from "@opentui/core"
import { execFile } from "node:child_process"
import { pipeline } from "node:stream/promises"
import { promisify } from "node:util"
import type { ClipboardContent, ClipboardService } from "./context/clipboard"

export type OwnedClipboardService = Required<ClipboardService> & Readonly<{ dispose(): Promise<void> }>

export function createTuiClipboard(renderer: RendererClipboardBoundary): OwnedClipboardService {
  return createClipboardAdapter(
    createClipboard({
      host: createHostClipboard(),
      terminal: createRendererClipboardAdapter(renderer),
    }),
    process.env.TMUX && process.env.TMUX_PANE,
  )
}

export function createClipboardAdapter(
  clipboard: CoreClipboardService,
  tmuxPane?: string,
  run = runTmux,
): OwnedClipboardService {
  return {
    async read(): Promise<ClipboardContent | undefined> {
      const result = await clipboard.read({
        preferredTypes: ["image/png", "text/plain"],
        selection: "clipboard",
      })
      if (result.status !== "read") {
        if (result.status === "failed") throw result.error
        if (result.status === "timed-out") throw new Error("Clipboard read timed out")
        if (result.status === "unsupported") throw new Error("Clipboard read is not supported on this system")
        if (result.status === "limit-exceeded") {
          throw new RangeError("Clipboard content exceeded configured read or image conversion limits")
        }
        return undefined
      }

      if (result.representation.mimeType === "image/png") {
        return {
          data: Buffer.from(result.representation.bytes).toString("base64"),
          mime: result.representation.mimeType,
        }
      }
      if (result.representation.mimeType === "text/plain") {
        if (result.representation.bytes.length === 0) return undefined
        return {
          data: decodePasteBytes(result.representation.bytes),
          mime: result.representation.mimeType,
        }
      }
      throw new Error(`Unexpected clipboard MIME type: ${result.representation.mimeType}`)
    },
    async write(text, selections = ["clipboard"]) {
      // OpenTUI rejects NUL before any destination; host clipboard text cannot contain it.
      const payload = text.replaceAll("\0", "")
      // Neither an OSC 52 attempt nor a successful tmux exit confirms delivery. Keep both routes active.
      const [tmux, first] = await Promise.allSettled([
        // load-buffer -w writes the system clipboard. A primary-only selection must leave it alone.
        tmuxPane && selections.includes("clipboard") && writeTmux(payload, tmuxPane, run),
        ...selections.map((selection) => clipboard.writeText(payload, { destination: "all-available", selection })),
      ])
      if (!first) return
      if (first.status === "rejected") throw first.reason
      if (selections[0] === "clipboard" && tmux.status === "fulfilled" && tmux.value) return
      const result = first.value
      if (result.host.status === "written" || result.terminal.status === "attempted") return
      if (result.host.status === "failed") throw result.host.error
      throw new Error(`Clipboard write failed (host: ${result.host.status}, terminal: ${result.terminal.status})`)
    },
    dispose() {
      return clipboard.dispose()
    },
  }
}

// With allow-passthrough off, tmux drops OpenTUI's wrapped OSC 52. Asking tmux to send
// its own clipboard sequence reaches the client without enabling passthrough for the pane.
async function writeTmux(text: string, pane: string, run: typeof runTmux) {
  const format = "#{client_tty}\t#{set-clipboard}\t#{window_active_clients_list}"
  const target = await run(["display-message", "-p", "-t", pane, format])
  const [client, mode, viewers] = target.trimEnd().split("\t")
  // For a detached session, display-message can pick a client from another session.
  if (!client || mode === "off" || !viewers?.split(",").includes(client)) return false
  // Send the text on stdin to keep clipboard contents out of process listings.
  await run(["load-buffer", "-w", "-t", client, "-"], text)
  return true
}

async function runTmux(args: string[], input?: string) {
  const proc = promisify(execFile)("tmux", args, { timeout: 2000 })
  const [result] = await Promise.all([proc, input !== undefined && pipeline([input], proc.child.stdin!)])
  return result.stdout
}
