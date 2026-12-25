export * as ShellPersistent from "./shell-persistent.js"

import { Schema } from "effect"

/**
 * The single definition of a shell job's persistent marker: its field name, schema and model-facing wording live here
 * only, so renaming or reshaping the marker is this module's one edit.
 */
export const field = "persistent" as const

/** The model-facing wording for the marker, kept together so both shell surfaces stay in sync. */
export const wording = {
  marker:
    "Set persistent: true only when someone will use the process after you finish your task; a process started only to help you complete the task is not persistent. Returns immediately and ignores timeout.",
  cleanup: "Before your final message, stop any background process you started that nobody needs after you finish.",
} as const

const inputSchema = Schema.optionalKey(Schema.Boolean).annotate({
  description: wording.marker,
})

/** The marker as model-facing tool input fields, annotated with the model wording. */
export const inputFields: { readonly [K in typeof field]: typeof inputSchema } = { [field]: inputSchema }

const recordSchema = Schema.optionalKey(Schema.Boolean)

/** The marker as persisted/API record fields: unannotated, so model instructions never leak into public schemas. */
export const fields: { readonly [K in typeof field]: typeof recordSchema } = { [field]: recordSchema }

/** The marker set to true, spread into durable data, recovery rows and job metadata. */
export const marked = { [field]: true } as const

/** Whether an input, recovery row, metadata record or durable data carries the marker. */
export const isMarked = (value: unknown): boolean =>
  typeof value === "object" && value !== null && (value as Record<string, unknown>)[field] === true

export type Marker = { readonly [K in typeof field]?: boolean }

/** The marker's field and value when present on a record, ready to spread into a schema-shaped object. */
export const present = (value: Marker | undefined): Marker => {
  const present = value?.[field]
  return present === undefined ? {} : { [field]: present }
}
