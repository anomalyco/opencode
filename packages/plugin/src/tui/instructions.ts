import type { InstructionEntryInfo } from "@opencode/client"
import { KeyPattern, MaxValueBytes } from "@opencode/schema/instruction-entry-limits"

// Snapshot the whole contribution before registering it. Later plugin mutations must
// never turn a valid registration into a failing session.create request.
export function instructionEntries(entries: readonly InstructionEntryInfo[]): InstructionEntryInfo[] {
  if (!Array.isArray(entries)) throw new TypeError("Expected an array of instruction entries")
  return Array.from(entries, ({ key, value }) => {
    if (typeof key !== "string" || !KeyPattern.test(key))
      throw new TypeError(`Instruction entry key must match ${KeyPattern}`)
    const json = JSON.stringify(value, (_, item: unknown) => {
      if (item === null || typeof item === "string" || typeof item === "boolean" || Number.isFinite(item)) return item
      if (typeof item === "object") return item
      throw new TypeError(`Instruction entry "${key}" must contain a JSON value`)
    })
    if (Buffer.byteLength(json, "utf8") > MaxValueBytes)
      throw new RangeError(`Instruction entry "${key}" exceeds ${MaxValueBytes} bytes`)
    return { key, value: JSON.parse(json) }
  })
}
