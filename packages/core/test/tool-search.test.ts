import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Effect, Layer } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Config } from "@opencode/core/config"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Environment } from "@opencode/core/environment/index"
import { FileSystem } from "@opencode/core/filesystem"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { FileAccess } from "@opencode/core/file-access"
import { Permission } from "@opencode/core/permission"
import { Ripgrep } from "@opencode/core/ripgrep"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { GlobTool } from "@opencode/core/tool/plugin/glob"
import { GrepTool } from "@opencode/core/tool/plugin/grep"
import { Tool } from "@opencode/core/tool"
import { location } from "./fixture/location"
import { tmpdir, tmpdirScoped, withTempDir } from "./fixture/tmpdir"
import { it } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { executeTool, registerToolPlugin, toolIdentity } from "./lib/tool"

const sessionID = Session.ID.make("ses_search_tool_test")
const searchToolsNode = makeLocationNode({
  name: "test/search-tool-plugins",
  layer: Layer.effectDiscard(Effect.all([registerToolPlugin(GlobTool.Plugin), registerToolPlugin(GrepTool.Plugin)])),
  deps: [
    Config.node,
    Environment.node,
    FileAccess.node,
    Flag.node,
    Location.node,
    Permission.node,
    Ripgrep.node,
    Tool.node,
  ],
})

const withTools = <A, E, R>(
  directory: string,
  body: (registry: Tool.Interface) => Effect.Effect<A, E, R>,
  assertions?: Permission.AssertInput[],
) =>
  Effect.gen(function* () {
    const registry = yield* Tool.Service
    return yield* body(registry)
  }).pipe(
    Effect.provide(
      AppNodeBuilder.build(LayerNode.group([Tool.node, searchToolsNode]), [
        Config.node.replace(Config.testLayer()),
        Location.node.replace(
          Layer.succeed(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make(directory) }))),
        ),
        Permission.node.replace(
          permissionLayer({
            assert: (input) =>
              Effect.sync(() => {
                assertions?.push(input)
              }),
          }),
        ),
      ]),
    ),
  )

const call = (name: "glob" | "grep", input: unknown) => ({
  sessionID,
  ...toolIdentity,
  call: { type: "tool-call" as const, id: `call-${name}`, name, input },
})

describe("search tools", () => {
  for (const name of ["glob", "grep"] as const) {
    it.live(`${name} distinguishes a malformed filename glob from an empty search`, () =>
      withTempDir((tmp) =>
        withTools(tmp.path, (registry) =>
          Effect.gen(function* () {
            yield* Effect.promise(() => Bun.write(path.join(tmp.path, "visible.ts"), "needle\n"))
            const search = (glob: string) =>
              executeTool(
                registry,
                call(name, name === "glob" ? { pattern: glob } : { pattern: "needle", include: glob }),
              )
            expect(yield* search("*.txt")).toMatchObject({ status: "completed", output: [] })
            expect(yield* search("[")).toMatchObject({
              status: "error",
              error: {
                type: "tool.execution",
                message: `Invalid glob in ${name === "glob" ? "pattern" : "include"} '[': unclosed character class; missing ']'`,
              },
            })
          }),
        ),
      ),
    )
  }

  for (const hidden of [undefined, false, true]) {
    for (const limit of hidden ? [10] : [1]) {
      it.live(`glob honors hidden=${hidden} before limit=${limit}`, () =>
        Effect.gen(function* () {
          const tmp = yield* tmpdirScoped()
          yield* Effect.promise(() =>
            Promise.all(
              ["src/visible.ts", ".hidden.ts", "src/.hidden.ts", ".hidden/nested.ts", ".git/config.ts"].map((file) =>
                Bun.write(path.join(tmp.path, file), "needle\n"),
              ),
            ),
          )
          yield* withTools(tmp.path, (registry) =>
            Effect.gen(function* () {
              const result = yield* executeTool(
                registry,
                call("glob", { pattern: "**/*.ts", limit, ...(hidden === undefined ? {} : { hidden }) }),
              )
              const expected = hidden
                ? [".hidden.ts", ".hidden/nested.ts", "src/.hidden.ts", "src/visible.ts"]
                : ["src/visible.ts"]

              expect(result.status).toBe("completed")
              expect(result.output).toHaveLength(expected.length)
              expect(result.output).toEqual(
                expect.arrayContaining(expected.map((file) => ({ path: path.normalize(file), type: "file" }))),
              )
              expect(result.metadata).toEqual({ count: expected.length, truncated: false })
              expect(result.content).toHaveLength(1)
              expect(result.content?.[0]?.type === "text" ? result.content[0].text.split("\n").sort() : []).toEqual(
                expected.map((file) => path.join(tmp.path, file)).sort(),
              )
            }),
          )
        }),
      )
    }
  }

  it.live("bounds omitted glob and grep limits", () =>
    withTempDir((tmp) =>
      Effect.gen(function* () {
        yield* Effect.promise(() =>
          Promise.all(
            Array.from({ length: FileSystem.DEFAULT_SEARCH_LIMIT + 1 }, (_, index) =>
              fs.writeFile(path.join(tmp.path, `${index}.txt`), "needle\n"),
            ),
          ),
        )
        yield* withTools(tmp.path, (registry) =>
          Effect.gen(function* () {
            const glob = yield* executeTool(registry, call("glob", { pattern: "*" }))
            const grep = yield* executeTool(registry, call("grep", { pattern: "needle" }))

            expect(glob.metadata).toEqual({ count: FileSystem.DEFAULT_SEARCH_LIMIT, truncated: true })
            expect(grep.metadata).toEqual({
              matches: FileSystem.DEFAULT_SEARCH_LIMIT,
              truncated: true,
              nextCursor: FileSystem.DEFAULT_SEARCH_LIMIT,
            })
            expect(glob.content).toHaveLength(1)
            expect(grep.content).toHaveLength(1)
            const globText = glob.content?.[0]?.type === "text" ? glob.content[0].text : ""
            const grepText = grep.content?.[0]?.type === "text" ? grep.content[0].text : ""
            expect(globText.split("\n")).toHaveLength(FileSystem.DEFAULT_SEARCH_LIMIT + 2)
            expect(globText).toEndWith(
              `(Results are truncated: showing first ${FileSystem.DEFAULT_SEARCH_LIMIT} results. Consider using a more specific path or pattern.)`,
            )
            expect(grepText).toStartWith(`Found ${FileSystem.DEFAULT_SEARCH_LIMIT} matches\n`)
            expect(grepText).toEndWith(
              `(Results are truncated: showing first ${FileSystem.DEFAULT_SEARCH_LIMIT} results. Continue with cursor ${FileSystem.DEFAULT_SEARCH_LIMIT} using the same search settings.)`,
            )
          }),
        )
      }),
    ),
  )

  it.live("rejects an empty grep pattern", () =>
    withTempDir((tmp) =>
      withTools(tmp.path, (registry) =>
        Effect.gen(function* () {
          expect(yield* executeTool(registry, call("grep", { pattern: "" }))).toEqual({
            status: "error",
            error: {
              type: "tool.execution",
              message:
                'Invalid arguments for tool "grep":\n- pattern: Pattern must not be empty\n\nArguments provided:\n{\n  "pattern": ""\n}\n\nUpdate the arguments and call the tool again.',
            },
          })
        }),
      ),
    ),
  )

  it.live("handles explicit grep file and directory paths", () =>
    withTempDir((tmp) =>
      Effect.promise(() =>
        Promise.all([
          fs.writeFile(path.join(tmp.path, "target.txt"), "needle\n"),
          fs.writeFile(path.join(tmp.path, "other.txt"), "needle\n"),
        ]),
      ).pipe(
        Effect.andThen(
          withTools(tmp.path, (registry) =>
            Effect.gen(function* () {
              const file = yield* executeTool(registry, call("grep", { path: "target.txt", pattern: "needle" }))
              expect(file).toMatchObject({
                status: "completed",
                output: [{ entry: { path: "target.txt" }, line: 1, text: "needle\n" }],
                metadata: { matches: 1, truncated: false },
              })

              const directory = yield* executeTool(registry, call("grep", { path: ".", pattern: "needle" }))
              expect(directory).toMatchObject({
                status: "completed",
                metadata: { matches: 2, truncated: false },
              })
              if (directory.status !== "completed") return
              expect(directory.output).toEqual(
                expect.arrayContaining([
                  expect.objectContaining({ entry: expect.objectContaining({ path: "target.txt" }) }),
                  expect.objectContaining({ entry: expect.objectContaining({ path: "other.txt" }) }),
                ]),
              )
            }),
          ),
        ),
      ),
    ),
  )

  it.live("continues byte-bounded grep pages without losing or repeating matches", () =>
    withTempDir((tmp) =>
      Effect.promise(() =>
        fs.writeFile(
          path.join(tmp.path, "matches.txt"),
          Array.from(
            { length: 120 },
            (_, index) => `needle-${String(index + 1).padStart(3, "0")} ${"x".repeat(1_950)}`,
          ).join("\n"),
        ),
      ).pipe(
        Effect.andThen(
          withTools(tmp.path, (registry) =>
            Effect.gen(function* () {
              const lines: number[] = []
              let cursor = 0
              let pageCount = 0
              while (true) {
                const result = yield* executeTool(
                  registry,
                  call("grep", {
                    path: "matches.txt",
                    pattern: "needle",
                    limit: 30,
                    cursor,
                  }),
                )
                expect(result.status).toBe("completed")
                if (result.status !== "completed") return

                const matches = result.output as Array<{ line: number }>
                const text = result.content?.map((item) => (item.type === "text" ? item.text : "")).join("\n") ?? ""
                expect(Buffer.byteLength(text)).toBeLessThanOrEqual(50 * 1024)
                expect(result.metadata?.matches).toBe(matches.length)
                if (pageCount === 0) {
                  expect(matches.length).toBeLessThan(30)
                  expect(text).toContain(`Continue with cursor ${matches.length}`)
                }
                lines.push(...matches.map((match) => match.line))

                const nextCursor = result.metadata?.nextCursor
                if (typeof nextCursor !== "number") {
                  expect(result.metadata?.truncated).toBe(false)
                  break
                }
                expect(result.metadata?.truncated).toBe(true)
                expect(matches.length).toBeGreaterThan(0)
                expect(nextCursor).toBe(cursor + matches.length)
                cursor = nextCursor
                pageCount++
                expect(pageCount).toBeLessThan(10)
              }

              expect(pageCount).toBeGreaterThan(1)
              expect(lines).toEqual(Array.from({ length: 120 }, (_, index) => index + 1))
            }),
          ),
        ),
      ),
    ),
  )

  it.live("reports no grep matches", () =>
    withTempDir((tmp) =>
      Effect.promise(() => fs.writeFile(path.join(tmp.path, "file.txt"), "haystack\n")).pipe(
        Effect.andThen(withTools(tmp.path, (registry) => executeTool(registry, call("grep", { pattern: "needle" })))),
        Effect.tap((result) =>
          Effect.sync(() => {
            expect(result).toMatchObject({
              status: "completed",
              content: [{ type: "text", text: "No matches found" }],
              metadata: { matches: 0, truncated: false },
            })
          }),
        ),
      ),
    ),
  )

  it.live("reports invalid grep regex details", () =>
    withTempDir((tmp) =>
      withTools(tmp.path, (registry) =>
        Effect.gen(function* () {
          const result = yield* executeTool(registry, call("grep", { pattern: "[" }))
          expect(result).toMatchObject({
            status: "error",
            error: { type: "tool.execution" },
          })
          if (result.status !== "error" || !result.error) return
          expect(result.error.message).toStartWith("Invalid regex pattern:")
          expect(result.error.message).toContain("unclosed character class")
        }),
      ),
    ),
  )

  for (const [pattern, detail] of [
    ["foo\\nbar", 'the literal "\\n" is not allowed in a regex'],
    ["a{1000}{1000}{1000}", "exceeds size limit"],
  ] as const) {
    it.live(`reports grep patterns ripgrep refuses to build: ${pattern}`, () =>
      withTempDir((tmp) =>
        Effect.promise(() => fs.writeFile(path.join(tmp.path, "file.txt"), "foo\nbar\n")).pipe(
          Effect.andThen(withTools(tmp.path, (registry) => executeTool(registry, call("grep", { pattern })))),
          Effect.tap((result) =>
            Effect.sync(() => {
              expect(result).toMatchObject({ status: "error", error: { type: "tool.execution" } })
              if (result.status !== "error" || !result.error) return
              expect(result.error.message).toStartWith("Invalid regex pattern:")
              expect(result.error.message).toContain(detail)
            }),
          ),
        ),
      ),
    )
  }

  it.live("requires external_directory approval for external grep files and directories", () =>
    Effect.acquireUseRelease(
      Effect.promise(() => Promise.all([tmpdir(), tmpdir()])),
      ([active, outside]) => {
        const assertions: Permission.AssertInput[] = []
        return Effect.promise(() => fs.writeFile(path.join(outside.path, "outside.txt"), "needle\n")).pipe(
          Effect.andThen(
            withTools(
              active.path,
              (registry) =>
                Effect.gen(function* () {
                  const directory = yield* executeTool(
                    registry,
                    call("grep", { path: outside.path, pattern: "needle" }),
                  )
                  const file = yield* executeTool(
                    registry,
                    call("grep", { path: path.join(outside.path, "outside.txt"), pattern: "needle" }),
                  )
                  expect(directory.status).toBe("completed")
                  expect(file.status).toBe("completed")
                }),
              assertions,
            ),
          ),
          Effect.tap(() =>
            Effect.sync(() => {
              expect(assertions.map((input) => input.action)).toEqual([
                "external_directory",
                "grep",
                "external_directory",
                "grep",
              ])
              expect(assertions[0]?.resources).toEqual([path.join(outside.path, "*").replaceAll("\\", "/")])
              expect(assertions[2]?.resources).toEqual([path.join(outside.path, "*").replaceAll("\\", "/")])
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

  for (const name of ["glob", "grep"] as const) {
    it.live(`${name} reports a missing search path`, () =>
      withTempDir((tmp) =>
        withTools(tmp.path, (registry) =>
          Effect.gen(function* () {
            const result = yield* executeTool(
              registry,
              call(name, { path: "missing", pattern: name === "glob" ? "*" : "needle" }),
            )
            expect(result).toEqual({
              status: "error",
              error: { type: "tool.execution", message: "Search path does not exist: missing" },
            })
          }),
        ),
      ),
    )
  }

  it.live("glob treats null and undefined as literal directory names", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const dirs = ["null", "undefined"]
      yield* Effect.promise(() => Promise.all(dirs.map((dir) => Bun.write(path.join(tmp.path, dir, "file.txt"), ""))))
      yield* withTools(tmp.path, (registry) =>
        Effect.gen(function* () {
          for (const dir of dirs) {
            const result = yield* executeTool(registry, call("glob", { path: dir, pattern: "**/*.txt" }))
            expect(result.output).toEqual([{ path: path.join(dir, "file.txt"), type: "file" }])
          }
        }),
      )
    }),
  )

  it.live("reports a file used as the glob search path", () =>
    withTempDir((tmp) =>
      Effect.promise(() => fs.writeFile(path.join(tmp.path, "file.txt"), "content\n")).pipe(
        Effect.andThen(
          withTools(tmp.path, (registry) => executeTool(registry, call("glob", { path: "file.txt", pattern: "*" }))),
        ),
        Effect.tap((result) =>
          Effect.sync(() => {
            expect(result).toEqual({
              status: "error",
              error: { type: "tool.execution", message: "Search path is not a directory: file.txt" },
            })
          }),
        ),
      ),
    ),
  )

  it.live("requires external_directory approval for an explicit external glob path", () =>
    Effect.acquireUseRelease(
      Effect.promise(() => Promise.all([tmpdir(), tmpdir()])),
      ([active, outside]) => {
        const assertions: Permission.AssertInput[] = []
        return Effect.promise(() => fs.writeFile(path.join(outside.path, "outside.txt"), "outside\n")).pipe(
          Effect.andThen(
            withTools(
              active.path,
              (registry) => executeTool(registry, call("glob", { path: outside.path, pattern: "*.txt" })),
              assertions,
            ),
          ),
          Effect.tap((result) =>
            Effect.sync(() => {
              expect(result.status).toBe("completed")
              expect(assertions.map((input) => input.action)).toEqual(["external_directory", "glob"])
              expect(assertions[0]?.resources).toEqual([path.join(outside.path, "*").replaceAll("\\", "/")])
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

  it.live("globs through an in-location external symlink without external approval", () =>
    Effect.acquireUseRelease(
      Effect.promise(() => Promise.all([tmpdir(), tmpdir()])),
      ([active, outside]) => {
        if (process.platform === "win32") return Effect.void
        const assertions: Permission.AssertInput[] = []
        return Effect.promise(async () => {
          await fs.writeFile(path.join(outside.path, "outside.txt"), "outside\n")
          await fs.symlink(outside.path, path.join(active.path, "linked"))
        }).pipe(
          Effect.andThen(
            withTools(
              active.path,
              (registry) => executeTool(registry, call("glob", { path: "linked", pattern: "*.txt" })),
              assertions,
            ),
          ),
          Effect.tap((result) =>
            Effect.sync(() => {
              expect(result.status).toBe("completed")
              expect(assertions.map((input) => input.action)).toEqual(["glob"])
              expect(result).toMatchObject({
                output: [{ path: path.join("linked", "outside.txt"), type: "file" }],
                content: [{ type: "text", text: path.join(active.path, "linked", "outside.txt") }],
              })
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
})
