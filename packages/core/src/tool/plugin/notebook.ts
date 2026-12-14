/**
 * Model-facing leaf for editing a Jupyter notebook's cells without rewriting the whole `.ipynb` document.
 *
 * A notebook is JSON with an ordered `cells` array, and every cell carries `cell_type`, `source` (a list of lines,
 * each keeping its own newline) and, for code cells, `outputs` and `execution_count`. Handing the model the whole
 * document to edit means it re-emits every base64 image in `outputs` and every line of every cell it did not touch,
 * which is both expensive and a good way to corrupt the file. This leaf edits one cell at a time and leaves every
 * other byte of the document alone.
 *
 * Relative paths resolve within the active Location, and an absolute path outside it takes the same
 * `external_directory` approval the edit and write leaves take.
 */
export * as NotebookTool from "./notebook.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { Effect, Schema } from "effect"
import { FileMutation } from "../../file-mutation.js"
import { FileWrite } from "../../file-write.js"
import { fileDiff } from "./file-diff.js"

export const name = "notebook_edit"

/** A cell's source is a list of lines, each keeping its own trailing newline. */
const joinSource = (source: ReadonlyArray<string>) => source.join("")

/** Split text back into the line list a notebook stores, keeping each line's newline. */
const splitSource = (text: string) => text.match(/[^\n]*\n|[^\n]+/g) ?? []

type Cell = {
  cell_type: string
  source: string | string[]
  metadata?: Record<string, unknown>
  outputs?: unknown[]
  execution_count?: number | null
  id?: string
  [key: string]: unknown
}

type Notebook = {
  cells: Cell[]
  metadata?: Record<string, unknown>
  nbformat?: number
  nbformat_minor?: number
  [key: string]: unknown
}

const isNotebook = (value: unknown): value is Notebook =>
  typeof value === "object" &&
  value !== null &&
  Array.isArray((value as Notebook).cells) &&
  (value as Notebook).cells.every(
    (cell) => typeof cell === "object" && cell !== null && typeof (cell as Cell).cell_type === "string",
  )

/** One line per cell, so the model can pick an index without reading the whole document. */
const outline = (notebook: Notebook) =>
  notebook.cells
    .map((cell, index) => {
      const source = joinSource(Array.isArray(cell.source) ? cell.source : [cell.source])
      const first =
        source
          .split("\n")
          .find((line) => line.trim() !== "")
          ?.trim() ?? ""
      const preview = first.length > 80 ? `${first.slice(0, 79)}…` : first
      return `${index}: ${cell.cell_type}${preview === "" ? "" : ` — ${preview}`}`
    })
    .join("\n")

export const Input = Schema.Struct({
  path: Schema.String.annotate({ description: "Notebook file to edit (.ipynb)" }),
  cellIndex: Schema.optionalKey(Schema.Number).annotate({
    description:
      "Zero-based index of the cell to replace or delete. Omit to insert a new cell at the end, or to list the notebook's cells.",
  }),
  cellType: Schema.optionalKey(Schema.Literals(["code", "markdown", "raw"])).annotate({
    description: "Type of the cell being inserted or replaced. Defaults to the replaced cell's type, or `code`.",
  }),
  source: Schema.optionalKey(Schema.String).annotate({
    description:
      "New cell source. Omit with `cellIndex` to delete that cell; omit without `cellIndex` to list the cells instead.",
  }),
  mode: Schema.optionalKey(Schema.Literals(["replace", "insert", "delete", "list"])).annotate({
    description:
      "What to do. `replace` (the default with `cellIndex` and `source`), `insert` (a new cell after `cellIndex`, or at the end), `delete`, or `list` (report the cells and change nothing).",
  }),
})

export const Output = Schema.String
export type Output = typeof Output.Type

const resolveMode = (input: typeof Input.Type) => {
  if (input.mode !== undefined) return input.mode
  if (input.source === undefined) return input.cellIndex === undefined ? ("list" as const) : ("delete" as const)
  return input.cellIndex === undefined ? ("insert" as const) : ("replace" as const)
}

/** A fresh cell, with the fields nbformat 4 requires and nothing that only a run would produce. */
const newCell = (cellType: "code" | "markdown" | "raw", source: string): Cell => ({
  cell_type: cellType,
  metadata: {},
  source: splitSource(source),
  ...(cellType === "code" ? { outputs: [], execution_count: null } : {}),
})

export const Plugin = {
  id: "opencode.tool.notebook",
  effect: Effect.fn("NotebookTool.Plugin")(function* (ctx: Context) {
    const fileWrite = yield* FileWrite.Service

    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name,
          options: { codemode: true, permission: "edit" },
          description:
            'Edit a Jupyter notebook cell by cell, without rewriting the whole file. Omit every argument but `path` to list the cells as `index: type — first line`, then pass `cellIndex` with `source` to replace that cell, `mode: "insert"` to add one after it (or at the end), or `mode: "delete"` to remove it. Other cells, their outputs and the notebook\'s metadata are left exactly as they are, so images and results already in the file are never re-emitted. Use this instead of edit or write on a .ipynb file.',
          input: Input,
          output: Output,
          execute: (input, context) =>
            Effect.gen(function* () {
              const mode = resolveMode(input)
              if (mode === "replace" && input.source === undefined)
                return yield* new ToolFailure({ message: 'mode: "replace" needs `source`.' })
              if (mode === "delete" && input.cellIndex === undefined)
                return yield* new ToolFailure({ message: 'mode: "delete" needs `cellIndex`.' })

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
                    : Effect.fail(new ToolFailure({ message: `Unable to edit ${input.path}: ${error.message}` })),
                ),
              )

              const parsed = yield* Effect.try({
                try: () => JSON.parse(original.text) as unknown,
                catch: () =>
                  new ToolFailure({
                    message: `${input.path} is not valid JSON, so it is not a notebook. Read it with the read tool first.`,
                  }),
              })
              if (!isNotebook(parsed))
                return yield* new ToolFailure({
                  message: `${input.path} has no \`cells\` array, so it is not a Jupyter notebook. Use edit or write on it instead.`,
                })

              if (mode === "list")
                return {
                  output: outline(parsed),
                  content: `Cells of ${input.path}:\n${outline(parsed)}`,
                }

              const cells = [...parsed.cells]
              if (mode === "replace" || mode === "delete") {
                const index = input.cellIndex!
                if (!Number.isInteger(index) || index < 0 || index >= cells.length)
                  return yield* new ToolFailure({
                    message: `cellIndex ${index} is out of range: ${input.path} has ${cells.length} cell(s), so the last index is ${cells.length - 1}.`,
                  })
              }

              const cellType =
                input.cellType ?? (mode === "replace" ? (cells[input.cellIndex!]!.cell_type as "code") : "code")

              if (mode === "replace") {
                const previous = cells[input.cellIndex!]!
                // A replaced cell keeps its identity but drops results that no longer describe its source.
                cells[input.cellIndex!] = {
                  ...previous,
                  cell_type: cellType,
                  source: splitSource(input.source!),
                  ...(cellType === "code" ? { outputs: [], execution_count: null } : {}),
                }
              } else if (mode === "delete") {
                cells.splice(input.cellIndex!, 1)
              } else {
                const at = input.cellIndex === undefined ? cells.length : input.cellIndex + 1
                if (!Number.isInteger(at) || at < 0 || at > cells.length)
                  return yield* new ToolFailure({
                    message: `cellIndex ${input.cellIndex} is out of range: ${input.path} has ${cells.length} cell(s).`,
                  })
                cells.splice(at, 0, newCell(cellType, input.source ?? ""))
              }

              // Keep the document's own key order and formatting conventions: only `cells` changes.
              const updated = JSON.stringify({ ...parsed, cells }, null, 1)
              const preview = fileDiff(target.resource, original.text, updated)
              yield* fileWrite.authorize(target, context, preview ? { ...preview } : undefined)
              const result = yield* fileWrite.commit(target, updated)

              const summary =
                mode === "replace"
                  ? `Replaced cell ${input.cellIndex} of ${input.path} (${cellType}).`
                  : mode === "delete"
                    ? `Deleted cell ${input.cellIndex} of ${input.path}.`
                    : `Inserted a ${cellType} cell at index ${input.cellIndex === undefined ? cells.length - 1 : input.cellIndex + 1} of ${input.path}.`
              return {
                output: summary,
                content: `${summary}\nThe notebook now has ${cells.length} cell(s).`,
                metadata: { path: result.resource, cells: cells.length },
              }
            }).pipe(
              Effect.mapError((error) =>
                error instanceof ToolFailure
                  ? error
                  : new ToolFailure({ message: `Unable to edit ${input.path}: ${String(error)}`, error }),
              ),
            ),
        }),
      )
      .pipe(Effect.orDie)
  }),
}
