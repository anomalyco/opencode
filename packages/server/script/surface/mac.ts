import type { Surface } from "@opencode/core/experimental/surface"
import { spawn } from "node:child_process"
import { once } from "node:events"

export function mac(executable: string, kind: "window" | "display", id: string): Surface.Provider {
  const child = spawn(executable, [kind, id], { stdio: ["pipe", "pipe", "inherit"] })
  child.stdin.on("error", () => child.kill())
  const chunks = child.stdout[Symbol.asyncIterator]()
  process.once("exit", () => child.kill())
  return {
    capabilities: {
      control_isolation: kind,
      pointer: false,
      keyboard: false,
      wheel: false,
      clipboard: false,
      resize: false,
      touch: false,
      ime: false,
    },
    blackout() {
      throw Error("View only")
    },
    async input() {
      throw Error("View only")
    },
    async frame() {
      if (child.exitCode !== null || child.stdin.destroyed) throw Error("Capture unavailable")
      if (!child.stdin.write("frame\n")) await once(child.stdin, "drain")
      const buffers: Buffer[] = []
      let size = 0
      while (true) {
        const chunk = await chunks.next()
        if (chunk.done) throw Error("Capture stopped")
        buffers.push(chunk.value)
        size += chunk.value.length
        if (size > 4194308) throw Error("Oversize frame")
        if (size >= 4 && size === 4 + Buffer.concat(buffers, 4).readUInt32BE())
          return Buffer.concat(buffers).subarray(4)
      }
    },
  }
}
