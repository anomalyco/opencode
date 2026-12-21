export const REDACTED = "[REDACTED]"

const secretKey =
  /(?:apikey|secret|password|passwd|passphrase|pwd|pw|token|authorization|cookie|credential|privatekey|accesskey|sessionkey|signature|bearer)/
const fillFields = new Set(["text", "value"])
const normalizeKey = (key: string) => key.replace(/[^a-zA-Z0-9]/g, "").toLowerCase()
const isFillTool = (tool: string | undefined) =>
  tool !== undefined &&
  tool
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .includes("fill")

/**
 * Redacts secret-named argument values and browser fill text payloads from input echoes.
 * Free-form fields such as `command`, `content`, and edit strings stay visible for diagnostics.
 */
export function redactToolInput(tool: string | undefined, value: unknown): unknown {
  return redactValue(tool, value, undefined, true)
}

function redactValue(tool: string | undefined, value: unknown, key: string | undefined, root: boolean): unknown {
  if (key !== undefined) {
    const name = normalizeKey(key)
    if (secretKey.test(name)) return REDACTED
    if (isFillTool(tool) && fillFields.has(name)) return REDACTED
  }
  if (typeof value === "string") return root && value !== "" ? REDACTED : value
  if (Array.isArray(value)) return value.map((item) => redactValue(tool, item, undefined, root))
  if (value !== null && typeof value === "object")
    return Object.fromEntries(Object.entries(value).map(([name, item]) => [name, redactValue(tool, item, name, false)]))
  return value
}
