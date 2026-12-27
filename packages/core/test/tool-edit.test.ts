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
import { EditTool } from "@opencode/core/tool/plugin/edit"
import { transformEnvironmentFiles } from "./fixture/environment"
import { location } from "./fixture/location"
import { tmpdir, withTempDir } from "./fixture/tmpdir"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { toolIdentity, executeTool, registerToolPlugin, toolDefinitions } from "./lib/tool"

const editToolNode = makeLocationNode({
  name: "test/edit-tool-plugin",
  layer: Layer.effectDiscard(registerToolPlugin(EditTool.Plugin)),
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

const sessionID = Session.ID.make("ses_edit_tool_test")
const makeEditFixture = () => {
  const fixture: {
    assertions: Permission.AssertInput[]
    writes: string[]
    reads: number
    denyAction?: string
    readAllowed: boolean
    afterRead: () => Effect.Effect<void>
    onAssert?: (input: Permission.AssertInput) => void
    formatFile: (target: string) => Effect.Effect<boolean>
  } = {
    assertions: [],
    writes: [],
    reads: 0,
    readAllowed: true,
    afterRead: () => Effect.void,
    formatFile: () => Effect.succeed(false),
  }

  const permission = permissionLayer({
    allows: (input) => Effect.succeed(input.action === "read" && fixture.readAllowed),
    assert: (input) =>
      Effect.sync(() => {
        fixture.assertions.push(input)
        fixture.onAssert?.(input)
      }).pipe(
        Effect.andThen(
          input.action === fixture.denyAction
            ? Effect.fail(
                new Permission.BlockedError({
                  rules: [],
                  permission: input.action,
                  resources: input.resources,
                }),
              )
            : Effect.void,
        ),
      ),
  })

  const formatter = Layer.mock(Formatter.Service, {
    file: (target) => fixture.formatFile(target.absolute),
  })

  return Object.assign(fixture, { permission, formatter })
}

const withTool = <A, E, R>(
  directory: string,
  fixture: ReturnType<typeof makeEditFixture>,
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
      AppNodeBuilder.build(LayerNode.group([Tool.node, FileAccess.node, FileMutation.node, editToolNode]), [
        Environment.node.replace(
          transformEnvironmentFiles((files) => ({
            read: (target, range) =>
              files
                .read(target, range)
                .pipe(
                  Effect.tap(() => Effect.sync(() => fixture.reads++).pipe(Effect.andThen(() => fixture.afterRead()))),
                ),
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

const call = (input: typeof EditTool.Input.Type, id = "call-edit") => ({
  sessionID,
  ...toolIdentity,
  call: { type: "tool-call" as const, id, name: "edit", input },
})

const it = testEffect(Layer.succeed(Flag.Overrides, undefined))

describe("EditTool", () => {
  it.live("registers and replaces relative exact text through FileMutation once", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "hello.txt")
      return Effect.promise(() => fs.writeFile(target, "before\nrest\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              expect(yield* toolDefinitions(registry)).toMatchObject([
                { name: "edit", outputSchema: { type: "string" } },
                { name: "execute" },
              ])
              expect(
                (yield* toolDefinitions(registry, [{ action: "edit", resource: "*", effect: "deny" }])).map(
                  (tool) => tool.name,
                ),
              ).toEqual(["execute"])
              const settled = yield* executeTool(
                registry,
                call({ path: "hello.txt", oldString: "before", newString: "after" }),
              )
              expect(settled.status).toBe("completed")
              if (settled.status !== "completed") return
              expect(settled.content).toEqual([
                {
                  type: "text",
                  text: "Edited hello.txt (1 replacement)",
                },
              ])
              expect(settled.output).toBe("Edited hello.txt (1 replacement)")
              expect(settled.metadata).toMatchObject({
                files: [
                  {
                    file: "hello.txt",
                    status: "modified",
                    additions: 1,
                    deletions: 1,
                    patch: expect.stringContaining("-before\n+after"),
                  },
                ],
              })
              expect(yield* Effect.promise(() => fs.readFile(target, "utf8"))).toBe("after\nrest\n")
              expect(edit.assertions).toMatchObject([
                { sessionID, action: "edit", resources: ["hello.txt"], save: ["*"] },
              ])
              expect(edit.assertions[0]?.metadata).toMatchObject({
                files: [
                  {
                    file: "hello.txt",
                    status: "modified",
                    additions: 1,
                    deletions: 1,
                    patch: expect.stringContaining("-before\n+after"),
                  },
                ],
              })
              expect(edit.writes).toEqual([yield* Effect.promise(() => fs.realpath(target))])
            }),
          ),
        ),
      )
    }),
  )

  it.live("returns the diff for final formatted content", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "formatted.txt")
      edit.formatFile = (file) =>
        Effect.promise(async () => {
          await fs.writeFile(file, (await fs.readFile(file, "utf8")).replace("after", "AFTER"))
          return true
        })
      return Effect.promise(() => fs.writeFile(target, "before\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              const settled = yield* executeTool(
                registry,
                call({ path: "formatted.txt", oldString: "before", newString: "after" }),
              )
              expect(settled.status).toBe("completed")
              if (settled.status !== "completed") return
              expect(settled.metadata?.files?.[0]?.patch).toContain("-before\n+AFTER")
              expect(yield* Effect.promise(() => fs.readFile(target, "utf8"))).toBe("AFTER\n")
            }),
          ),
        ),
      )
    }),
  )

  it.live("accepts an absolute file path inside the active Location", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "absolute.txt")
      return Effect.promise(() => fs.writeFile(target, "before")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(registry, call({ path: target, oldString: "before", newString: "after" })),
          ),
        ),
        Effect.andThen((result) =>
          Effect.gen(function* () {
            expect(result.status).toBe("completed")
            expect(edit.assertions.map((input) => input.action)).toEqual(["edit"])
            expect(yield* Effect.promise(() => fs.readFile(target, "utf8"))).toBe("after")
          }),
        ),
      )
    }),
  )

  it.live("edits an external symlink target with only its in-location permission", () =>
    Effect.acquireUseRelease(
      Effect.promise(() => Promise.all([tmpdir(), tmpdir()])),
      ([active, outside]) => {
        const edit = makeEditFixture()
        if (process.platform === "win32") return Effect.void
        const target = path.join(outside.path, "external.txt")
        const link = path.join(active.path, "link.txt")
        return Effect.promise(async () => {
          await fs.writeFile(target, "before")
          await fs.symlink(target, link)
        }).pipe(
          Effect.andThen(
            withTool(active.path, edit, (registry) =>
              executeTool(registry, call({ path: "link.txt", oldString: "before", newString: "after" })),
            ),
          ),
          Effect.andThen((result) =>
            Effect.sync(() => {
              expect(result.status).toBe("completed")
              expect(edit.assertions.map((input) => input.action)).toEqual(["edit"])
              expect(edit.assertions[0]?.resources).toEqual(["link.txt"])
            }),
          ),
          Effect.andThen(Effect.promise(() => fs.readFile(target, "utf8"))),
          Effect.tap((content) => Effect.sync(() => expect(content).toBe("after"))),
        )
      },
      ([active, outside]) =>
        Effect.promise(() =>
          Promise.all([active[Symbol.asyncDispose](), outside[Symbol.asyncDispose]()]).then(() => undefined),
        ),
    ),
  )

  it.live("approves an explicit external absolute path before edit", () =>
    Effect.acquireUseRelease(
      Effect.promise(() => Promise.all([tmpdir(), tmpdir()])),
      ([active, outside]) => {
        const edit = makeEditFixture()
        const target = path.join(outside.path, "external.txt")
        return Effect.promise(() => fs.writeFile(target, "before")).pipe(
          Effect.andThen(
            withTool(active.path, edit, (registry) =>
              executeTool(registry, call({ path: target, oldString: "before", newString: "after" })),
            ),
          ),
          Effect.andThen((result) =>
            Effect.gen(function* () {
              expect(result.status).toBe("completed")
              expect(edit.assertions.map((input) => input.action)).toEqual(["external_directory", "edit"])
              expect(yield* Effect.promise(() => fs.readFile(target, "utf8"))).toBe("after")
              expect(edit.writes).toHaveLength(1)
            }),
          ),
        )
      },
      ([active, outside]) =>
        Effect.promise(() =>
          Promise.all([active[Symbol.asyncDispose](), outside[Symbol.asyncDispose]()]).then(() => undefined),
        ),
    ),
  )

  it.live("does not write when external_directory or edit approval is denied", () =>
    Effect.acquireUseRelease(
      Effect.promise(() => Promise.all([tmpdir(), tmpdir()])),
      ([active, outside]) =>
        Effect.gen(function* () {
          const external = path.join(outside.path, "denied.txt")
          yield* Effect.promise(() => fs.writeFile(external, "before"))
          const edit = makeEditFixture()
          edit.denyAction = "external_directory"
          expect(
            yield* withTool(active.path, edit, (registry) =>
              executeTool(registry, call({ path: external, oldString: "before", newString: "after" })),
            ),
          ).toEqual({
            status: "error",
            error: { type: "permission.rejected", message: "Permission denied: external_directory" },
          })
          expect(edit.assertions.map((input) => input.action)).toEqual(["external_directory"])
          expect(edit.reads).toBe(0)
          expect(edit.writes).toEqual([])

          const deniedEdit = makeEditFixture()
          deniedEdit.denyAction = "edit"
          expect(
            yield* withTool(active.path, deniedEdit, (registry) =>
              executeTool(registry, call({ path: external, oldString: "before", newString: "after" })),
            ),
          ).toEqual({
            status: "error",
            error: { type: "permission.rejected", message: "Permission denied: edit" },
          })
          expect(deniedEdit.assertions.map((input) => input.action)).toEqual(["external_directory", "edit"])
          expect(deniedEdit.reads).toBe(1)
          expect(deniedEdit.writes).toEqual([])
          expect(yield* Effect.promise(() => fs.readFile(external, "utf8"))).toBe("before")
        }),
      ([active, outside]) =>
        Effect.promise(() =>
          Promise.all([active[Symbol.asyncDispose](), outside[Symbol.asyncDispose]()]).then(() => undefined),
        ),
    ),
  )

  it.live("denied edit does not disclose whether oldString matches", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      edit.denyAction = "edit"
      const target = path.join(tmp.path, "secret.txt")
      return Effect.promise(() => fs.writeFile(target, "secret content")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              const matching = yield* executeTool(
                registry,
                call({ path: "secret.txt", oldString: "secret content", newString: "replacement" }),
              )
              const missing = yield* executeTool(
                registry,
                call({ path: "secret.txt", oldString: "not present", newString: "replacement" }),
              )

              expect(matching).toEqual({
                status: "error",
                error: { type: "permission.rejected", message: "Permission denied: edit" },
              })
              expect(missing).toEqual(matching)
              expect(edit.assertions.map((input) => input.action)).toEqual(["edit", "edit"])
              expect(edit.reads).toBe(2)
              expect(edit.writes).toEqual([])
            }),
          ),
        ),
      )
    }),
  )

  it.live("rejects no-op, empty, missing, and ambiguous exact replacements", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "matches.txt")
      return Effect.promise(() => fs.writeFile(target, "same same")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              expect(
                yield* executeTool(registry, call({ path: "matches.txt", oldString: "same", newString: "same" })),
              ).toEqual({
                status: "error",
                error: {
                  type: "tool.execution",
                  message: "No changes to apply: oldString and newString are identical.",
                },
              })
              expect(
                yield* executeTool(registry, call({ path: "matches.txt", oldString: "", newString: "after" })),
              ).toEqual({
                status: "error",
                error: {
                  type: "tool.execution",
                  message: "oldString must not be empty. Use write to create or overwrite a file.",
                },
              })
              expect(
                yield* executeTool(registry, call({ path: "matches.txt", oldString: "missing", newString: "after" })),
              ).toEqual({
                status: "error",
                error: {
                  type: "tool.execution",
                  message:
                    "Could not find oldString in matches.txt. It must match exactly, including whitespace and indentation.",
                },
              })
              expect(
                yield* executeTool(registry, call({ path: "matches.txt", oldString: "same", newString: "after" })),
              ).toEqual({
                status: "error",
                error: {
                  type: "tool.execution",
                  message:
                    "Found 2 matches for oldString, but expected exactly one. Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence.",
                },
              })
              expect(edit.writes).toEqual([])
            }),
          ),
        ),
      )
    }),
  )

  it.live("points a missed oldString at the closest lines, or at newString already applied, when read is allowed", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "miss.ts")
      const miss = (oldString: string, newString: string) =>
        withTool(tmp.path, edit, (registry) => executeTool(registry, call({ path: "miss.ts", oldString, newString })))
      const missed = "Could not find oldString in miss.ts. It must match exactly, including whitespace and indentation."
      return Effect.promise(() =>
        fs.writeFile(
          target,
          "import { a } from './a'\n\nexport function run() {\n  const value = a()\n  return value + 1\n}\n",
        ),
      ).pipe(
        Effect.andThen(
          Effect.gen(function* () {
            expect(yield* miss("export function run() {\n\tconst value = a()\n\treturn value + 2\n}", "x")).toEqual({
              status: "error",
              error: {
                type: "tool.execution",
                message: `${missed}\n\nThe closest lines in the file:\n3: export function run() {\n4:   const value = a()\n5:   return value + 1\n6: }`,
              },
            })
            expect(yield* miss("  return value + 2", "  return value + 1")).toEqual({
              status: "error",
              error: { type: "tool.execution", message: missed },
            })
            expect(yield* miss("const value = b()", "  const value = a()\n  return value + 1")).toEqual({
              status: "error",
              error: {
                type: "tool.execution",
                message: `${missed}\n\nnewString is already in the file, so this edit may already be applied.`,
              },
            })
            expect(yield* miss("nothing like it", "anything")).toEqual({
              status: "error",
              error: { type: "tool.execution", message: missed },
            })
            expect(yield* miss("import { a } from './a'\n\n\n\n\n\n", "x")).toEqual({
              status: "error",
              error: {
                type: "tool.execution",
                message: `${missed}\n\nThe closest lines in the file:\n1: import { a } from './a'`,
              },
            })
            edit.readAllowed = false
            expect(yield* miss("export function run() {\n\tconst value = a()\n\treturn value + 2\n}", "x")).toEqual({
              status: "error",
              error: { type: "tool.execution", message: missed },
            })
            expect(edit.writes).toEqual([])
          }),
        ),
      )
    }),
  )

  it.live("returns specific missing file and directory errors", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const directory = path.join(tmp.path, "src")
      return Effect.promise(() => fs.mkdir(directory)).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              expect(
                yield* executeTool(registry, call({ path: "missing.ts", oldString: "before", newString: "after" })),
              ).toEqual({
                status: "error",
                error: { type: "tool.execution", message: "File not found: missing.ts" },
              })
              expect(
                yield* executeTool(registry, call({ path: "src", oldString: "before", newString: "after" })),
              ).toEqual({
                status: "error",
                error: { type: "tool.execution", message: "Path is a directory, not a file: src" },
              })
              expect(edit.writes).toEqual([])
            }),
          ),
        ),
      )
    }),
  )

  it.live("replaces every exact occurrence when replaceAll is true", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "all.txt")
      return Effect.promise(() => fs.writeFile(target, "same same same")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(registry, call({ path: "all.txt", oldString: "same", newString: "after", replaceAll: true })),
          ),
        ),
        Effect.andThen((settled) =>
          Effect.gen(function* () {
            expect(settled.status).toBe("completed")
            if (settled.status !== "completed") return
            expect(settled.output).toBe("Edited all.txt (3 replacements)")
            expect(settled.content).toEqual([{ type: "text", text: "Edited all.txt (3 replacements)" }])
            expect(yield* Effect.promise(() => fs.readFile(target, "utf8"))).toBe("after after after")
            expect(edit.writes).toHaveLength(1)
          }),
        ),
      )
    }),
  )

  it.live("replaces a large range by line numbers without reproducing oldString", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "range.txt")
      const lines = Array.from({ length: 20 }, (_, index) => `line ${index + 1}`)
      return Effect.promise(() => fs.writeFile(target, `${lines.join("\n")}\n`)).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(
              registry,
              call({ path: "range.txt", startLine: 5, endLine: 9, newString: "replacement\nblock" }),
            ),
          ),
        ),
        Effect.andThen((settled) =>
          Effect.gen(function* () {
            expect(settled.status).toBe("completed")
            if (settled.status !== "completed") return
            expect(settled.output).toBe("Edited range.txt (1 replacement)")
            expect(settled.metadata).toMatchObject({
              files: [{ file: "range.txt", status: "modified", additions: 2, deletions: 5 }],
            })
            expect(yield* Effect.promise(() => fs.readFile(target, "utf8"))).toBe(
              `${[...lines.slice(0, 4), "replacement", "block", ...lines.slice(9)].join("\n")}\n`,
            )
            expect(edit.writes).toHaveLength(1)
          }),
        ),
      )
    }),
  )

  it.live("inserts before a line, appends past the last line, and writes into an empty file by line number", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "insert.txt")
      const empty = path.join(tmp.path, "empty.txt")
      return Effect.promise(() => Promise.all([fs.writeFile(target, "one\ntwo\nthree\n"), fs.writeFile(empty, "")])).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              expect(
                yield* executeTool(registry, call({ path: "insert.txt", startLine: 2, newString: "inserted" })),
              ).toMatchObject({ status: "completed", output: "Edited insert.txt (1 replacement)" })
              // After the insert the file has four lines, so one past the last line is 5.
              expect(
                yield* executeTool(registry, call({ path: "insert.txt", startLine: 5, newString: "four" })),
              ).toMatchObject({ status: "completed" })
              expect(
                yield* executeTool(registry, call({ path: "empty.txt", startLine: 1, newString: "first" })),
              ).toMatchObject({ status: "completed" })
            }),
          ),
        ),
        Effect.andThen(Effect.promise(() => Promise.all([fs.readFile(target, "utf8"), fs.readFile(empty, "utf8")]))),
        Effect.tap(([content, emptyContent]) =>
          Effect.sync(() => {
            expect(content).toBe("one\ninserted\ntwo\nthree\nfour")
            expect(emptyContent).toBe("first")
          }),
        ),
      )
    }),
  )

  it.live("preserves CRLF endings when replacing or inserting by line number", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "windows.txt")
      return Effect.promise(() => fs.writeFile(target, "one\r\ntwo\r\nthree\r\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              expect(
                yield* executeTool(registry, call({ path: "windows.txt", startLine: 2, endLine: 2, newString: "TWO" })),
              ).toMatchObject({ status: "completed" })
              expect(
                yield* executeTool(registry, call({ path: "windows.txt", startLine: 3, newString: "inserted" })),
              ).toMatchObject({ status: "completed" })
            }),
          ),
        ),
        Effect.andThen(Effect.promise(() => fs.readFile(target, "utf8"))),
        Effect.tap((content) => Effect.sync(() => expect(content).toBe("one\r\nTWO\r\ninserted\r\nthree\r\n"))),
      )
    }),
  )

  it.live("rejects invalid line ranges and mixed oldString/range edits without disclosing bounds when denied", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "range.txt")
      return Effect.promise(() => fs.writeFile(target, "one\ntwo\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              expect(
                yield* executeTool(registry, call({ path: "range.txt", startLine: 3, endLine: 2, newString: "x" })),
              ).toMatchObject({
                status: "error",
                error: { message: "endLine (2) must be at least startLine (3)." },
              })
              expect(
                yield* executeTool(registry, call({ path: "range.txt", startLine: 3, endLine: 3, newString: "x" })),
              ).toMatchObject({
                status: "error",
                error: { message: "startLine (3) is beyond the end of range.txt (2 lines)." },
              })
              expect(
                yield* executeTool(registry, call({ path: "range.txt", startLine: 4, newString: "x" })),
              ).toMatchObject({
                status: "error",
                error: {
                  message: "startLine (4) is beyond the end of range.txt (2 lines); use 3 to append.",
                },
              })
              expect(
                yield* executeTool(registry, call({ path: "range.txt", endLine: 1, newString: "x" })),
              ).toMatchObject({ status: "error", error: { message: "endLine requires startLine." } })
              expect(
                yield* executeTool(
                  registry,
                  call({ path: "range.txt", oldString: "one", startLine: 1, newString: "x" }),
                ),
              ).toMatchObject({
                status: "error",
                error: {
                  message:
                    "Do not provide oldString when using startLine/endLine; line numbers identify the range. Omit oldString, or omit startLine/endLine to edit by exact text.",
                },
              })
              expect(
                yield* executeTool(registry, call({ path: "range.txt", newString: "x" })),
              ).toMatchObject({
                status: "error",
                error: {
                  message:
                    "Provide oldString to edit by exact text, or startLine (and optionally endLine) to edit by line number.",
                },
              })
              expect(
                yield* executeTool(registry, call({ path: "range.txt", startLine: 1, endLine: 1, newString: "one" })),
              ).toMatchObject({
                status: "error",
                error: { message: "No changes to apply: the edit leaves range.txt unchanged." },
              })
              expect(
                yield* executeTool(registry, call({ path: "range.txt", startLine: 1, endLine: 1, newString: "" })),
              ).toMatchObject({ status: "completed", output: "Edited range.txt (1 replacement)" })
              edit.denyAction = "edit"
              expect(
                yield* executeTool(registry, call({ path: "range.txt", startLine: 99, newString: "x" })),
              ).toEqual({
                status: "error",
                error: { type: "permission.rejected", message: "Permission denied: edit" },
              })
            }),
          ),
        ),
        Effect.andThen(Effect.promise(() => fs.readFile(target, "utf8"))),
        Effect.tap((content) => Effect.sync(() => expect(content).toBe("two\n"))),
      )
    }),
  )

  it.live("normalizes Unicode typography only after exact matching fails", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "unicode.txt")
      return Effect.promise(() =>
        fs.writeFile(target, "exact - match\ncurly “quotes”\nminus − one\nspace\u00A0here\nexact − match\n"),
      ).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              const normalized = yield* executeTool(
                registry,
                call({
                  path: "unicode.txt",
                  oldString: 'curly "quotes"\nminus - one\nspace here',
                  newString: "normalized",
                }),
              )
              expect(normalized.status).toBe("completed")

              const exact = yield* executeTool(
                registry,
                call({ path: "unicode.txt", oldString: "exact - match", newString: "selected" }),
              )
              expect(exact.status).toBe("completed")
              expect(yield* Effect.promise(() => fs.readFile(target, "utf8"))).toBe(
                "selected\nnormalized\nexact − match\n",
              )
            }),
          ),
        ),
      )
    }),
  )

  it.live("ignores trailing whitespace while preserving untouched lines", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "whitespace.txt")
      return Effect.promise(() => fs.writeFile(target, "before  \nmatch  \nnext\t\nafter  \n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(registry, call({ path: "whitespace.txt", oldString: "match\nnext", newString: "changed" })),
          ),
        ),
        Effect.tap((result) => Effect.sync(() => expect(result.status).toBe("completed"))),
        Effect.andThen(Effect.promise(() => fs.readFile(target, "utf8"))),
        Effect.tap((content) => Effect.sync(() => expect(content).toBe("before  \nchanged\nafter  \n"))),
      )
    }),
  )

  it.live("uses non-overlapping trailing-whitespace matches and preserves CRLF", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const overlap = path.join(tmp.path, "overlap.txt")
      const windows = path.join(tmp.path, "windows.txt")
      return Effect.promise(() =>
        Promise.all([fs.writeFile(overlap, "a  \na  \na  \n"), fs.writeFile(windows, "a  \r\nb\t\r\n")]),
      ).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              const replaced = yield* executeTool(
                registry,
                call({ path: "overlap.txt", oldString: "a\na", newString: "x", replaceAll: true }),
              )
              expect(replaced).toMatchObject({ status: "completed", output: "Edited overlap.txt (1 replacement)" })
              yield* executeTool(registry, call({ path: "windows.txt", oldString: "a\nb", newString: "x" }))
            }),
          ),
        ),
        Effect.andThen(Effect.promise(() => Promise.all([fs.readFile(overlap, "utf8"), fs.readFile(windows, "utf8")]))),
        Effect.tap(([overlapContent, windowsContent]) =>
          Effect.sync(() => {
            expect(overlapContent).toBe("x\na  \n")
            expect(windowsContent).toBe("x\r\n")
          }),
        ),
      )
    }),
  )

  it.live("preserves BOM and CRLF line endings", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "windows.txt")
      edit.formatFile = (file) =>
        Effect.promise(async () => {
          await fs.writeFile(file, (await fs.readFile(file, "utf8")).replace(/^\uFEFF/, ""))
          return true
        })
      return Effect.promise(() => fs.writeFile(target, "\uFEFFbefore\r\nrest\r\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(registry, call({ path: "windows.txt", oldString: "before\nrest", newString: "after\nrest" })),
          ),
        ),
        Effect.andThen(() => Effect.promise(() => fs.readFile(target, "utf8"))),
        Effect.tap((content) => Effect.sync(() => expect(content).toBe("\uFEFFafter\r\nrest\r\n"))),
      )
    }),
  )

  it.live("refuses to rewrite a file that is not valid UTF-8", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "Invoice.java")
      // "// José" in Latin-1, far from the edited line.
      const bytes = Buffer.concat([Buffer.from("// Jos\xe9\n", "latin1"), Buffer.from("int MAX = 10;\n")])
      return Effect.promise(() => fs.writeFile(target, bytes)).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(registry, call({ path: "Invoice.java", oldString: "MAX = 10", newString: "MAX = 25" })),
          ),
        ),
        Effect.tap((settled) =>
          Effect.promise(async () => {
            expect(settled).toMatchObject({
              status: "error",
              error: { message: expect.stringContaining("Unable to edit Invoice.java: file is not valid UTF-8.") },
            })
            expect(edit.writes).toEqual([])
            expect(await fs.readFile(target)).toEqual(bytes)
          }),
        ),
      )
    }),
  )

  it.live("matches across mixed line endings and keeps each region's endings", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const mostlyLf = path.join(tmp.path, "mostly-lf.txt")
      const mostlyCrlf = path.join(tmp.path, "mostly-crlf.txt")
      return Effect.promise(() =>
        Promise.all([
          fs.writeFile(mostlyLf, "head\r\nAAA OLD BBB\ntail\n"),
          fs.writeFile(mostlyCrlf, "one\r\ntwo\r\nthree\nfour\r\n"),
        ]),
      ).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              const inline = yield* executeTool(
                registry,
                call({ path: "mostly-lf.txt", oldString: "AAA OLD BBB", newString: "AAA NEW\nLINE2" }),
              )
              expect(inline.status).toBe("completed")
              const spanning = yield* executeTool(
                registry,
                call({ path: "mostly-lf.txt", oldString: "LINE2\ntail", newString: "LINE2\nTAIL" }),
              )
              expect(spanning.status).toBe("completed")
              const crossing = yield* executeTool(
                registry,
                call({ path: "mostly-crlf.txt", oldString: "o\nthree\nfo", newString: "O\nTHREE\nFO" }),
              )
              expect(crossing.status).toBe("completed")
              const single = yield* executeTool(
                registry,
                call({ path: "mostly-crlf.txt", oldString: "one", newString: "ONE\nUNO" }),
              )
              expect(single.status).toBe("completed")
            }),
          ),
        ),
        Effect.andThen(
          Effect.promise(() => Promise.all([fs.readFile(mostlyLf, "utf8"), fs.readFile(mostlyCrlf, "utf8")])),
        ),
        Effect.tap(([lfContent, crlfContent]) =>
          Effect.sync(() => {
            expect(lfContent).toBe("head\r\nAAA NEW\nLINE2\nTAIL\n")
            expect(crlfContent).toBe("ONE\r\nUNO\r\ntwO\r\nTHREE\nFOur\r\n")
          }),
        ),
      )
    }),
  )

  it.live("keeps the endings of unchanged and in-place lines inside a multi-line match", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      // A CRLF file with a block pasted in from an LF editor, edited with surrounding context.
      const target = path.join(tmp.path, "store.cs")
      return Effect.promise(() =>
        fs.writeFile(
          target,
          "All(item.Sku);\r\n\r\nFind(sku);\r\n\r\nvoid Add()\n{\n  _items[item.Sku] = item;\n}\r\n",
        ),
      ).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(
              registry,
              call({
                path: "store.cs",
                oldString: "All(item.Sku);\n\nFind(sku);\n\nvoid Add()\n{\n  _items[item.Sku] = item;\n}",
                newString:
                  "All(item.Code);\n\nFind(code);\n\nvoid Add()\n{\n  _items[item.Code] = item;\n}\n\nbool Remove(string code)\n{\n}",
              }),
            ),
          ),
        ),
        Effect.andThen(() => Effect.promise(() => fs.readFile(target, "utf8"))),
        Effect.tap((content) =>
          Effect.sync(() =>
            expect(content).toBe(
              "All(item.Code);\r\n\r\nFind(code);\r\n\r\nvoid Add()\n{\n  _items[item.Code] = item;\n}\r\n\r\nbool Remove(string code)\r\n{\r\n}\r\n",
            ),
          ),
        ),
      )
    }),
  )

  it.live("applies edits that differ only in \\r to the exact bytes", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const strip = path.join(tmp.path, "strip.sh")
      const whole = path.join(tmp.path, "whole.sh")
      const add = path.join(tmp.path, "add.bat")
      return Effect.promise(() =>
        Promise.all([
          fs.writeFile(strip, "a\r\nb\r\n"),
          fs.writeFile(whole, "x\r\ny\r\n"),
          fs.writeFile(add, "p\nq\n"),
        ]),
      ).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              expect(
                yield* executeTool(
                  registry,
                  call({ path: "strip.sh", oldString: "\r", newString: "", replaceAll: true }),
                ),
              ).toMatchObject({ status: "completed", output: "Edited strip.sh (2 replacements)" })
              expect(
                yield* executeTool(registry, call({ path: "whole.sh", oldString: "x\r\ny\r\n", newString: "x\ny\n" })),
              ).toMatchObject({ status: "completed" })
              expect(
                yield* executeTool(registry, call({ path: "add.bat", oldString: "p\nq", newString: "p\r\nq" })),
              ).toMatchObject({ status: "completed" })
              expect(
                yield* executeTool(registry, call({ path: "add.bat", oldString: "p\nq", newString: "p\r\nq" })),
              ).toMatchObject({ status: "error" })
            }),
          ),
        ),
        Effect.andThen(
          Effect.promise(() =>
            Promise.all([fs.readFile(strip, "utf8"), fs.readFile(whole, "utf8"), fs.readFile(add, "utf8")]),
          ),
        ),
        Effect.tap(([stripped, converted, added]) =>
          Effect.sync(() => {
            expect(stripped).toBe("a\nb\n")
            expect(converted).toBe("x\ny\n")
            expect(added).toBe("p\r\nq\n")
          }),
        ),
      )
    }),
  )

  it.live("fails instead of reporting success when the edit leaves the file unchanged", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "quote.txt")
      return Effect.promise(() => fs.writeFile(target, "it’s here\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              // The typography tier matches the curly quote, and the replacement writes the same bytes back.
              expect(
                yield* executeTool(
                  registry,
                  call({ path: "quote.txt", oldString: "it's here", newString: "it’s here" }),
                ),
              ).toEqual({
                status: "error",
                error: {
                  type: "tool.execution",
                  message:
                    "No changes to apply: the edit leaves quote.txt unchanged. Line endings follow the file; to change them, write \\r explicitly in oldString or newString.",
                },
              })
              expect(edit.writes).toEqual([])
            }),
          ),
        ),
      )
    }),
  )

  it.live("serializes concurrent edit transactions", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "concurrent.txt")
      edit.afterRead = () => (edit.reads === 1 ? Effect.sleep("50 millis") : Effect.void)
      return Effect.promise(() => fs.writeFile(target, "one\ntwo\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.all(
              [
                executeTool(
                  registry,
                  call({ path: "concurrent.txt", oldString: "one", newString: "ONE" }, "call-edit-one"),
                ),
                executeTool(
                  registry,
                  call({ path: "concurrent.txt", oldString: "two", newString: "TWO" }, "call-edit-two"),
                ),
              ],
              { concurrency: "unbounded" },
            ),
          ),
        ),
        Effect.andThen((results) =>
          Effect.gen(function* () {
            expect(results.map((result) => result.status)).toEqual(["completed", "completed"])
            expect(yield* Effect.promise(() => fs.readFile(target, "utf8"))).toBe("ONE\nTWO\n")
          }),
        ),
      )
    }),
  )

  it.live("applies the edit when content changes after matching", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "concurrent.txt")
      edit.afterRead = () => (edit.reads === 1 ? Effect.promise(() => fs.writeFile(target, "newer\n")) : Effect.void)
      return Effect.promise(() => fs.writeFile(target, "before\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(registry, call({ path: "concurrent.txt", oldString: "before", newString: "after" })),
          ),
        ),
        Effect.andThen((result) =>
          Effect.gen(function* () {
            expect(result).toMatchObject({ status: "completed", output: "Edited concurrent.txt (1 replacement)" })
            expect(yield* Effect.promise(() => fs.readFile(target, "utf8"))).toBe("after\n")
            expect(edit.writes).toEqual([target])
          }),
        ),
      )
    }),
  )

  it.live("rereads disk bytes when formatter modifies the file and returns false", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "fmt.txt")
      edit.formatFile = (file) => Effect.promise(() => fs.writeFile(file, "formatted-on-fail\n")).pipe(Effect.as(false))
      return Effect.promise(() => fs.writeFile(target, "before\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(registry, call({ path: "fmt.txt", oldString: "before", newString: "after" })),
          ),
        ),
        Effect.andThen((result) =>
          Effect.sync(() => {
            expect(result.status).toBe("completed")
            if (result.status !== "completed") return
            const files = result.metadata?.files as Array<{ patch: string }>
            expect(files[0]?.patch).toContain("+formatted-on-fail")
            expect(files[0]?.patch).not.toContain("+after")
          }),
        ),
      )
    }),
  )

  it.live("rereads disk bytes when replacement contains a lone surrogate", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "surrogate.txt")
      return Effect.promise(() => fs.writeFile(target, "before\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(registry, call({ path: "surrogate.txt", oldString: "before", newString: "bad\uD800end" })),
          ),
        ),
        Effect.andThen((result) =>
          Effect.sync(() => {
            expect(result.status).toBe("completed")
            if (result.status !== "completed") return
            const files = result.metadata?.files as Array<{ patch: string }>
            expect(files[0]?.patch).toContain("+bad\uFFFDend")
          }),
        ),
      )
    }),
  )

  it.live("isolates returned metadata from permission hooks that mutate the preview diff", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "hook.txt")
      edit.onAssert = (input) => {
        const files = input.metadata?.files as Array<{ patch: string }> | undefined
        if (files?.[0]) files[0].patch = "mutated-by-hook"
      }
      return Effect.promise(() => fs.writeFile(target, "before\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            executeTool(registry, call({ path: "hook.txt", oldString: "before", newString: "after" })),
          ),
        ),
        Effect.andThen((result) =>
          Effect.sync(() => {
            expect(result.status).toBe("completed")
            if (result.status !== "completed") return
            const files = result.metadata?.files as Array<{ patch: string }>
            expect(files[0]?.patch).not.toBe("mutated-by-hook")
            expect(files[0]?.patch).toContain("+after")
          }),
        ),
      )
    }),
  )
})
