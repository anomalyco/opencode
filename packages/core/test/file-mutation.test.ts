import fs from "fs/promises"
import path from "path"
import { describe, expect } from "bun:test"
import { Deferred, Effect, Fiber, Layer } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FileMutation } from "@opencode/core/file-mutation"
import { Environment } from "@opencode/core/environment/index"
import { Location } from "@opencode/core/location"
import { FileAccess } from "@opencode/core/file-access"
import { Permission } from "@opencode/core/permission"
import { AbsolutePath } from "@opencode/core/schema"
import { type EnvironmentFilesTransform, transformEnvironmentFiles } from "./fixture/environment"
import { location } from "./fixture/location"
import { withTempDir } from "./fixture/tmpdir"
import { it } from "./lib/effect"
import { permissionLayer } from "./lib/permission"

function mutationLayer(directory: string, transformFiles: EnvironmentFilesTransform = () => ({})) {
  const activeLocation = Layer.succeed(
    Location.Service,
    Location.Service.of(location({ directory: AbsolutePath.make(directory) })),
  )
  return AppNodeBuilder.build(LayerNode.group([FileAccess.node, FileMutation.node]), [
    Location.node.replace(activeLocation),
    Permission.node.replace(permissionLayer()),
    Environment.node.replace(transformEnvironmentFiles(transformFiles)),
  ])
}

function provide(directory: string, transformFiles: EnvironmentFilesTransform = () => ({})) {
  return Effect.provide(mutationLayer(directory, transformFiles))
}

function provideWithMemoMap(directory: string, memoMap: Layer.MemoMap) {
  const layer = mutationLayer(directory)
  return <A, E>(effect: Effect.Effect<A, E, FileAccess.Service | FileMutation.Service>) =>
    Effect.scoped(
      Effect.gen(function* () {
        const context = yield* Layer.buildWithMemoMap(layer, memoMap, yield* Effect.scope)
        return yield* Effect.provide(effect, context)
      }),
    )
}

describe("FileMutation", () => {
  it.live("writes an existing internal file and returns a stable result", () =>
    withTempDir(({ path: directory }) =>
      Effect.gen(function* () {
        const targetPath = path.join(directory, "hello.txt")
        yield* Effect.promise(() => fs.writeFile(targetPath, "before"))
        const access = yield* FileAccess.Service
        const target = yield* access.resolve({ path: "hello.txt" })

        expect(yield* (yield* FileMutation.Service).write({ target, content: "after" })).toEqual({
          operation: "write",
          target: target.absolute,
          resource: "hello.txt",
          existed: true,
        })
        expect(yield* Effect.promise(() => fs.readFile(targetPath, "utf8"))).toBe("after")
      }).pipe(provide(directory)),
    ),
  )

  it.live("writes a prospective internal file and creates parent directories", () =>
    withTempDir(({ path: directory }) =>
      Effect.gen(function* () {
        const access = yield* FileAccess.Service
        const target = yield* access.resolve({
          path: path.join("src", "nested", "hello.txt"),
        })
        const result = yield* (yield* FileMutation.Service).write({ target, content: "hello" })

        expect(result).toEqual({
          operation: "write",
          target: target.absolute,
          resource: "src/nested/hello.txt",
          existed: false,
        })
        expect(yield* Effect.promise(() => fs.readFile(target.absolute, "utf8"))).toBe("hello")
      }).pipe(provide(directory)),
    ),
  )

  it.live("appends bytes to a file, creating it when missing", () =>
    withTempDir(({ path: directory }) =>
      Effect.gen(function* () {
        const access = yield* FileAccess.Service
        const files = yield* FileMutation.Service
        const target = yield* access.resolve({ path: "log.txt" })

        expect(yield* files.append({ target, content: "one\n" })).toMatchObject({ existed: false })
        expect(yield* files.append({ target, content: new Uint8Array([0xff, 0x0a]) })).toMatchObject({ existed: true })
        expect([...(yield* Effect.promise(() => fs.readFile(target.absolute)))]).toEqual([
          ...Buffer.from("one\n"),
          0xff,
          0x0a,
        ])
      }).pipe(provide(directory)),
    ),
  )

  it.live("preserves exactly one BOM for text writes and normalizes created text", () =>
    withTempDir(({ path: directory }) =>
      Effect.gen(function* () {
        const preservedPath = path.join(directory, "preserved.txt")
        yield* Effect.promise(() => fs.writeFile(preservedPath, "\uFEFFbefore"))
        const access = yield* FileAccess.Service
        const preserved = yield* access.resolve({ path: "preserved.txt" })
        const created = yield* access.resolve({ path: "created.txt" })
        const files = yield* FileMutation.Service

        yield* files.writeTextPreservingBom({ target: preserved, content: "\uFEFFafter" })
        yield* files.writeTextPreservingBom({ target: created, content: "\uFEFF\uFEFF\uFEFFcreated" })

        expect(yield* Effect.promise(() => fs.readFile(preservedPath, "utf8"))).toBe("\uFEFFafter")
        expect(yield* Effect.promise(() => fs.readFile(created.absolute, "utf8"))).toBe("\uFEFFcreated")
      }).pipe(provide(directory)),
    ),
  )

  it.live("adds a BOM to a new PowerShell script with non-ASCII text", () =>
    withTempDir(({ path: directory }) =>
      Effect.gen(function* () {
        const keptPath = path.join(directory, "kept.ps1")
        yield* Effect.promise(() => fs.writeFile(keptPath, "Write-Output 'before'"))
        const access = yield* FileAccess.Service
        const files = yield* FileMutation.Service
        const write = Effect.fn(function* (file: string, content: string) {
          yield* files.writeTextPreservingBom({ target: yield* access.resolve({ path: file }), content })
        })

        yield* write("hello.ps1", "Write-Output 'café'")
        yield* write("module.psm1", "# naïve")
        yield* write("ascii.ps1", "Write-Output 'cafe'")
        yield* write("notes.txt", "café")
        yield* write("kept.ps1", "Write-Output 'café'")

        const bytes = (file: string) => Effect.promise(() => fs.readFile(path.join(directory, file)))
        expect([...(yield* bytes("hello.ps1")).subarray(0, 3)]).toEqual([0xef, 0xbb, 0xbf])
        expect([...(yield* bytes("module.psm1")).subarray(0, 3)]).toEqual([0xef, 0xbb, 0xbf])
        expect((yield* bytes("ascii.ps1"))[0]).toBe(0x57)
        expect((yield* bytes("notes.txt"))[0]).toBe(0x63)
        expect((yield* bytes("kept.ps1"))[0]).toBe(0x57)
      }).pipe(provide(directory)),
    ),
  )

  it.live("writes an explicitly resolved external target", () =>
    withTempDir(({ path: directory }) =>
      withTempDir(({ path: outside }) =>
        Effect.gen(function* () {
          const targetPath = path.join(outside, "external.txt")
          const access = yield* FileAccess.Service
          const target = yield* access.resolve({ path: targetPath })
          const result = yield* (yield* FileMutation.Service).write({ target, content: "external" })

          expect(result).toEqual({
            operation: "write",
            target: target.absolute,
            resource: target.resource,
            existed: false,
          })
          expect(yield* Effect.promise(() => fs.readFile(targetPath, "utf8"))).toBe("external")
        }).pipe(provide(directory)),
      ),
    ),
  )

  it.live("serializes concurrent writes to the same absolute target", () =>
    withTempDir(({ path: directory }) =>
      Effect.gen(function* () {
        const targetPath = path.join(directory, "shared.txt")
        yield* Effect.promise(() => fs.writeFile(targetPath, "initial"))
        const firstStarted = yield* Deferred.make<void>()
        const releaseFirst = yield* Deferred.make<void>()
        const secondStarted = yield* Deferred.make<void>()
        let writes = 0
        const filesystem = instrumentWrites((write) =>
          Effect.gen(function* () {
            writes++
            if (writes === 1) {
              yield* Deferred.succeed(firstStarted, undefined)
              yield* Deferred.await(releaseFirst)
            } else {
              yield* Deferred.succeed(secondStarted, undefined)
            }
            yield* write
          }),
        )

        yield* Effect.gen(function* () {
          const access = yield* FileAccess.Service
          const files = yield* FileMutation.Service
          const firstPlan = yield* access.resolve({ path: "shared.txt" })
          const secondPlan = yield* access.resolve({ path: "shared.txt" })
          const first = yield* files.write({ target: firstPlan, content: "first" }).pipe(Effect.forkChild)
          yield* Deferred.await(firstStarted)
          const second = yield* files.write({ target: secondPlan, content: "second" }).pipe(Effect.forkChild)
          yield* Effect.yieldNow
          expect(yield* Deferred.isDone(secondStarted)).toBe(false)

          yield* Deferred.succeed(releaseFirst, undefined)
          yield* Deferred.await(secondStarted)
          yield* Fiber.join(first)
          yield* Fiber.join(second)
          expect(yield* Effect.promise(() => fs.readFile(targetPath, "utf8"))).toBe("second")
        }).pipe(provide(directory, filesystem))
      }),
    ),
  )

  it.live("shares transaction locks across Location service instances on the same host", () =>
    withTempDir(({ path: directory }) =>
      Effect.gen(function* () {
        const memoMap = yield* Layer.makeMemoMap
        const firstStarted = yield* Deferred.make<void>()
        const releaseFirst = yield* Deferred.make<void>()
        const secondStarted = yield* Deferred.make<void>()
        const target = path.join(directory, "shared.txt")
        const first = yield* Effect.gen(function* () {
          const files = yield* FileMutation.Service
          yield* files.withLock([target])(
            Deferred.succeed(firstStarted, undefined).pipe(Effect.andThen(Deferred.await(releaseFirst))),
          )
        }).pipe(provideWithMemoMap(directory, memoMap), Effect.forkChild)
        yield* Deferred.await(firstStarted)
        const second = yield* Effect.gen(function* () {
          const files = yield* FileMutation.Service
          yield* files.withLock([target])(Deferred.succeed(secondStarted, undefined))
        }).pipe(provideWithMemoMap(directory, memoMap), Effect.forkChild)
        yield* Effect.yieldNow
        expect(yield* Deferred.isDone(secondStarted)).toBe(false)

        yield* Deferred.succeed(releaseFirst, undefined)
        yield* Deferred.await(secondStarted)
        yield* Fiber.join(first)
        yield* Fiber.join(second)
      }),
    ),
  )

  it.live("isolates transaction locks across separate hosts", () =>
    withTempDir(({ path: directory }) =>
      Effect.gen(function* () {
        const firstStarted = yield* Deferred.make<void>()
        const releaseFirst = yield* Deferred.make<void>()
        const secondFinished = yield* Deferred.make<void>()
        const target = path.join(directory, "shared.txt")
        const first = yield* Effect.gen(function* () {
          const files = yield* FileMutation.Service
          yield* files.withLock([target])(
            Deferred.succeed(firstStarted, undefined).pipe(Effect.andThen(Deferred.await(releaseFirst))),
          )
        }).pipe(provide(directory), Effect.forkChild)
        yield* Deferred.await(firstStarted)
        const second = yield* Effect.gen(function* () {
          const files = yield* FileMutation.Service
          yield* files.withLock([target])(Deferred.succeed(secondFinished, undefined))
        }).pipe(provide(directory), Effect.forkChild)
        yield* Deferred.await(secondFinished)

        yield* Deferred.succeed(releaseFirst, undefined)
        yield* Fiber.join(first)
        yield* Fiber.join(second)
      }),
    ),
  )

  it.live("allows distinct absolute targets to proceed independently", () =>
    withTempDir(({ path: directory }) =>
      Effect.gen(function* () {
        const firstStarted = yield* Deferred.make<void>()
        const releaseFirst = yield* Deferred.make<void>()
        const secondFinished = yield* Deferred.make<void>()
        const secondPath = path.join(directory, "second.txt")
        let writes = 0
        const filesystem = instrumentWrites((write) =>
          ++writes === 1
            ? Deferred.succeed(firstStarted, undefined).pipe(
                Effect.andThen(Deferred.await(releaseFirst)),
                Effect.andThen(write),
              )
            : write.pipe(Effect.andThen(Deferred.succeed(secondFinished, undefined))),
        )

        yield* Effect.gen(function* () {
          const access = yield* FileAccess.Service
          const files = yield* FileMutation.Service
          const firstPlan = yield* access.resolve({ path: "first.txt" })
          const secondPlan = yield* access.resolve({ path: "second.txt" })
          const first = yield* files.write({ target: firstPlan, content: "first" }).pipe(Effect.forkChild)
          yield* Deferred.await(firstStarted)
          const second = yield* files.write({ target: secondPlan, content: "second" }).pipe(Effect.forkChild)
          yield* Deferred.await(secondFinished)
          expect(yield* Effect.promise(() => fs.readFile(secondPath, "utf8"))).toBe("second")

          yield* Deferred.succeed(releaseFirst, undefined)
          yield* Fiber.join(first)
          yield* Fiber.join(second)
        }).pipe(provide(directory, filesystem))
      }),
    ),
  )
})

function instrumentWrites(
  run: <E>(write: Effect.Effect<void, E>, target: string) => Effect.Effect<void, E>,
): EnvironmentFilesTransform {
  return (files) => ({ write: (target, content) => run(files.write(target, content), target) })
}
