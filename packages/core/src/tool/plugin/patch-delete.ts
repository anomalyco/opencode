import { isUtf8 } from "node:buffer"
import type { FileDiff } from "@opencode/schema/file-diff"
import { Bom } from "@opencode/util/bom"
import { Effect } from "effect"
import type { FileAccess } from "../../file-access.js"
import { fileDiff } from "./file-diff.js"

/** A delete needs the old contents only for the preview. Bound them across all deletes in one patch. */
export function deletionPreviews() {
  let remaining = 1024 * 1024

  return Effect.fn("PatchTool.deletePreview")(function* (target: FileAccess.Target, previous: string | undefined) {
    // A ranged read still checks the file kind and follows symlinks. The extra byte detects overflow
    // even when the filesystem reports a size of zero.
    const source =
      previous ?? (yield* target.environment.files.read(target.absolute, { offset: 0, length: remaining + 1 }))
    const size =
      typeof source === "string" ? Buffer.byteLength(source) : Math.max(source.info.size, source.bytes.length)
    const omitted = (reason: string): FileDiff.Info => ({
      file: target.resource,
      status: "deleted",
      patch: `Delete ${target.resource} (${size} bytes; ${reason}, diff omitted)`,
      additions: 0,
      deletions: 0,
    })
    if (size > remaining) return omitted("preview limit exceeded")
    if (typeof source !== "string" && source.bytes.length < size) return omitted("incomplete read")
    if (typeof source === "string" ? source.includes("\0") : source.bytes.includes(0) || !isUtf8(source.bytes))
      return omitted("binary file")
    remaining -= size
    const text = typeof source === "string" ? Bom.split(source).text : Bom.decodeBytes(source.bytes).text
    return fileDiff(target.absolute, text, "", "deleted")
  })
}
