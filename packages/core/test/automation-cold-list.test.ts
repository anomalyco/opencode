import { expect } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { Automation } from "@opencode/core/automation"
import { AutomationTable } from "@opencode/core/automation/sql"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Effect, Layer, Stream } from "effect"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

let watches = 0

const countingWatcher = Layer.succeed(
  Watcher.Service,
  Watcher.Service.of({
    subscribe: (_target, onReady) =>
      Effect.gen(function* () {
        watches++
        if (onReady) yield* onReady
        return Stream.empty
      }),
  }),
)

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Automation.node, Database.node, LocationServiceMap.node, Project.node]), [
    Global.node.replace(tempGlobalLayer),
    Watcher.node.replace(countingWatcher),
    offlineModels,
    PersistentPty.node.replace(disabledPersistentPtyLayer),
  ]),
)

it.live("lists automations across cold and deleted directories without booting Locations or subscribing watchers", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-automation-cold-")).path
    const automations = yield* Automation.Service
    const database = yield* Database.Service
    const locations = yield* LocationServiceMap.Service
    const projects = yield* Project.Service

    const coldDirs = Array.from({ length: 10 }, (_, i) => path.join(root, `repo-${i}`))
    const disabledDir = coldDirs[9]!
    const deletedDirs = [path.join(root, "worktrees", "gone-a"), path.join(root, "worktrees", "gone-b")]

    yield* Effect.promise(async () => {
      await Promise.all(coldDirs.map((dir) => fs.mkdir(dir, { recursive: true })))
      await fs.writeFile(path.join(disabledDir, "opencode.json"), JSON.stringify({ automations: false }))
    })

    yield* database.db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make(root), sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)

    const now = Date.now()
    const allDirs = [...coldDirs, ...deletedDirs]
    yield* database.db
      .insert(AutomationTable)
      .values(
        allDirs.map((directory, index) => ({
          id: Automation.ID.make(`aut_cold_${String(index).padStart(2, "0")}`),
          project_id: Project.ID.global,
          directory,
          name: `job-${index}`,
          trigger: { type: "every" as const, every: "1 hour" },
          tz: "UTC",
          action: { type: "code" as const, code: "return" },
          status: index >= 10 ? ("done" as const) : ("active" as const),
          run_count: index >= 10 ? 1 : 0,
          time_created: now + index,
          time_updated: now + index,
        })),
      )
      .run()
      .pipe(Effect.orDie)

    watches = 0

    // Simulate repeated background polls across all 10 cold directories and 2 deleted worktrees.
    const first = yield* automations.list()
    const second = yield* automations.list()

    expect(first.map((item) => item.directory)).toEqual(allDirs.filter((dir) => dir !== disabledDir))
    expect(second.map((item) => item.id)).toEqual(first.map((item) => item.id))
    expect(yield* Effect.flip(automations.list({ directory: disabledDir }))).toMatchObject({
      _tag: "Automation.DisabledError",
    })
    expect(yield* locations.keys).toEqual([])
    expect(watches).toBe(0)
    expect((yield* projects.list({ archived: true })).map((item) => item.id)).toEqual([Project.ID.global])
  }),
)
