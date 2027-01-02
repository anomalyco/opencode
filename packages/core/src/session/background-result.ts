export * as BackgroundResult from "./background-result.js"

import { ShellPersistent } from "@opencode/schema/shell-persistent"
import { Option, Schema } from "effect"

const OwnedMetadata = Schema.Union([
  Schema.Struct({
    source: Schema.Literals(["codemode", "generate_image", "generate_video"]),
    jobID: Schema.String,
  }),
  Schema.Struct({
    source: Schema.Literal("shell"),
    jobID: Schema.String,
    ...ShellPersistent.fields,
  }),
  Schema.Struct({
    source: Schema.Literal("subagent"),
    childID: Schema.String,
  }),
])

const decodeOwned = Schema.decodeUnknownOption(Schema.fromJsonString(OwnedMetadata))

export function render(attributes: string, body: string) {
  return `<background-result ${attributes}>\n${body}\n</background-result>`
}

/** Whether a JSON-encoded synthetic `metadata` object came from a non-persistent owned background job. */
export function isOwnedMetadataJson(raw: unknown): boolean {
  const parsed = decodeOwned(raw)
  return Option.isSome(parsed) && !ShellPersistent.isMarked(parsed.value)
}
