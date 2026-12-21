import { describe, expect } from "bun:test"
import path from "path"
import { Effect } from "effect"
import { Bus } from "@opencode/core/bus"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { Database } from "@opencode/core/database/database"
import { Job } from "@opencode/core/job"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionProjector } from "@opencode/core/session/projector"
import { AbsolutePath } from "@opencode/core/schema"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { initGit } from "./fixture/git"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      CodeModeRepl.node,
      Job.node,
      SessionProjector.node,
      SessionInbox.node,
      Session.node,
      LocationServiceMap.node,
    ]),
    [
      Bus.node.replace(Bus.configured({ persist: true })),
      Global.node.replace(tempGlobalLayer),
      SessionExecution.node.replace(SessionExecution.noopLayer),
      offlineModels,
    ],
  ),
)

describe("Session.restart", () => {
  it.live("rewinds the last input and re-admits it", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const directory = path.join(tmp.path, "project")
      yield* Effect.promise(() => initGit(directory))

      const session = yield* Session.Service
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const created = yield* session.create({ location: { directory: AbsolutePath.make(directory) } })
      const first = yield* session.prompt({ sessionID: created.id, text: "Restart me", resume: false })
      yield* SessionInbox.promote(database.db, bus, created.id, "steer")
      expect(yield* session.context(created.id)).toMatchObject([{ type: "user", text: "Restart me" }])

      const restarted = yield* session.restart({ sessionID: created.id, files: false })
      expect(restarted.restarted).toBe(true)
      expect(restarted.messageID).toBeDefined()
      expect(restarted.messageID).not.toBe(first.id)
      expect(yield* session.context(created.id)).toEqual([])
      const pending = yield* session.inbox(created.id)
      expect(pending).toMatchObject([{ type: "user", id: restarted.messageID, payload: { text: "Restart me" } }])
    }),
    { timeout: 15_000 },
  )
})
