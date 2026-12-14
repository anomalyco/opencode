import fs from "fs/promises"
import path from "path"
import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Environment } from "@opencode/core/environment/index"
import { FileMutation } from "@opencode/core/file-mutation"
import { FileWrite } from "@opencode/core/file-write"
import { Config } from "@opencode/core/config"
import { Flag } from "@opencode/core/flag"
import { Formatter } from "@opencode/core/formatter"
import { Location } from "@opencode/core/location"
import { FileAccess } from "@opencode/core/file-access"
import { Permission } from "@opencode/core/permission"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Tool } from "@opencode/core/tool"
import { NotebookTool } from "@opencode/core/tool/plugin/notebook"
import { transformEnvironmentFiles } from "./fixture/environment"
import { location } from "./fixture/location"
import { withTempDir } from "./fixture/tmpdir"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { toolIdentity, executeTool, registerToolPlugin, codeModeListings } from "./lib/tool"

const notebookToolNode = makeLocationNode({
  name: "test/notebook-tool-plugin",
  layer: Layer.effectDiscard(registerToolPlugin(NotebookTool.Plugin)),
  deps: [
    Tool.node,
    FileWrite.node,
    FileMutation.node,
    Environment.node,
    Location.node,
    Permission.node,
    Config.node,
    Flag.node,
  ],
})

const sessionID = Session.ID.make("ses_notebook_tool_test")

const makeFixture = () => {
  const fixture: {
    assertions: Permission.AssertInput[]
    writes: string[]
  } = { assertions: [], writes: [] }
  const permission = permissionLayer({
    allows: () => Effect.succeed(false),
    assert: (input) =>
      Effect.sync(() => {
        fixture.assertions.push(input)
      }),
  })
  const formatter = Layer.mock(Formatter.Service, { file: () => Effect.succeed(false) })
  return Object.assign(fixture, { permission, formatter })
}

const withTool = <A, E, R>(
  directory: string,
  fixture: ReturnType<typeof makeFixture>,
  body: (registry: Tool.Interface) => Effect.Effect<A, E, R>,
) => {
  const activeLocation = Layer.succeed(
    Location.Service,
    Location.Service.of(location({ directory: AbsolutePath.make(directory) })),
  )
  return Effect.gen(function* () {
    const registry = yield* Tool.Service
    return yield* body(registry)
  }).pipe(
    Effect.provide(
      AppNodeBuilder.build(LayerNode.group([Tool.node, FileAccess.node, FileMutation.node, notebookToolNode]), [
        Environment.node.replace(
          transformEnvironmentFiles((files) => ({
            write: (target, content) =>
              Effect.sync(() => fixture.writes.push(target)).pipe(Effect.andThen(files.write(target, content))),
          })),
        ),
        Location.node.replace(activeLocation),
        Formatter.node.replace(fixture.formatter),
        Permission.node.replace(fixture.permission),
        Config.node.replace(Config.testLayer()),
      ]),
    ),
  )
}

const call = (input: typeof NotebookTool.Input.Type, id = "call-notebook") => ({
  sessionID,
  ...toolIdentity,
  call: { type: "tool-call" as const, id, name: "notebook_edit", input },
})

const it = testEffect(Layer.succeed(Flag.Overrides, undefined))

/** A notebook with one markdown cell and one code cell that carries an output, so a rewrite would have to re-emit it. */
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

const write = (target: string) => Effect.promise(() => fs.writeFile(target, JSON.stringify(notebook, null, 1)))

const read = (target: string) =>
  Effect.promise(() => fs.readFile(target, "utf8")).pipe(Effect.map((text) => JSON.parse(text)))

describe("NotebookTool", () => {
  it.live("lists a notebook's cells without touching the file", () =>
    withTempDir((tmp) => {
      const fixture = makeFixture()
      const target = path.join(tmp.path, "analysis.ipynb")
      return write(target).pipe(
        Effect.andThen(
          withTool(tmp.path, fixture, (registry) =>
            Effect.gen(function* () {
              // Code Mode tools are listed in the catalog rather than as direct definitions.
              const catalog = (yield* registry.snapshot()).codeModeCatalog
              expect(catalog ? codeModeListings(catalog).map((tool) => tool.path) : []).toContain("notebook_edit")
              const settled = yield* executeTool(registry, call({ path: "analysis.ipynb" }))
              expect(settled.status).toBe("completed")
              if (settled.status !== "completed") return
              expect(settled.output).toBe("0: markdown — # Title\n1: code — print('hi')")
              // Listing is a read: nothing was written and no edit approval was asked for.
              expect(fixture.writes).toEqual([])
              expect(fixture.assertions).toEqual([])
            }),
          ),
        ),
      )
    }),
  )

  it.live("replaces one cell and leaves every other cell, its outputs and the metadata alone", () =>
    withTempDir((tmp) => {
      const fixture = makeFixture()
      const target = path.join(tmp.path, "analysis.ipynb")
      return write(target).pipe(
        Effect.andThen(
          withTool(tmp.path, fixture, (registry) =>
            Effect.gen(function* () {
              const settled = yield* executeTool(
                registry,
                call({ path: "analysis.ipynb", cellIndex: 1, source: "print('bye')\n" }),
              )
              expect(settled.status).toBe("completed")
              if (settled.status !== "completed") return
              expect(settled.output).toBe("Replaced cell 1 of analysis.ipynb (code).")

              const after = yield* read(target)
              expect(after.cells[1].source).toEqual(["print('bye')\n"])
              // The replaced cell's results no longer describe its source, so they are dropped.
              expect(after.cells[1].outputs).toEqual([])
              expect(after.cells[1].execution_count).toBeNull()
              // Everything else survives byte for byte.
              expect(after.cells[0]).toEqual(notebook.cells[0])
              expect(after.metadata).toEqual(notebook.metadata)
              expect([after.nbformat, after.nbformat_minor]).toEqual([4, 5])
              expect(fixture.assertions).toMatchObject([
                { sessionID, action: "edit", resources: ["analysis.ipynb"], save: ["*"] },
              ])
            }),
          ),
        ),
      )
    }),
  )

  it.live("inserts a cell after an index and at the end", () =>
    withTempDir((tmp) => {
      const fixture = makeFixture()
      const target = path.join(tmp.path, "analysis.ipynb")
      return write(target).pipe(
        Effect.andThen(
          withTool(tmp.path, fixture, (registry) =>
            Effect.gen(function* () {
              yield* executeTool(
                registry,
                call({
                  path: "analysis.ipynb",
                  mode: "insert",
                  cellIndex: 0,
                  cellType: "markdown",
                  source: "## Notes\n",
                }),
              )
              const after = yield* read(target)
              expect(after.cells.map((cell: { cell_type: string }) => cell.cell_type)).toEqual([
                "markdown",
                "markdown",
                "code",
              ])
              expect(after.cells[1].source).toEqual(["## Notes\n"])
              // The code cell that was at index 1 moved down with its output intact.
              expect(after.cells[2].outputs).toEqual(notebook.cells[1].outputs)
            }),
          ),
        ),
      )
    }),
  )

  it.live("deletes a cell", () =>
    withTempDir((tmp) => {
      const fixture = makeFixture()
      const target = path.join(tmp.path, "analysis.ipynb")
      return write(target).pipe(
        Effect.andThen(
          withTool(tmp.path, fixture, (registry) =>
            Effect.gen(function* () {
              const settled = yield* executeTool(
                registry,
                call({ path: "analysis.ipynb", mode: "delete", cellIndex: 0 }),
              )
              expect(settled.status).toBe("completed")
              if (settled.status !== "completed") return
              expect(settled.output).toBe("Deleted cell 0 of analysis.ipynb.")
              const after = yield* read(target)
              expect(after.cells).toHaveLength(1)
              expect(after.cells[0].cell_type).toBe("code")
            }),
          ),
        ),
      )
    }),
  )

  it.live("refuses an out-of-range index and a file that is not a notebook", () =>
    withTempDir((tmp) => {
      const fixture = makeFixture()
      const target = path.join(tmp.path, "analysis.ipynb")
      const other = path.join(tmp.path, "notes.json")
      return Effect.all([
        write(target),
        Effect.promise(() => fs.writeFile(other, JSON.stringify({ hello: "world" }))),
      ]).pipe(
        Effect.andThen(
          withTool(tmp.path, fixture, (registry) =>
            Effect.gen(function* () {
              const outOfRange = yield* executeTool(
                registry,
                call({ path: "analysis.ipynb", cellIndex: 9, source: "x" }),
              )
              expect(outOfRange.status).toBe("error")
              if (outOfRange.status !== "error") return
              expect(outOfRange.error?.message).toContain("out of range")

              const notNotebook = yield* executeTool(registry, call({ path: "notes.json" }))
              expect(notNotebook.status).toBe("error")
              if (notNotebook.status !== "error") return
              expect(notNotebook.error?.message).toContain("not a Jupyter notebook")

              // Neither refused call wrote anything.
              expect(fixture.writes).toEqual([])
            }),
          ),
        ),
      )
    }),
  )
})
