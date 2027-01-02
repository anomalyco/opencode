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
    checks: Permission.AssertInput[]
    writes: string[]
    reads: number
    denyAction?: string
    readAllowed: boolean
    afterRead: () => Effect.Effect<void>
    onAssert?: (input: Permission.AssertInput) => void
    formatFile: (target: string) => Effect.Effect<boolean>
  } = {
    assertions: [],
    checks: [],
    writes: [],
    reads: 0,
    readAllowed: true,
    afterRead: () => Effect.void,
    formatFile: () => Effect.succeed(false),
  }

  const denied = (input: Permission.AssertInput) =>
    input.action === fixture.denyAction
      ? Effect.fail(
          new Permission.BlockedError({
            rules: [],
            permission: input.action,
            resources: input.resources,
          }),
        )
      : Effect.void
  const permission = permissionLayer({
    allows: (input) => Effect.succeed(input.action === "read" && fixture.readAllowed),
    assertNotDenied: (input) => Effect.sync(() => fixture.checks.push(input)).pipe(Effect.andThen(denied(input))),
    assert: (input) =>
      Effect.sync(() => {
        fixture.assertions.push(input)
        fixture.onAssert?.(input)
      }).pipe(Effect.andThen(denied(input))),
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

const it = testEffect(Layer.succeed(Flag.Overrides, "-full_codemode"))

describe("EditTool", () => {
  it.live("registers and replaces relative exact text through FileMutation once", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "hello.txt")
      return Effect.promise(() => fs.writeFile(target, "before\nrest\n")).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              const direct = { tools: { direct: new Set(["edit"]) } }
              expect(yield* toolDefinitions(registry, undefined, direct)).toMatchObject([
                { name: "edit", outputSchema: { type: "string" } },
                { name: "execute" },
              ])
              expect(
                (yield* toolDefinitions(registry, [{ action: "edit", resource: "*", effect: "deny" }], direct)).map(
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
              expect(edit.assertions.map((input) => input.action)).toEqual(["edit"])
              expect(edit.checks.map((input) => input.action)).toEqual(["edit"])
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
                  message: "No changes to apply to matches.txt: oldString and newString are identical.",
                },
              })
              expect(
                yield* executeTool(registry, call({ path: "matches.txt", oldString: "", newString: "after" })),
              ).toEqual({
                status: "error",
                error: {
                  type: "tool.execution",
                  message: "oldString must not be empty in matches.txt. Use write to create or overwrite a file.",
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
                    "Found 2 matches for oldString in matches.txt, but expected exactly one. Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence.\n\nMatches:\n1: same same (2 matches)",
                },
              })
              // Missing and ambiguous edits have no diff to approve, so they never ask.
              expect(edit.assertions.map((input) => input.action)).toEqual([])
              expect(edit.checks.map((input) => input.action)).toEqual(["edit", "edit"])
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
              error: {
                type: "tool.execution",
                message: `${missed}\n\nThe closest lines in the file:\n5:   return value + 1`,
              },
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

  it.live("centers long miss hints on the first differing line and caps multi-match snippets", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const longLines = Array.from({ length: 20 }, (_, i) => `const item${i + 1} = ${i + 1}`)
      const longTarget = path.join(tmp.path, "long.ts")
      const manyTarget = path.join(tmp.path, "many.ts")
      const crlfTarget = path.join(tmp.path, "crlf.ts")
      const manyLines = Array.from({ length: 7 }, (_, i) => `  const dup = ${i + 1} // marker`)
      return Effect.promise(async () => {
        await fs.writeFile(longTarget, `${longLines.join("\n")}\n`)
        await fs.writeFile(manyTarget, `${manyLines.join("\n")}\n`)
        await fs.writeFile(crlfTarget, "first\r\n  const a = 1 // hit\r\nmiddle\r\n  const b = 2 // hit\r\n")
      }).pipe(
        Effect.andThen(
          withTool(tmp.path, edit, (registry) =>
            Effect.gen(function* () {
              const wrong = longLines.map((line, i) => (i === 15 ? "const item16 = 999" : line)).join("\n")
              const longRes = yield* executeTool(registry, call({ path: "long.ts", oldString: wrong, newString: "x" }))
              expect(longRes.status).toBe("error")
              expect(longRes.error?.message).toContain("16: const item16 = 16")
              expect(longRes.error?.message).not.toContain("1: const item1 = 1")

              const twoLine = yield* executeTool(
                registry,
                call({ path: "long.ts", oldString: "const item10 = 100\nconst item11 = 110", newString: "x" }),
              )
              expect(twoLine.status).toBe("error")
              expect(twoLine.error?.message).toContain("10: const item10 = 10\n11: const item11 = 11")

              const manyRes = yield* executeTool(
                registry,
                call({ path: "many.ts", oldString: "marker", newString: "done" }),
              )
              expect(manyRes).toEqual({
                status: "error",
                error: {
                  type: "tool.execution",
                  message: [
                    "Found 7 matches for oldString in many.ts, but expected exactly one. Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence.",
                    "",
                    "Matches:",
                    "1: const dup = 1 // marker",
                    "2: const dup = 2 // marker",
                    "3: const dup = 3 // marker",
                    "4: const dup = 4 // marker",
                    "5: const dup = 5 // marker",
                    "... and 2 more lines",
                  ].join("\n"),
                },
              })

              const crlfRes = yield* executeTool(
                registry,
                call({ path: "crlf.ts", oldString: "hit", newString: "done" }),
              )
              expect(crlfRes).toEqual({
                status: "error",
                error: {
                  type: "tool.execution",
                  message: [
                    "Found 2 matches for oldString in crlf.ts, but expected exactly one. Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence.",
                    "",
                    "Matches:",
                    "2: const a = 1 // hit",
                    "4: const b = 2 // hit",
                  ].join("\n"),
                },
              })

              const leadingNewlineRes = yield* executeTool(
                registry,
                call({ path: "crlf.ts", oldString: "\n  const ", newString: "\n  let " }),
              )
              expect(leadingNewlineRes.status).toBe("error")
              expect(leadingNewlineRes.error?.message).toContain(
                "Matches:\n2: const a = 1 // hit\n4: const b = 2 // hit",
              )

              const endingsOnlyRes = yield* executeTool(
                registry,
                call({ path: "crlf.ts", oldString: "\r\n", newString: "\n" }),
              )
              expect(endingsOnlyRes.status).toBe("error")
              expect(endingsOnlyRes.error?.message).toContain(
                "Matches:\n1: first\n2: const a = 1 // hit\n3: middle\n4: const b = 2 // hit",
              )

              edit.readAllowed = false
              const hiddenMany = yield* executeTool(
                registry,
                call({ path: "many.ts", oldString: "marker", newString: "done" }),
              )
              expect(hiddenMany).toEqual({
                status: "error",
                error: {
                  type: "tool.execution",
                  message:
                    "Found 7 matches for oldString in many.ts, but expected exactly one. Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence.",
                },
              })
              const hiddenShort = yield* executeTool(
                registry,
                call({ path: "long.ts", oldString: "const item10 = 100", newString: "x" }),
              )
              expect(hiddenShort).toEqual({
                status: "error",
                error: {
                  type: "tool.execution",
                  message:
                    "Could not find oldString in long.ts. It must match exactly, including whitespace and indentation.",
                },
              })
            }),
          ),
        ),
      )
    }),
  )

  it.live("names leading-whitespace offsets and first-diff positions when oldString differs only in whitespace", () =>
    withTempDir((tmp) => {
      const edit = makeEditFixture()
      const target = path.join(tmp.path, "indent.c")
      const miss = (oldString: string, newString = "replacement") =>
        withTool(tmp.path, edit, (registry) => executeTool(registry, call({ path: "indent.c", oldString, newString })))
      const missed =
        "Could not find oldString in indent.c. It must match exactly, including whitespace and indentation."
      const content = ["int compute(int x) {", "  int y = x + 1;", "", "  return y * 2;", "}", ""].join("\r\n")
      return Effect.promise(() => fs.writeFile(target, content)).pipe(
        Effect.andThen(
          Effect.gen(function* () {
            // Uniform +1 extra leading space across lines (including blank line inside a CRLF file).
            expect(yield* miss("   int y = x + 1;\n\n   return y * 2;")).toEqual({
              status: "error",
              error: {
                type: "tool.execution",
                message: [
                  missed,
                  "",
                  "Leading indentation differs on every line: oldString has 1 extra leading space per line (first difference at line 2, col 3: oldString starts with 3 spaces, file starts with 2 spaces).",
                  "",
                  "The closest lines in the file:",
                  "2:   int y = x + 1;",
                  "3: ",
                  "4:   return y * 2;",
                ].join("\n"),
              },
            })

            // Uniform -2 fewer leading spaces per line.
            expect(yield* miss("int y = x + 1;\n\nreturn y * 2;")).toEqual({
              status: "error",
              error: {
                type: "tool.execution",
                message: [
                  missed,
                  "",
                  "Leading indentation differs on every line: oldString has 2 fewer leading spaces per line (first difference at line 2, col 1: oldString starts with no indentation, file starts with 2 spaces).",
                  "",
                  "The closest lines in the file:",
                  "2:   int y = x + 1;",
                  "3: ",
                  "4:   return y * 2;",
                ].join("\n"),
              },
            })

            // Tabs vs spaces pure indentation mismatch.
            expect(yield* miss("\tint y = x + 1;\n\n\treturn y * 2;")).toEqual({
              status: "error",
              error: {
                type: "tool.execution",
                message: [
                  missed,
                  "",
                  "Indentation mismatch at line 2, col 1: oldString starts with 1 tab, file starts with 2 spaces.",
                  "",
                  "The closest lines in the file:",
                  "2:   int y = x + 1;",
                  "3: ",
                  "4:   return y * 2;",
                ].join("\n"),
              },
            })

            // Non-uniform leading indentation mismatch across lines.
            expect(yield* miss("   int y = x + 1;\n\n    return y * 2;")).toEqual({
              status: "error",
              error: {
                type: "tool.execution",
                message: [
                  missed,
                  "",
                  "Indentation mismatch at line 2, col 3: oldString starts with 3 spaces, file starts with 2 spaces.",
                  "",
                  "The closest lines in the file:",
                  "2:   int y = x + 1;",
                  "3: ",
                  "4:   return y * 2;",
                ].join("\n"),
              },
            })

            // Internal whitespace mismatch (extra space inside a line).
            expect(yield* miss("  int  y = x + 1;\n\n  return y * 2;")).toEqual({
              status: "error",
              error: {
                type: "tool.execution",
                message: [
                  missed,
                  "",
                  'Whitespace mismatch at line 2, col 7: oldString has " ", file has "y".',
                  "",
                  "The closest lines in the file:",
                  "2:   int y = x + 1;",
                  "3: ",
                  "4:   return y * 2;",
                ].join("\n"),
              },
            })

            // Read-permission gate still suppresses the entire hint including whitespace diagnostics.
            edit.readAllowed = false
            expect(yield* miss("   int y = x + 1;\n\n   return y * 2;")).toEqual({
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
