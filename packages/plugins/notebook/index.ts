import { Plugin } from "@opencode/plugin"
import { readFile, writeFile } from "node:fs/promises"
import path from "node:path"

/**
 * Cell-level editing for Jupyter notebooks.
 *
 * A `.ipynb` is JSON whose `cells` array holds one object per cell, each with `cell_type`, `source` (a list of lines,
 * every line keeping its own newline) and, for code cells, `outputs` and `execution_count`. Handing that whole
 * document to the model to edit means it re-emits every base64 image in every `outputs` entry to change one line of
 * one cell, and a single mistyped character corrupts the file. This plugin edits one cell at a time and leaves every
 * other byte of the document alone.
 *
 * It is a plugin rather than a core tool on purpose: only projects that work with notebooks pay for it, and the JSON
 * handling never enters the core tool surface.
 */

type Cell = {
  cell_type: string
  source: string | string[]
  metadata?: Record<string, unknown>
  outputs?: unknown[]
  execution_count?: number | null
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

const lines = (source: string | string[]) => (Array.isArray(source) ? source : [source])
const joinSource = (source: string | string[]) => lines(source).join("")
/** Split text back into the line list a notebook stores, keeping each line's newline. */
const splitSource = (text: string) => text.match(/[^\n]*\n|[^\n]+/g) ?? []

/** One line per cell, so the model can pick an index without reading the whole document. */
const outline = (notebook: Notebook) =>
  notebook.cells
    .map((cell, index) => {
      const first =
        joinSource(cell.source)
          .split("\n")
          .find((line) => line.trim() !== "")
          ?.trim() ?? ""
      const preview = first.length > 80 ? `${first.slice(0, 79)}…` : first
      return `${index}: ${cell.cell_type}${preview === "" ? "" : ` — ${preview}`}`
    })
    .join("\n")

const Input = {
  type: "object",
  properties: {
    path: { type: "string", description: "Notebook file (.ipynb), relative to the workspace" },
    cellIndex: {
      type: "number",
      description:
        "Zero-based index of the cell to replace or delete. Omit to insert a new cell at the end, or to list the cells.",
    },
    cellType: {
      type: "string",
      enum: ["code", "markdown", "raw"],
      description: "Type of the cell being inserted or replaced. Defaults to the replaced cell's type, or `code`.",
    },
    source: {
      type: "string",
      description: "New cell source. Omit with `cellIndex` to delete that cell; omit without `cellIndex` to list.",
    },
    mode: {
      type: "string",
      enum: ["replace", "insert", "delete", "list"],
      description:
        "What to do. `replace` (the default with `cellIndex` and `source`), `insert` (a new cell after `cellIndex`, or at the end), `delete`, or `list` (report the cells and change nothing).",
    },
  },
  required: ["path"],
  additionalProperties: false,
} as const

type Input = {
  readonly path: string
  readonly cellIndex?: number
  readonly cellType?: "code" | "markdown" | "raw"
  readonly source?: string
  readonly mode?: "replace" | "insert" | "delete" | "list"
}

const modeOf = (input: Input) => {
  if (input.mode !== undefined) return input.mode
  if (input.source === undefined) return input.cellIndex === undefined ? ("list" as const) : ("delete" as const)
  return input.cellIndex === undefined ? ("insert" as const) : ("replace" as const)
}

/** A fresh cell with the fields nbformat 4 requires, and nothing only a run produces. */
const newCell = (cellType: "code" | "markdown" | "raw", source: string): Cell => ({
  cell_type: cellType,
  metadata: {},
  source: splitSource(source),
  ...(cellType === "code" ? { outputs: [], execution_count: null } : {}),
})

export default Plugin.define({
  id: "opencode.notebook",
  async setup(ctx) {
    const root = ctx.location.directory

    // A notebook's path is resolved against the Location, and anything outside it is refused rather than written.
    const resolve = (file: string) => {
      const target = path.resolve(root, file)
      const relative = path.relative(root, target)
      if (relative.startsWith("..") || path.isAbsolute(relative))
        throw new Error(`${file} is outside the workspace, so this plugin will not edit it.`)
      return target
    }

    await ctx.tool.transform((editor) =>
      editor.add({
        name: "notebook_edit",
        description:
          'Edit a Jupyter notebook (.ipynb) cell by cell, without rewriting the whole file. Omit every argument but `path` to list the cells as `index: type — first line`, then pass `cellIndex` with `source` to replace that cell, `mode: "insert"` to add one after it (or at the end), or `mode: "delete"` to remove it. Other cells, their outputs and the notebook\'s metadata are left exactly as they are, so images and results already in the file are never re-emitted. Use this instead of the edit or write tools on a .ipynb file.',
        input: Input,
        output: { type: "string" } as const,
        options: { codemode: true, permission: "edit" },
        execute: async (raw, context) => {
          // SAFETY: `Input` is the JSON Schema the tool registry validates the call against before `execute` runs.
          const input = raw as Input
          const target = resolve(input.path)
          const mode = modeOf(input)

          if (mode === "replace" && input.source === undefined) throw new Error('mode: "replace" needs `source`.')
          if (mode === "delete" && input.cellIndex === undefined) throw new Error('mode: "delete" needs `cellIndex`.')

          const text = await readFile(target, "utf8").catch(() => undefined)
          if (text === undefined) throw new Error(`File not found: ${input.path}`)

          let parsed: unknown
          try {
            parsed = JSON.parse(text)
          } catch {
            throw new Error(
              `${input.path} is not valid JSON, so it is not a notebook. Read it with the read tool first.`,
            )
          }
          if (!isNotebook(parsed))
            throw new Error(
              `${input.path} has no \`cells\` array, so it is not a Jupyter notebook. Use the edit or write tool on it instead.`,
            )

          if (mode === "list") {
            const listing = outline(parsed)
            return { output: listing, content: `Cells of ${input.path}:\n${listing}` }
          }

          const cells = [...parsed.cells]
          if ((mode === "replace" || mode === "delete") && input.cellIndex !== undefined) {
            const index = input.cellIndex
            if (!Number.isInteger(index) || index < 0 || index >= cells.length)
              throw new Error(
                `cellIndex ${index} is out of range: ${input.path} has ${cells.length} cell(s), so the last index is ${cells.length - 1}.`,
              )
          }

          const cellType =
            input.cellType ??
            (mode === "replace" && input.cellIndex !== undefined
              ? (cells[input.cellIndex]!.cell_type as "code" | "markdown" | "raw")
              : "code")

          let summary: string
          if (mode === "replace") {
            const index = input.cellIndex!
            const previous = cells[index]!
            // A replaced cell keeps its identity but drops results that no longer describe its source.
            cells[index] = {
              ...previous,
              cell_type: cellType,
              source: splitSource(input.source!),
              ...(cellType === "code" ? { outputs: [], execution_count: null } : {}),
            }
            summary = `Replaced cell ${index} of ${input.path} (${cellType}).`
          } else if (mode === "delete") {
            const index = input.cellIndex!
            cells.splice(index, 1)
            summary = `Deleted cell ${index} of ${input.path}.`
          } else {
            const at = input.cellIndex === undefined ? cells.length : input.cellIndex + 1
            if (!Number.isInteger(at) || at < 0 || at > cells.length)
              throw new Error(
                `cellIndex ${input.cellIndex} is out of range: ${input.path} has ${cells.length} cell(s).`,
              )
            cells.splice(at, 0, newCell(cellType, input.source ?? ""))
            summary = `Inserted a ${cellType} cell at index ${at} of ${input.path}.`
          }

          // Keep the document's own key order and indentation: only `cells` changes.
          const updated = JSON.stringify({ ...parsed, cells }, null, 1)
          await ctx.permission.assert({
            sessionID: context.sessionID,
            agent: context.agent,
            action: "edit",
            resources: [input.path],
            save: ["*"],
            metadata: { notebook: { cells: cells.length, mode } },
          })
          await writeFile(target, updated, "utf8")

          return {
            output: summary,
            content: `${summary}\nThe notebook now has ${cells.length} cell(s).`,
            metadata: { path: input.path, cells: cells.length },
          }
        },
      }),
    )
  },
})
