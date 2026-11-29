import fsSync from "fs"
import fs from "fs/promises"
import path from "path"
import { describe, expect } from "bun:test"
import { Context, Deferred, Effect, Fiber, Layer } from "effect"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { FileMutation } from "@opencode/core/file-mutation"
import { FileWrite } from "@opencode/core/file-write"
import { Formatter } from "@opencode/core/formatter"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { AbsolutePath } from "@opencode/core/schema"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { Tool } from "@opencode/schema/tool"
import { Node } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { type EnvironmentFilesTransform, transformEnvironmentFiles } from "./fixture/environment"
import { location } from "./fixture/location"
import { withTempDir } from "./fixture/tmpdir"
import { it } from "./lib/effect"
import { permissionLayer } from "./lib/permission"

const invocation: FileAccess.Invocation = {
  sessionID: Session.ID.make("ses_file_write_test"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_file_write_test"),
  id: Tool.CallID.make("call-file-write"),
}

const writeLayer = (
  directory: string,
  assert: Permission.Interface["assert"],
  transformFiles: EnvironmentFilesTransform = () => ({}),
) =>
  LayerNode.compile(LayerNode.group([FileAccess.node, FileMutation.node, FileWrite.node]), {
    shared: Node.tags.values.global,
    replacements: [
      Environment.node.replace(transformEnvironmentFiles(transformFiles)),
      Location.node.replace(
        Layer.succeed(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make(directory) }))),
      ),
      Permission.node.replace(permissionLayer({ assert })),
      Formatter.node.replace(Layer.mock(Formatter.Service, { file: () => Effect.succeed(false) })),
    ],
  })

// Reach approval synchronously in the unlocked case, rather than depending on filesystem promise timing.
const synchronousReads: EnvironmentFilesTransform = () => ({
  read: (target, range) =>
    Effect.sync(() => {
      const bytes = fsSync.readFileSync(target)
      const stat = fsSync.statSync(target)
      const offset = range?.offset ?? 0
      return {
        info: { type: "file" as const, size: stat.size, mtimeMs: stat.mtimeMs },
        bytes: range ? bytes.subarray(offset, offset + range.length) : bytes,
      }
    }),
})

describe("FileWrite", () => {
  it.live("serializes approvals across Locations and releases the lock on interruption", () =>
    withTempDir(({ path: directory }) =>
      Effect.scoped(
        Effect.gen(function* () {
          const target = path.join(directory, "shared.txt")
          yield* Effect.promise(() => fs.writeFile(target, "before"))
          const firstApproval = yield* Deferred.make<void>()
          const secondApproval = yield* Deferred.make<void>()
          const holdFirst = yield* Deferred.make<void>()
          const assertions: Permission.AssertInput[] = []
          const memoMap = yield* Layer.makeMemoMap
          const scope = yield* Effect.scope
          const firstContext = yield* Layer.buildWithMemoMap(
            writeLayer(directory, (input) =>
              Effect.sync(() => assertions.push(input)).pipe(
                Effect.andThen(Deferred.succeed(firstApproval, undefined)),
                Effect.andThen(Deferred.await(holdFirst)),
              ),
            ),
            memoMap,
            scope,
          )
          const secondContext = yield* Layer.buildWithMemoMap(
            writeLayer(
              directory,
              (input) =>
                Effect.sync(() => assertions.push(input)).pipe(
                  Effect.andThen(Deferred.succeed(secondApproval, undefined)),
                ),
              synchronousReads,
            ),
            memoMap,
            scope,
          )
          const firstWrite = Context.get(firstContext, FileWrite.Service)
          const secondWrite = Context.get(secondContext, FileWrite.Service)

          const first = yield* firstWrite.write({ path: "shared.txt", content: "first" }, invocation).pipe(
            Effect.forkScoped,
          )
          yield* Deferred.await(firstApproval)
          const second = yield* secondWrite.write({ path: "shared.txt", content: "second" }, invocation).pipe(
            Effect.forkScoped,
          )
          yield* Effect.yieldNow
          expect(yield* Deferred.isDone(secondApproval)).toBe(false)

          yield* Fiber.interrupt(first)
          yield* Deferred.await(secondApproval)
          yield* Fiber.join(second)
          expect(assertions).toHaveLength(2)
          expect(assertions[1]?.metadata).toMatchObject({
            files: [{ file: "shared.txt", patch: expect.stringMatching(/-before[\s\S]*\+second/) }],
          })
          expect(yield* Effect.promise(() => fs.readFile(target, "utf8"))).toBe("second")
        }),
      ),
    ),
  )
})
