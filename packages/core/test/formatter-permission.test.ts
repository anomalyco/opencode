import fs from "fs/promises"
import path from "path"
import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { FileAccess } from "@opencode/core/file-access"
import { Flag } from "@opencode/core/flag"
import { Formatter } from "@opencode/core/formatter"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { AbsolutePath } from "@opencode/core/schema"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { Tool } from "@opencode/schema/tool"
import { hostEnvironmentLayer } from "./fixture/environment"
import { location } from "./fixture/location"
import { withTempDir } from "./fixture/tmpdir"
import { it } from "./lib/effect"
import { permissionLayer } from "./lib/permission"

const invocation: FileAccess.Invocation = {
  sessionID: Session.ID.make("ses_formatter_permission_test"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_formatter_permission_test"),
  id: Tool.CallID.make("call-formatter-permission-test"),
}

// One formatter command that appends to the file it formats, so a run leaves its mark on the file itself.
const append = [
  process.execPath,
  "-e",
  "require('fs').appendFileSync(process.argv.at(-1), 'formatted\\n')",
  "$FILE",
]

// Runs one `Formatter.file` call against a formatter the test registers, recording every permission
// request and settling it the way `assert` does.
const run = (assert: Permission.Interface["assert"]) =>
  withTempDir((tmp) =>
    Effect.gen(function* () {
      const file = path.join(tmp.path, "notes.md")
      yield* Effect.promise(() => fs.writeFile(file, ""))
      const requests: Permission.AssertInput[] = []
      const recorded = (input: Permission.AssertInput) =>
        Effect.sync(() => requests.push(input)).pipe(Effect.andThen(assert(input)))
      return yield* Effect.gen(function* () {
        const formatter = yield* Formatter.Service
        yield* formatter.transform((editor) =>
          editor.set({ name: "append", extensions: [".md"], enabled: Effect.succeed(append) }),
        )
        const access = yield* FileAccess.Service
        const target = yield* access.resolve({ path: "notes.md" })
        const formatted = yield* formatter.file(target, invocation)
        return {
          formatted,
          requests,
          content: yield* Effect.promise(() => fs.readFile(file, "utf8")),
        }
      }).pipe(
        Effect.scoped,
        Effect.provide(
          AppNodeBuilder.build(LayerNode.group([FileAccess.node, Formatter.node]), [
            Environment.node.replace(hostEnvironmentLayer),
            Environments.node.mock({}),
            Flag.node.replace(Flag.testLayer()),
            Location.node.replace(
              Layer.succeed(
                Location.Service,
                Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
              ),
            ),
            Permission.node.replace(permissionLayer({ assert: recorded })),
          ]),
        ),
      )
    }),
  )

describe("Formatter permission", () => {
  it.live("asks under the shell action and skips formatting when it is denied", () =>
    run(() => new Permission.BlockedError({ rules: [], permission: "shell", resources: ["*"] })).pipe(
      Effect.map((result) => {
        expect(result.requests).toHaveLength(1)
        const request = result.requests[0]
        expect(request?.action).toBe("shell")
        expect(request?.resources[0]).toContain("notes.md")
        expect(request?.sessionID).toBe(invocation.sessionID)
        expect(request?.source?.messageID).toBe(invocation.messageID)
        expect(request?.metadata).toMatchObject({ formatter: "append" })
        expect(result.formatted).toBe(false)
        expect(result.content).toBe("")
      }),
    ),
  )

  it.live("runs the formatter when the shell action is allowed", () =>
    run(() => Effect.void).pipe(
      Effect.map((result) => {
        expect(result.requests).toHaveLength(1)
        expect(result.requests[0]?.action).toBe("shell")
        expect(result.formatted).toBe(true)
        expect(result.content).toBe("formatted\n")
      }),
    ),
  )
})
