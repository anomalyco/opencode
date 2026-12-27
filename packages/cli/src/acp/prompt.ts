import type { ContentBlock } from "@agentclientprotocol/sdk"
import type { Command } from "@opencode/schema/command"
import type { Skill } from "@opencode/schema/skill"
import { SessionMessage } from "@opencode/schema/session-message"
import { Effect } from "effect"
import { access, constants } from "node:fs/promises"
import { fileURLToPath } from "node:url"
import { builtinCommands, type Catalog } from "./catalog"
import { linkReference, promptContentToParts, type PromptPart } from "./content"
import { ACPError } from "./error"
import type { ACPTranslate } from "./translate"

export type Prepared = {
  readonly start: ACPTranslate.TurnStart
  readonly text: string
  readonly files: Array<{ readonly uri: string; readonly name?: string }>
  readonly synthetic: ReadonlyArray<string>
  readonly slash?: { readonly name: string; readonly args: string }
  readonly command?: Command.Info
  /** A `/skill` prompt sends its text with the skill attached, as an `@skill` mention does elsewhere. */
  readonly skills: ReadonlyArray<{ readonly id: Skill.ID }>
}

export const prepare = Effect.fnUntraced(function* (catalog: Catalog, content: readonly ContentBlock[]) {
  if (content.some((block) => block.type === "image" && !block.data && !block.uri)) {
    return yield* new ACPError.InvalidRequestError({ message: "image content has no data or uri", field: "prompt" })
  }
  const parts = yield* Effect.forEach(promptContentToParts(content), referenceUnreadableFile, {
    concurrency: "unbounded",
  })
  const visible = parts.filter((part) => part.type !== "text" || (!part.synthetic && !part.ignored))
  const text = visible.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n")
  const slash = detectSlashCommand(text)
  const id = SessionMessage.ID.create()
  return {
    start:
      slash && builtinCommands.get(slash.name)?.start === "compaction"
        ? { type: "compaction", id }
        : { type: "input", id },
    text,
    files: visible.flatMap((part) => (part.type === "file" ? [{ uri: part.url, name: part.filename }] : [])),
    synthetic: parts.flatMap((part) => (part.type === "text" && part.synthetic ? [part.text] : [])),
    slash,
    command: slash ? catalog.commands.find((item) => item.name === slash.name) : undefined,
    skills: catalog.skills.flatMap((skill) => (skill.id === slash?.name ? [{ id: skill.id }] : [])),
  } satisfies Prepared
})

function referenceUnreadableFile(part: PromptPart) {
  if (part.type !== "file" || !part.url.startsWith("file://")) return Effect.succeed(part)
  return Effect.tryPromise(() => access(fileURLToPath(part.url), constants.R_OK)).pipe(
    Effect.as(part),
    Effect.orElseSucceed(() => linkReference(part.filename, part.url)),
  )
}

function detectSlashCommand(text: string) {
  const value = text.trim()
  if (!value.startsWith("/")) return undefined
  // Arguments keep their own newlines and spacing; only the separator after the name is dropped.
  const match = /^\/(\S+)(?:[^\S\n]*\n|\s+)?([\s\S]*)$/.exec(value)
  if (!match) return undefined
  return { name: match[1], args: match[2] }
}

export * as ACPPrompt from "./prompt"
