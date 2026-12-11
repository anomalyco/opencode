import type { ToolResultValue } from "../schema/tools.js"

/** Default wire representation for a raw tool result value: a string is text, anything else is JSON. */
export const defaultToolResultValue = (value: unknown): ToolResultValue =>
  typeof value === "string" ? { type: "text", value } : { type: "json", value }
