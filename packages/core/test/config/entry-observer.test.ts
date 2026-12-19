import fs from "fs/promises"
import path from "path"
import { describe, expect } from "bun:test"
import { Config } from "@opencode/core/config"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { AbsolutePath } from "@opencode/core/schema"
import { Directory, Document, Info, type Entry } from "@opencode/schema/config"
import { Event } from "@opencode/schema/event"
import { FSUtil } from "@opencode/util/fs-util"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Deferred, Effect, Layer, PubSub, Ref, Stream } from "effect"
import { ConfigEntryObserver } from "../../src/config/plugin/entry-observer"
import { tmpdirScoped } from "../fixture/tmpdir"
import { it, testEffect } from "../lib/effect"
import { host } from "../plugin/host"

describe("ConfigEntryObserver", () => {
  it.effect("closes the startup race and reloads later updates", () =>
    Effect.gen(function* () {
      const current = yield* Ref.make([document("first")])
      const updates = yield* PubSub.unbounded<ReturnType<typeof updated>>()
      const reloaded = yield* Deferred.make<void>()
      const config = Config.Service.of({
        entries: () => Ref.get(current),
        changes: () => Stream.empty,
      })
      const event = host({
        event: {
          subscribe: () =>
            Stream.unwrap(Ref.set(current, [document("raced")]).pipe(Effect.as(Stream.fromPubSub(updates)))),
        },
      }).event

      const loaded = yield* ConfigEntryObserver.observe(
        config,
        event,
        Deferred.succeed(reloaded, undefined).pipe(Effect.asVoid),
      )

      expect(Config.latest(loaded.entries, "shell")).toBe("raced")
      expect(yield* Deferred.isDone(reloaded)).toBe(false)

      yield* Ref.set(current, [document("later")])
      yield* PubSub.publish(updates, updated())
      yield* Deferred.await(reloaded)

      expect(Config.latest(loaded.entries, "shell")).toBe("later")
    }),
  )
})

const itSources = testEffect(Layer.merge(AppNodeBuilder.build(LayerNode.group([FSUtil.node])), Watcher.testLayer))

describe("ConfigEntryObserver.observeSources", () => {
  itSources.live("reloads on edits under a symlinked source directory", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const external = path.join(tmp.path, "external", "agents")
      const root = path.join(tmp.path, "config")
      yield* Effect.promise(async () => {
        await fs.mkdir(external, { recursive: true })
        await fs.mkdir(root, { recursive: true })
        await fs.symlink(
          path.join(tmp.path, "external", "agents"),
          path.join(root, "agents"),
          process.platform === "win32" ? "junction" : undefined,
        )
      })

      const reloaded = yield* Deferred.make<void>()
      const watcher = yield* Watcher.Test
      const config = Config.Service.of({
        entries: () => Effect.succeed([new Directory({ type: "directory", path: AbsolutePath.make(root) })]),
        changes: () => Stream.empty,
      })
      yield* ConfigEntryObserver.observeSources({
        config,
        event: host().event,
        directories: ["agents"],
        load: () => Effect.succeed([]),
        reload: Deferred.succeed(reloaded, undefined).pipe(Effect.asVoid),
      })

      expect((yield* watcher.subscriptions()).map((item) => item.path)).toContain(path.resolve(external))

      yield* watcher.emit({ type: "update", path: path.join(external, "probe.md") })
      yield* Deferred.await(reloaded).pipe(Effect.timeout("2 seconds"))
    }),
  )
})

function document(shell: string): Entry {
  return new Document({ type: "document", info: new Info({ shell }) })
}

function updated() {
  return { id: Event.ID.create(), created: Date.now(), type: "config.updated" as const, data: {} }
}
