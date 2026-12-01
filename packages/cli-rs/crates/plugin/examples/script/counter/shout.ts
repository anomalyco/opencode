// The `shout` fence: each line of the block in capitals, bold. A module of its own, which `init.ts` imports.
import type { Fence, Fenced, Read } from "opencode:plugin"

export default function shout(_read: Read, fence: Fence): Fenced {
  const lines = fence.code
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line) => [{ text: line.toUpperCase(), bold: true }])
  return { type: "lines", lines }
}
