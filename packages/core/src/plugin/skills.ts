export * as SkillsPlugin from "./skills.js"

import { isContextOverflow } from "@opencode/ai/effect"
import { Global } from "@opencode/util/global"
import { define } from "@opencode/plugin/effect/plugin"
import { Session } from "@opencode/schema/session"
import { Effect, Schema } from "effect"
import path from "node:path"
import { renameSync, rmSync } from "node:fs"
import CURATE from "./skills/curate.txt"
import LEARN from "./skills/learn.txt"

function render(template: string, values: Record<string, string>) {
  return template.replace(/\$\{(\w+)\}/g, (match, key: string) => values[key] ?? match)
}

export const MAX_TRANSCRIPT = 12_000
export const MAX_SKILL_LINES = 120
const SLUG = /^[a-z0-9]+(?:-[a-z0-9]+)*$/

/** One generated skill, split into the frontmatter a loader reads and its body. */
export interface Draft {
  readonly name: string
  readonly description: string
  readonly supersedes?: string
  readonly body: string
}

/** A skill on disk, as the curator reports it. */
export interface Listed {
  readonly id: string
  readonly description: string
  readonly path: string
  readonly lines: number
}

const DraftLine = /^(name|description|supersedes):\s*(.+)$/

/**
 * Parse a model's answer into a draft. A skill that cannot be parsed is not
 * written: a half-frontmatter file would load as nothing and look like the
 * feature silently failed.
 */
export function parseDraft(answer: string): Draft | undefined {
  const text = answer
    .trim()
    .replace(/^```(?:markdown|md)?\n/, "")
    .replace(/\n```$/, "")
  const first = text.indexOf("---")
  if (first === -1) return undefined
  const after = text.indexOf("\n", first)
  const end = after === -1 ? -1 : text.indexOf("\n---", after)
  if (after === -1 || end === -1) return undefined
  const header = text.slice(after + 1, end).split("\n")
  const fields = new Map<string, string>()
  for (const line of header) {
    const match = line.trim().match(DraftLine)
    if (match) fields.set(match[1]!, match[2]!.trim())
  }
  const name = fields.get("name")
  const description = fields.get("description")
  if (!name || !SLUG.test(name) || !description) return undefined
  const bodyAt = text.indexOf("\n", end + 1)
  const body = bodyAt === -1 ? "" : text.slice(bodyAt + 1).trim()
  if (body === "") return undefined
  const supersedes = fields.get("supersedes")
  return {
    name,
    description,
    ...(supersedes && SLUG.test(supersedes) ? { supersedes } : {}),
    body,
  }
}

/** The id a skill is filed under: its name, which the loader expects to be a safe segment. */
export function draftID(draft: Draft): string {
  return draft.name
}

/** Write one draft under `directory`, as `directory/<id>/SKILL.md`. Refuses to overwrite.
 *
 *  `supersedes` names the skill this draft replaces. It is only ever a slug the
 *  parser checked, and both paths stay inside `directory`: the draft cannot
 *  name a path elsewhere. A draft that supersedes its own id replaces the file
 *  through a temporary one, so a failed write never loses the old skill; a
 *  draft that supersedes another id removes the old directory only after the
 *  new file is written.
 */
export async function writeSkill(directory: string, draft: Draft): Promise<string> {
  const id = draftID(draft)
  const target = path.join(directory, id)
  const file = path.join(target, "SKILL.md")
  const exists = await Bun.file(file).exists()
  const old = draft.supersedes
  const text = `---\nname: ${draft.name}\ndescription: ${draft.description}\n---\n\n${draft.body}\n`
  if (old === id) {
    if (!exists) throw new Error(`supersedes ${old}, but there is no skill at ${file}`)
    const temporary = `${file}.tmp`
    await Bun.write(temporary, text)
    renameSync(temporary, file)
    return file
  }
  if (exists) throw new Error(`${draft.name} already exists at ${file}`)
  await Bun.write(file, text)
  if (old !== undefined) {
    const replaced = path.join(directory, old, "SKILL.md")
    if (!(await Bun.file(replaced).exists()))
      throw new Error(`supersedes ${old}, but there is no skill at ${path.join(directory, old)}`)
    rmSync(path.join(directory, old), { recursive: true, force: true })
  }
  return file
}

/** What to tell the member when a learn run ends, so a silent write cannot hide. */
export function learnedNotice(draft: Draft, file: string, install: string): string {
  const lines = draft.body.split("\n").length
  return `Learned ${draft.name} (${lines} lines). Review it at ${file}; it loads once you move it to ${install}.`
}

export const Plugin = define({
  id: "opencode.skills",
  effect: Effect.fn(function* (ctx) {
    const skillsDir = () => path.join(Global.Path.config, "skills")
    const pendingDir = () => path.join(Global.Path.state, "learned-skills")

    // The transcript is the evidence. Only text parts of user and assistant
    // messages are read; tool output is kept short because it is usually the
    // command the skill describes.
    const transcript = Effect.fn("SkillsPlugin.transcript")(function* (sessionID: Session.ID, limit = 40) {
      const messages = yield* ctx.session.context({ sessionID })
      const lines: string[] = []
      for (const message of messages.slice(-limit)) {
        if (message.type === "synthetic") {
          if (message.text.trim() !== "") lines.push(`notice: ${message.text.trim().slice(0, 800)}`)
          continue
        }
        if (message.type === "user") {
          if (message.text.trim() !== "") lines.push(`user: ${message.text.trim().slice(0, 800)}`)
          continue
        }
        if (message.type !== "assistant") continue
        for (const part of message.content) {
          if (part.type === "text" && part.text.trim() !== "")
            lines.push(`assistant: ${part.text.trim().slice(0, 800)}`)
          if (part.type === "tool")
            lines.push(`assistant: [tool ${part.name}] ${JSON.stringify(part.state).slice(0, 400)}`)
        }
      }
      return lines.join("\n").slice(-MAX_TRANSCRIPT)
    })

    yield* ctx.command.transform((editor) => {
      editor.add({
        name: "learn",
        description: "write a skill from this session",
        execute: (input) =>
          Effect.gen(function* () {
            const hint = input.prompt.text.trim()
            const existing = (yield* ctx.skill.list()).data
            const generated = yield* ctx.session.generate({
              sessionID: input.sessionID,
              prompt:
                render(LEARN, {
                  transcript: yield* transcript(input.sessionID),
                  existing:
                    existing.length === 0
                      ? "None yet."
                      : existing.map((skill) => `- ${skill.id}: ${skill.description ?? "(no description)"}`).join("\n"),
                }) + (hint === "" ? "" : `\n\nCapture this in particular: ${hint}`),
            }).pipe(
              // The excerpt is sent on top of the whole history, so a long
              // conversation overflows before the model answers. Say that in
              // member words instead of failing in compaction.
              Effect.catchIf(isContextOverflow, () =>
                Effect.fail(new Error("This conversation is too long for /learn. Run it in a fresh session.")),
              ),
            )
            const draft = parseDraft(generated.text)
            if (!draft)
              return yield* Effect.fail(new Error("The model did not return one SKILL.md; nothing was written."))
            // A draft is text a model wrote from a transcript that may carry
            // poisoned tool or web output. It lands beside the library, not in
            // it: a skill's description goes into every session's instructions,
            // so the member accepts it by moving the folder.
            const pending = pendingDir()
            const file = yield* Effect.promise(async () => {
              try {
                return await writeSkill(pending, draft)
              } catch (error) {
                throw new Error(
                  `${error instanceof Error ? error.message : String(error)}. Edit it, or give the draft a supersedes id.`,
                )
              }
            })
            yield* ctx.session.synthetic({
              sessionID: input.sessionID,
              text: learnedNotice(draft, file, path.join(skillsDir(), draftID(draft))),
              metadata: { source: "skills", skillID: draft.name },
            })
          }),
      })

      editor.add({
        name: "curate",
        description: "find duplicate, stale and bloated skills",
        execute: (input) =>
          Effect.gen(function* () {
            const listed = (yield* ctx.skill.list()).data
            const skills: Listed[] = listed.map((skill) => ({
              id: skill.id,
              description: skill.description ?? "",
              path: skill.path,
              lines: skill.content.split("\n").length,
            }))
            if (skills.length === 0) return yield* Effect.fail(new Error("No skills to curate."))
            const generated = yield* ctx.session.generate({
              sessionID: input.sessionID,
              prompt: render(CURATE, {
                maxLines: String(MAX_SKILL_LINES),
                library: skills
                  .map((skill) => `${skill.id} | ${skill.description} | ${skill.path} | ${skill.lines} lines`)
                  .join("\n"),
              }),
            })
            const report = parseCurate(generated.text)
            if (!report)
              return yield* Effect.fail(new Error("The model did not return one curate report; nothing was written."))
            yield* ctx.session.synthetic({
              sessionID: input.sessionID,
              text: curateNotice(report),
              metadata: { source: "skills" },
            })
          }),
      })
    })
  }),
})

// Keys clients read after a curate run, kept typed so a later UI can render them.
export const CurateReport = Schema.Struct({
  duplicates: Schema.Array(
    Schema.Struct({ ids: Schema.Array(Schema.String), keep: Schema.String, why: Schema.String }),
  ),
  stale: Schema.Array(Schema.Struct({ id: Schema.String, why: Schema.String })),
  bloated: Schema.Array(Schema.Struct({ id: Schema.String, lines: Schema.Number, why: Schema.String })),
})
export type CurateReport = typeof CurateReport.Type

/** Read the one JSON line a curate run must answer with. Undefined means the
 *  model answered something else, and the run changes nothing. */
export function parseCurate(answer: string): CurateReport | undefined {
  const text = answer.trim().replace(/^```(?:json)?\n/, "").replace(/\n```$/, "")
  const first = text.indexOf("{")
  const last = text.lastIndexOf("}")
  if (first === -1 || last <= first) return undefined
  try {
    return Schema.decodeUnknownSync(CurateReport)(JSON.parse(text.slice(first, last + 1)))
  } catch {
    return undefined
  }
}

/** A report as the lines a member reads in the conversation. */
export function curateNotice(report: CurateReport): string {
  const lines = [
    `Curate report: ${report.duplicates.length} duplicate sets, ${report.stale.length} stale, ${report.bloated.length} bloated`,
  ]
  for (const item of report.duplicates) lines.push(`- merge ${item.ids.join(", ")} into ${item.keep}: ${item.why}`)
  for (const item of report.stale) lines.push(`- stale ${item.id}: ${item.why}`)
  for (const item of report.bloated) lines.push(`- bloated ${item.id} (${item.lines} lines): ${item.why}`)
  return lines.join("\n")
}
