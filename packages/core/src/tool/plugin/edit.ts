/**
 * Model-facing exact-edit leaf. Relative paths resolve within the active
 * Location. Absolute paths inside that Location are accepted, while explicit
 * absolute external paths retain mutation capability through a separate
 * external_directory approval before edit approval.
 */
export * as EditTool from "./edit.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { Effect, Schema } from "effect"
import { Flag } from "../../flag.js"
import { toolFailure } from "../runtime.js"
import { FileAccess } from "../../file-access.js"
import { FileMutation } from "../../file-mutation.js"
import { FileWrite } from "../../file-write.js"
import { Permission } from "../../permission.js"
import { fileDiff } from "./file-diff.js"

export const name = "edit"

export const Input = Schema.Struct({
  path: Schema.String.annotate({
    description: "File to edit",
  }),
  oldString: Schema.String.annotate({ description: "Exact text to find and replace" }),
  newString: Schema.String.annotate({ description: "Text to replace oldString with (must differ from oldString)" }),
  replaceAll: Schema.optionalKey(Schema.Boolean).annotate({
    description:
      "Whether to replace every occurrence of oldString. When false, oldString must match exactly once. Defaults to false.",
  }),
})

export const Output = Schema.String
export type Output = typeof Output.Type

const crlf = "\r\n"

interface Match {
  readonly start: number
  readonly end: number
}

const normalizeForMatch = (value: string) =>
  value
    .replace(/[‘’‚‛]/g, "'")
    .replace(/[“”„‟]/g, '"')
    .replace(/[‐‑‒–—―−]/g, "-")
    .replace(/[\u00A0\u2002-\u200A\u202F\u205F\u3000]/g, " ")

const findOccurrences = (content: string, search: string) => {
  const result: Match[] = []
  let offset = 0
  while ((offset = content.indexOf(search, offset)) !== -1) {
    result.push({ start: offset, end: offset + search.length })
    offset += search.length
  }
  return result
}

const findLineOccurrences = (content: string, search: string) => {
  const trailingNewline = search.endsWith("\n")
  const expected = search.split("\n")
  if (trailingNewline) expected.pop()
  const lines = [...content.matchAll(/[^\n]*(?:\n|$)/g)].flatMap((match) => {
    if (match[0] === "") return []
    const newline = match[0].endsWith("\n")
    const text = newline ? match[0].slice(0, -1) : match[0]
    return [
      {
        start: match.index,
        end: match.index + match[0].length,
        text,
        contentEnd: match.index + text.length - (text.endsWith("\r") ? 1 : 0),
        newline,
      },
    ]
  })
  const candidates = lines.flatMap((line, index) => {
    const actual = lines.slice(index, index + expected.length)
    if (actual.length !== expected.length) return []
    if (
      !actual.every(
        (item, lineIndex) =>
          normalizeForMatch(item.text.trimEnd()) === normalizeForMatch(expected[lineIndex].trimEnd()),
      )
    )
      return []
    const last = actual.at(-1)!
    if (trailingNewline && !last.newline) return []
    return [{ start: line.start, end: trailingNewline ? last.end : last.contentEnd }]
  })
  return candidates.reduce<Match[]>((result, candidate) => {
    if (result.some((match) => match.end > candidate.start && match.start < candidate.end)) return result
    result.push(candidate)
    return result
  }, [])
}

const hasBareLf = (text: string) => {
  for (let index = text.indexOf("\n"); index !== -1; index = text.indexOf("\n", index + 1)) {
    if (index === 0 || text.charCodeAt(index - 1) !== 13) return true
  }
  return false
}

/** The dominant line ending in text, or fallback when there is none. */
const lineEnding = (text: string, fallback: string) => {
  if (!text.includes(crlf)) return text.includes("\n") ? "\n" : fallback
  const crlfCount = text.split(crlf).length - 1
  const lfCount = text.split("\n").length - 1 - crlfCount
  if (crlfCount === lfCount) return fallback
  return crlfCount > lfCount ? crlf : "\n"
}

/**
 * Joins the replacement's lines with line endings taken from the matched source region. A replacement line that
 * keeps a region line (longest common subsequence, compared like the trailing-whitespace tier) reuses that line's
 * ending; a line that changes in place reuses the ending of the line it replaces; only lines beyond those take
 * `fallback`. Unchanged context inside a match therefore keeps its bytes even in a mixed-ending file.
 */
const withRegionEndings = (region: string, replacement: string, fallback: string) => {
  if (!replacement.includes("\n")) return replacement
  if (!region.includes("\n")) return fallback === "\n" ? replacement : replacement.replaceAll("\n", fallback)
  if (fallback === "\n" && !region.includes(crlf)) return replacement
  if (fallback === crlf && !hasBareLf(region)) return replacement.replaceAll("\n", crlf)
  const before = region.split(/\r?\n/)
  const endings = [...region.matchAll(/\r?\n/g)].map((match) => match[0])
  const after = replacement.split("\n")
  const key = (line: string) => normalizeForMatch(line.trimEnd())
  const source = alignLines(before.map(key), after.map(key))
  return after
    .map((line, index) => {
      if (index === after.length - 1) return line
      const sourceIndex = source[index]
      return line + (sourceIndex === undefined ? fallback : (endings[sourceIndex] ?? fallback))
    })
    .join("")
}

/**
 * For each line of `after`, the index of the `before` line it keeps (longest common subsequence) or, between kept
 * lines, the line it takes the place of; undefined for lines with no counterpart.
 */
const alignLines = (before: string[], after: string[]) => {
  const width = after.length + 1
  const table = new Uint32Array((before.length + 1) * width)
  for (let i = before.length - 1; i >= 0; i--)
    for (let j = after.length - 1; j >= 0; j--)
      table[i * width + j] =
        before[i] === after[j]
          ? table[(i + 1) * width + j + 1] + 1
          : Math.max(table[(i + 1) * width + j], table[i * width + j + 1])
  const result: (number | undefined)[] = []
  const gap = { before: [] as number[], after: [] as number[] }
  const flush = () => {
    gap.after.forEach((j, k) => (result[j] = gap.before[k]))
    gap.before = []
    gap.after = []
  }
  let i = 0
  let j = 0
  while (i < before.length && j < after.length) {
    if (before[i] === after[j]) {
      flush()
      result[j++] = i++
      continue
    }
    if (table[(i + 1) * width + j] >= table[i * width + j + 1]) gap.before.push(i++)
    else gap.after.push(j++)
  }
  while (i < before.length) gap.before.push(i++)
  while (j < after.length) gap.after.push(j++)
  flush()
  return result
}

/**
 * Matches against the LF view Read shows the model, then maps offsets back to the source, so CRLF and mixed line
 * endings neither block matches nor leak into untouched regions.
 */
const matchView = (source: string, oldString: string, newString: string) => {
  const hasCr = source.includes("\r")
  const view = hasCr ? source.replaceAll(crlf, "\n") : source
  const search = oldString.replaceAll(crlf, "\n")
  const replacement = newString.replaceAll(crlf, "\n")
  const exact = findOccurrences(view, search)
  // These one-to-one mappings preserve offsets into the LF view.
  const unicode = exact.length > 0 ? [] : findOccurrences(normalizeForMatch(view), normalizeForMatch(search))
  const trailing = exact.length > 0 || unicode.length > 0 ? [] : findLineOccurrences(view, search)
  const found = exact.length > 0 ? exact : unicode.length > 0 ? unicode : trailing
  if (!hasCr) {
    return {
      matches: found,
      replace: () => replacement,
    }
  }
  const removed = [...source.matchAll(/\r\n/g)].map((match, index) => match.index - index)
  const fileEnding = lineEnding(source, "\n")
  return {
    matches: found.map((match) => ({
      start: match.start + countBefore(removed, match.start),
      end: match.end + countBefore(removed, match.end),
    })),
    replace: (match: Match) => {
      const region = source.slice(match.start, match.end)
      return withRegionEndings(region, replacement, lineEnding(region, fileEnding))
    },
  }
}

const hintLines = 12
const hintLineLength = 200

/** A line's content with every whitespace difference ignored, used to find where oldString aligns. */
const key = (line: string) => normalizeForMatch(line).replace(/\s+/g, " ").trim()

/**
 * A short hint for an oldString miss, so the next attempt can succeed without rereading the file: newString is
 * already there (often an edit that already applied), or the lines closest to oldString, numbered like Read output.
 * Lines vote for where oldString starts when they match ignoring all whitespace; at least half must agree. Only the
 * span from the first to the last line that matched is shown, so padding oldString cannot reveal the lines after it.
 */
const missHint = (source: string, oldString: string, newString: string) => {
  const view = source.replaceAll(crlf, "\n")
  const replacement = newString.replaceAll(crlf, "\n")
  if (replacement.trim().length >= 20 && normalizeForMatch(view).includes(normalizeForMatch(replacement)))
    return "newString is already in the file, so this edit may already be applied."
  const distinct = (line: string) => /[\p{L}\p{N}]/u.test(line)
  const lines = view.split("\n")
  const search = oldString.replaceAll(crlf, "\n").split("\n")
  const positions = new Map<string, number[]>()
  lines.forEach((line, index) => {
    const value = key(line)
    if (!distinct(value)) return
    const found = positions.get(value)
    if (found) found.push(index)
    else positions.set(value, [index])
  })
  const votes = new Map<number, number>()
  const wanted = search.filter((line, offset) => {
    const value = key(line)
    if (!distinct(value)) return false
    for (const index of positions.get(value) ?? []) votes.set(index - offset, (votes.get(index - offset) ?? 0) + 1)
    return true
  }).length
  const [start, count] = [...votes].reduce((best, vote) => (vote[1] > best[1] ? vote : best), [0, 0])
  if (count === 0 || count * 2 < wanted) return
  const matched = search.flatMap((line, offset) => {
    const value = key(line)
    const index = start + offset
    return value !== "" && index >= 0 && index < lines.length && key(lines[index]) === value ? [index] : []
  })
  const from = matched[0]
  const to = Math.min(matched.at(-1)! + 1, from + hintLines)
  const whitespace = whitespaceHint(search, lines, start, from, to)
  return [
    ...(whitespace ? [whitespace, ""] : []),
    "The closest lines in the file:",
    ...lines
      .slice(from, to)
      .map(
        (line, index) =>
          `${from + index + 1}: ${line.length > hintLineLength ? `${line.slice(0, hintLineLength)}…` : line}`,
      ),
  ].join("\n")
}

/**
 * When oldString differs from the aligned file lines only in whitespace, the echoed lines look exactly like what the
 * model submitted, so name the difference: a leading-space offset shared by every line, or the first line and column
 * that differs. Only lines inside the echoed span are named, so the hint still reveals nothing beyond it.
 */
const whitespaceHint = (search: string[], lines: string[], start: number, from: number, to: number) => {
  if (!search.every((line, offset) => start + offset >= 0 && start + offset < lines.length && key(line) === key(lines[start + offset])))
    return undefined
  const aligned = search.map((line, offset) => ({
    index: start + offset,
    number: start + offset + 1,
    submitted: normalizeForMatch(line),
    file: normalizeForMatch(lines[start + offset]),
  }))
  const nonEmpty = aligned.filter((pair) => pair.submitted.trim() !== "")
  const indents = nonEmpty.flatMap((pair) => {
    const submittedIndent = /^[ \t]*/.exec(pair.submitted)![0]
    const fileIndent = /^[ \t]*/.exec(pair.file)![0]
    if (pair.submitted.trim() !== pair.file.trim()) return []
    if (!/^ *$/.test(submittedIndent) || !/^ *$/.test(fileIndent)) return []
    return [{ ...pair, submittedIndent, fileIndent, delta: submittedIndent.length - fileIndent.length }]
  })
  const uniform =
    indents.length > 0 && indents.length === nonEmpty.length && indents.every((entry) => entry.delta === indents[0].delta)
      ? indents[0].delta
      : undefined
  if (uniform) {
    const first = indents[0]
    const count = Math.abs(uniform)
    const spaces = `leading space${count === 1 ? "" : "s"}`
    return `Leading indentation differs on every line: oldString has ${count} ${uniform > 0 ? "extra" : "fewer"} ${spaces} per line (first difference at line ${first.number}, col ${firstDifference(first.submitted, first.file) + 1}: oldString starts with ${describeIndent(first.submittedIndent)}, file starts with ${describeIndent(first.fileIndent)}).`
  }
  const shown = aligned.filter((pair) => pair.index >= from && pair.index < to)
  // Trailing whitespace alone would have matched, so the first line that differs beyond it names the real offset.
  const tolerant = shown.find((entry) => entry.submitted.trimEnd() !== entry.file.trimEnd())
  const pair = tolerant ?? shown.find((entry) => entry.submitted !== entry.file)
  if (!pair) return undefined
  const submitted = tolerant ? pair.submitted.trimEnd() : pair.submitted
  const file = tolerant ? pair.file.trimEnd() : pair.file
  const column = firstDifference(submitted, file) + 1
  if (pair.submitted.trim() === pair.file.trim())
    return `Indentation mismatch at line ${pair.number}, col ${column}: oldString starts with ${describeIndent(/^[ \t]*/.exec(submitted)![0])}, file starts with ${describeIndent(/^[ \t]*/.exec(file)![0])}.`
  return `Whitespace mismatch at line ${pair.number}, col ${column}: oldString has ${characterAt(submitted, column - 1)}, file has ${characterAt(file, column - 1)}.`
}

/** The 0-based index of the first character two lines disagree on, or the shorter length when one is a prefix. */
const firstDifference = (submitted: string, file: string) => {
  let index = 0
  while (index < submitted.length && index < file.length && submitted[index] === file[index]) index++
  return index
}

const describeIndent = (indent: string) => {
  if (indent === "") return "no indentation"
  if (/^ +$/.test(indent)) return `${indent.length} space${indent.length === 1 ? "" : "s"}`
  if (/^\t+$/.test(indent)) return `${indent.length} tab${indent.length === 1 ? "" : "s"}`
  return JSON.stringify(indent)
}

const characterAt = (text: string, index: number) => (index < text.length ? JSON.stringify(text[index]) : "end of line")

/** Number of sorted positions strictly before offset. */
const countBefore = (positions: number[], offset: number) => {
  let low = 0
  let high = positions.length
  while (low < high) {
    const middle = (low + high) >> 1
    if (positions[middle] < offset) low = middle + 1
    else high = middle
  }
  return low
}

/** Deferred edit behavior and UX integrations remain visible at the model-facing seam. */
// TODO: Publish watcher/file-edit events after watcher integration exists.
// TODO: Add snapshots / undo after design exists.
// TODO: Add LSP notification and diagnostics after LSP runtime exists.

export const Plugin = {
  id: "opencode.tool.edit",
  effect: Effect.fn("EditTool.Plugin")(function* (ctx: Context) {
    const fileMutation = yield* FileMutation.Service
    const fileWrite = yield* FileWrite.Service
    const permission = yield* Permission.Service
    const flags = yield* Flag.Service

    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name,
          options: flags.current().full_codemode.enabled
            ? {
                codemode: {
                  pinned: true,
                  description:
                    "Edit a file by replacing `oldString` with `newString` (must differ). Preserve exact indentation without line-number prefixes. Use `\\n` for line breaks; existing LF/CRLF endings are preserved unless `oldString` and `newString` differ only in `\\r`. `oldString` must match once unless `replaceAll` is true; add context to disambiguate.",
                },
                permission: "edit",
              }
            : { codemode: false, permission: "edit" },
          description:
            "Edit the contents of a file by finding and replacing exact text. When editing text from Read output, preserve the exact indentation (tabs or spaces) and omit the line-number prefix, such as `1: `. Never include the prefix in oldString or newString. Write line breaks as \\n; the file's existing CRLF or LF line endings are matched and preserved. To change line endings themselves, make oldString and newString differ only in \\r; that edit applies to the exact bytes. If there is no exact match, the edit retries while ignoring typographic quote, dash, and space variants, then trailing whitespace on each line. The edit fails if oldString is not found. By default, oldString must identify a UNIQUE location. Multiple matches FAIL unless replaceAll is true. Add more surrounding context to disambiguate, or set replaceAll to true to replace every occurrence. Use replaceAll when the change should apply to every occurrence, such as renaming a variable.",
          input: Input,
          output: Output,
          execute: (input, context) => {
            return Effect.gen(function* () {
              if (input.oldString === input.newString) {
                return yield* new ToolFailure({
                  message: "No changes to apply: oldString and newString are identical.",
                })
              }
              if (input.oldString === "") {
                return yield* new ToolFailure({
                  message: "oldString must not be empty. Use write to create or overwrite a file.",
                })
              }

              const target = yield* fileWrite.target(input.path, context)

              const original = yield* FileMutation.readEditableText(target.environment.files, target.absolute).pipe(
                Effect.catchTag("Environment.NotFound", () =>
                  Effect.fail(new ToolFailure({ message: `File not found: ${input.path}` })),
                ),
                Effect.catchTag("FileMutation.InvalidUtf8Error", (error) =>
                  Effect.fail(new ToolFailure({ message: `Unable to edit ${input.path}: ${error.message}` })),
                ),
                Effect.catchTag("Environment.WrongKind", (error) =>
                  error.actual === "directory"
                    ? Effect.fail(new ToolFailure({ message: `Path is a directory, not a file: ${input.path}` }))
                    : Effect.fail(new ToolFailure({ message: `Unable to edit ${input.path}`, error })),
                ),
              )
              const source = original.text
              // Strings that differ only in \r ask to change line endings themselves, so they apply to the exact
              // bytes. Every other edit matches the LF view Read shows the model and keeps the file's endings.
              const endingsOnly = input.oldString.replaceAll("\r", "") === input.newString.replaceAll("\r", "")
              const { matches, replace } = endingsOnly
                ? { matches: findOccurrences(source, input.oldString), replace: () => input.newString }
                : matchView(source, input.oldString, input.newString)
              const replacements = matches.length
              const selected = input.replaceAll === true ? matches : matches.slice(0, 1)
              const replaced = [
                ...selected.flatMap((match, index) => [
                  source.slice(selected[index - 1]?.end ?? 0, match.start),
                  replace(match),
                ]),
                source.slice(selected.at(-1)?.end ?? 0),
              ].join("")
              const preview =
                replacements > 0 && (replacements === 1 || input.replaceAll === true)
                  ? fileDiff(target.resource, source, replaced)
                  : undefined
              yield* fileWrite.authorize(target, context, preview)
              if (replacements === 0) {
                // The hint shows file contents, so only when reading this file is already allowed.
                const readable = yield* permission.allows(
                  {
                    action: "read",
                    resources: [target.resource],
                    save: ["*"],
                    ...Permission.invocation(context),
                  },
                  { aliases: FileAccess.aliases([target]) },
                )
                const hint = readable ? missHint(source, input.oldString, input.newString) : undefined
                return yield* new ToolFailure({
                  message: `Could not find oldString in ${input.path}. It must match exactly, including whitespace and indentation.${hint ? `\n\n${hint}` : ""}`,
                })
              }
              if (replacements > 1 && input.replaceAll !== true) {
                return yield* new ToolFailure({
                  message: `Found ${replacements} matches for oldString, but expected exactly one. Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence.`,
                })
              }
              if (replaced === source) {
                return yield* new ToolFailure({
                  message: endingsOnly
                    ? `No changes to apply: ${input.path} already has those line endings.`
                    : `No changes to apply: the edit leaves ${input.path} unchanged. Line endings follow the file; to change them, write \\r explicitly in oldString or newString.`,
                })
              }
              const result = yield* fileWrite.commit(target, replaced)
              const formatted =
                result.formatted ?? (yield* FileMutation.readText(target.environment.files, target.absolute)).text
              const diff =
                preview && result.resource === target.resource && formatted === replaced
                  ? preview
                  : fileDiff(result.resource, source, formatted)
              return {
                output: `Edited ${result.resource} (${replacements} replacement${replacements === 1 ? "" : "s"})`,
                metadata: { files: [diff] },
              }
            }).pipe(fileMutation.withLock([input.path]), Effect.mapError(toolFailure(`Unable to edit ${input.path}`)))
          },
        }),
      )
      .pipe(Effect.orDie)
  }),
}
