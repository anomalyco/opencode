import { describe, expect } from "bun:test"
import { Effect } from "effect"
import path from "node:path"
import { Agent } from "@opencode/core/agent"
import { Location } from "@opencode/core/location"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { Tool } from "@opencode/core/tool"
import { fromPromise } from "@opencode/plugin/promise/adapter"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { testEffect } from "../../../core/test/lib/effect"
import { PluginTestLayer } from "../../../core/test/plugin/fixture"
import Notebook from "../index"

const it = testEffect(PluginTestLayer)

const sessionID = Session.ID.make("ses_notebook_plugin_test")

/** A notebook with one markdown cell and one code cell carrying a stream output, so a rewrite would re-emit it. */
const notebook = {
  cells: [
    { cell_type: "markdown", metadata: {}, source: ["# Title\n", "\n", "Some prose.\n"] },
    {
      cell_type: "code",
      execution_count: 3,
      metadata: {},
      outputs: [{ output_type: "stream", name: "stdout", text: ["kept output\n"] }],
      source: ["print('hi')\n"],
    },
  ],
  metadata: { kernelspec: { name: "python3", display_name: "Python 3" } },
  nbformat: 4,
  nbformat_minor: 5,
}

/** Installs the plugin and returns a snapshot that can execute its tool, with the Location's directory. */
const setup = Effect.fnUntraced(function* () {
  const plugins = yield* Plugin.Service
  const tools = yield* Tool.Service
  const location = yield* Location.Service
  const host = yield* PluginHost.make(plugins, "test")
  yield* fromPromise(Notebook).effect({ ...host, options: {} })
  return { snapshot: yield* tools.snapshot(), root: location.directory }
})

const call = (snapshot: Tool.Snapshot, input: Record<string, unknown>) =>
  snapshot.execute({
    sessionID,
    agent: Agent.ID.make("build"),
    messageID: SessionMessage.ID.make("msg_notebook_plugin_test"),
    call: { type: "tool-call", id: "call_notebook", name: "notebook_edit", input },
  })

const read = (path: string) => Effect.promise(() => Bun.file(path).json())

const seed = (root: string, name = "analysis.ipynb") =>
  Effect.promise(() => Bun.write(path.join(root, name), JSON.stringify(notebook, null, 1)))

describe("Notebook plugin", () => {
  it.live("lists a notebook's cells without touching the file", () =>
    Effect.gen(function* () {
      const { snapshot, root } = yield* setup()
      yield* seed(root)
      const settled = yield* call(snapshot, { path: "analysis.ipynb" })
      expect(settled.output).toBe("0: markdown — # Title\n1: code — print('hi')")
      expect(yield* read(path.join(root, "analysis.ipynb"))).toEqual(notebook)
    }),
  )

  it.live("replaces one cell and leaves every other cell, its outputs and the metadata alone", () =>
    Effect.gen(function* () {
      const { snapshot, root } = yield* setup()
      yield* seed(root)
      const settled = yield* call(snapshot, { path: "analysis.ipynb", cellIndex: 1, source: "print('bye')\n" })
      expect(settled.output).toBe("Replaced cell 1 of analysis.ipynb (code).")

      const after = yield* read(path.join(root, "analysis.ipynb"))
      expect(after.cells[1].source).toEqual(["print('bye')\n"])
      // The replaced cell's results no longer describe its source, so they are dropped.
      expect(after.cells[1].outputs).toEqual([])
      expect(after.cells[1].execution_count).toBeNull()
      // Everything else survives byte for byte.
      expect(after.cells[0]).toEqual(notebook.cells[0])
      expect(after.metadata).toEqual(notebook.metadata)
      expect([after.nbformat, after.nbformat_minor]).toEqual([4, 5])
    }),
  )

  it.live("inserts a cell after an index and moves the later cells down with their outputs", () =>
    Effect.gen(function* () {
      const { snapshot, root } = yield* setup()
      yield* seed(root)
      yield* call(snapshot, {
        path: "analysis.ipynb",
        mode: "insert",
        cellIndex: 0,
        cellType: "markdown",
        source: "## Notes\n",
      })
      const after = yield* read(path.join(root, "analysis.ipynb"))
      expect(after.cells.map((cell: { cell_type: string }) => cell.cell_type)).toEqual(["markdown", "markdown", "code"])
      expect(after.cells[1].source).toEqual(["## Notes\n"])
      expect(after.cells[2].outputs).toEqual(notebook.cells[1].outputs)
    }),
  )

  it.live("deletes a cell", () =>
    Effect.gen(function* () {
      const { snapshot, root } = yield* setup()
      yield* seed(root)
      const settled = yield* call(snapshot, { path: "analysis.ipynb", mode: "delete", cellIndex: 0 })
      expect(settled.output).toBe("Deleted cell 0 of analysis.ipynb.")
      const after = yield* read(path.join(root, "analysis.ipynb"))
      expect(after.cells).toHaveLength(1)
      expect(after.cells[0].cell_type).toBe("code")
    }),
  )

  it.live("refuses an out-of-range index, a file that is not a notebook, and a path outside the workspace", () =>
    Effect.gen(function* () {
      const { snapshot, root } = yield* setup()
      yield* seed(root)
      yield* Effect.promise(() => Bun.write(path.join(root, "notes.json"), JSON.stringify({ hello: "world" })))

      const outOfRange = yield* call(snapshot, { path: "analysis.ipynb", cellIndex: 9, source: "x" }).pipe(Effect.exit)
      expect(outOfRange._tag).toBe("Failure")

      const notNotebook = yield* call(snapshot, { path: "notes.json" }).pipe(Effect.exit)
      expect(notNotebook._tag).toBe("Failure")

      const outside = yield* call(snapshot, { path: "../escape.ipynb" }).pipe(Effect.exit)
      expect(outside._tag).toBe("Failure")

      // None of the refused calls changed the notebook.
      expect(yield* read(path.join(root, "analysis.ipynb"))).toEqual(notebook)
    }),
  )
})
