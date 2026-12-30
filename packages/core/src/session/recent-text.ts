export * as SessionRecentText from "./recent-text.js"

import type { FileAttachment } from "@opencode/schema/prompt"
import { fileURLToPath } from "url"
import type { SessionMessage } from "./message.js"
import type { SessionStored } from "./stored.js"

const TOOL_OUTPUT_MAX_CHARS = 1_250

/**
 * The text of the messages a summary compaction kept verbatim. History rebuilds it from `metadata.keepID`;
 * compactions written before that reference carry the text they stored.
 */
export const kept = (message: SessionMessage.CompactionCompleted) =>
  typeof message.metadata?.recent === "string" ? message.metadata.recent : ""

/** Where a stored attachment's read-only file is, by its `media:` ref; undefined when there is none to name. */
export type StoredPath = (ref: SessionStored.Ref) => string | undefined

/** The original path of an attachment that came from a file on disk; undefined for any other source. */
export const attachmentLocation = (file: Pick<FileAttachment, "source">) => {
  if (file.source.type !== "uri") return undefined
  const url = URL.parse(file.source.uri)
  if (url?.protocol !== "file:") return undefined
  try {
    return fileURLToPath(url)
  } catch {
    return undefined
  }
}

/**
 * One message as the recent, verbatim part of a summary shows it. Empty for messages that part leaves out.
 * With `storedPath`, a user attachment stored as a blob from inline data names its read-only file, since the text
 * drops its bytes. An attachment that came from a file on disk names its original path instead, as live messages do.
 */
export const messageToText = (message: SessionMessage.Info | SessionStored.User, storedPath?: StoredPath): string => {
  switch (message.type) {
    // Earlier summaries and instruction updates are handled outside the recent part.
    case "compaction":
    case "system":
      return ""

    case "user": {
      const skills =
        message.skills?.flatMap((skill) =>
          skill.text === undefined ? [] : [`[Skill activated: ${skill.name}]\n${skill.text}`],
        ) ?? []
      const files =
        message.files?.map((file) => {
          const location = attachmentLocation(file)
          if (location !== undefined)
            return `[Attached ${file.mime}: ${file.name === undefined ? "" : `${file.name}, from `}"${location}"]`
          const name = file.name ?? (file.source.type === "uri" ? file.source.uri : "inline attachment")
          const saved = storedPath && "uri" in file && file.source.type === "inline" ? storedPath(file.uri) : undefined
          if (saved === undefined) return `[Attached ${file.mime}: ${name}]`
          return `[Attached ${file.mime}: ${name}, saved read-only at "${saved}"]`
        }) ?? []
      return [...skills, `[User]: ${message.text}`, ...files].join("\n")
    }

    case "location-switched":
      return `[User]: The working directory has been changed to ${message.location.directory}.`

    case "assistant":
      return message.content
        .flatMap((part) => {
          if (part.type === "text") return [`[Assistant]: ${part.text}`]
          // Providers return summaries of the real reasoning, and written out as text it can read like an attempt to
          // extract the model's thinking.
          if (part.type === "reasoning") return []

          const input = typeof part.state.input === "string" ? part.state.input : JSON.stringify(part.state.input)
          const call = `[Assistant tool call]: ${part.name}(${input})`
          if (part.state.status === "completed") {
            return [call, `[Tool result]: ${truncateToolOutput(serializeToolContent(part.state.content))}`]
          }
          if (part.state.status === "error") return [call, `[Tool error]: ${part.state.error.message}`]
          return [call]
        })
        .join("\n")

    case "synthetic":
      return `[Synthetic context]: ${message.text}`

    case "skill":
      return `[Skill activated: ${message.name}]\n${message.text}`

    case "shell":
      if (message.metadata?.background === true) return ""
      return `[Shell]: ${message.command}\n${truncateToolOutput(message.output?.output ?? "")}`

    default:
      return ""
  }
}

export const truncateToolOutput = (value: string) => {
  if (value.length <= TOOL_OUTPUT_MAX_CHARS) return value

  // Count code points so a surrogate pair is never split.
  let end = 0
  let kept = 0
  for (const char of value) {
    if (kept === TOOL_OUTPUT_MAX_CHARS) break
    end += char.length
    kept++
  }
  if (end === value.length) return value
  return `${value.slice(0, end)}\n[truncated]`
}

export const serializeToolContent = (content: ReadonlyArray<SessionMessage.ToolStateCompleted["content"][number]>) =>
  content
    .map((item) => {
      if (item.type === "text") return item.text
      return `[Attached ${item.mime}${item.name === undefined ? "" : `: ${item.name}`}]`
    })
    .join("\n")
