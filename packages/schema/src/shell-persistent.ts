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
    "Set persistent: true only when someone will use the process after you finish your task; a process started only to help you complete the task is not persistent.",
  cleanup: "Before your final message, stop any background process you started that nobody needs after you finish.",
} as const

export const schema = Schema.optionalKey(Schema.Boolean).annotate({
  description: wording.marker,
})

/** The marker as input/record fields: `{ persistent?: boolean }`. */
export const fields: { readonly [K in typeof field]: typeof schema } = { [field]: schema }

/** The marker set to true, spread into durable data, recovery rows and job metadata. */
export const marked = { [field]: true } as const

/** Whether an input, recovery row, metadata record or durable data carries the marker. */
export const isMarked = (value: unknown): boolean =>
  typeof value === "object" && value !== null && (value as Record<string, unknown>)[field] === true

type Marker = { readonly [K in typeof field]?: boolean }

/** The marker's field and value when present on a record, ready to spread into a schema-shaped object. */
export const present = (value: Marker | undefined): Marker => {
  const present = value?.[field]
  return present === undefined ? {} : { [field]: present }
}
