import { describe, expect } from "bun:test"
import path from "path"
import { Effect, Layer } from "effect"
import { TestClock } from "effect/testing"
import { Config } from "@opencode/core/config"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { Location } from "@opencode/core/location"
import { Shell } from "@opencode/core/shell"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { hostEnvironmentLayer } from "./fixture/environment"
import { tempLocationLayer } from "./fixture/location"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { tmpdirScoped, withTempDir } from "./fixture/tmpdir"
import { it } from "./lib/effect"

const withStore = <A, E, R>(body: (fs: FSUtil.Interface, root: string) => Effect.Effect<A, E, R>) =>
  withTempDir((tmp) => {
    const layer = AppNodeBuilder.build(LayerNode.group([FSUtil.node, Global.node, PersistentPty.node]), [
      Global.node.replace(Global.layerWith({ data: tmp.path })),
      PersistentPty.node.replace(disabledPersistentPtyLayer),
    ])
    return Effect.gen(function* () {
      const fs = yield* FSUtil.Service
      return yield* body(fs, tmp.path)
    }).pipe(Effect.provide(layer))
  })

describe("Shell cleanup", () => {
  it.live("removes expired output files across projects", () =>
    withStore((fs, root) =>
      Effect.gen(function* () {
        const first = path.join(root, Shell.DIRECTORY, "first")
        const second = path.join(root, Shell.DIRECTORY, "second")
        const old = path.join(first, "sh_0123456789abABCDEFGHIJKLMN.out")
        const recent = path.join(second, "sh_0123456789abNOPQRSTUVWXYZ0.out")
        const unrelated = path.join(first, "notes.out")
        yield* fs.ensureDir(first)
        yield* fs.ensureDir(second)
        yield* fs.writeFileString(old, "old")
        yield* fs.writeFileString(recent, "recent")
        yield* fs.writeFileString(unrelated, "unrelated")
        const expired = new Date(Date.now() - 8 * 24 * 60 * 60 * 1_000)
        yield* fs.utimes(old, new Date(), expired)
        yield* fs.utimes(unrelated, new Date(), expired)

        yield* Shell.cleanup()

        expect(yield* fs.exists(old)).toBe(false)
        expect(yield* fs.exists(recent)).toBe(true)
        expect(yield* fs.exists(unrelated)).toBe(true)
      }),
    ),
  )

  it.effect("defers the periodic startup sweep until after the boot window", () =>
    Effect.gen(function* () {
      const root = (yield* tmpdirScoped()).path
      let reads = 0
      const spyFs = Layer.effect(
        FSUtil.Service,
        Effect.map(FSUtil.Service, (base) =>
          FSUtil.Service.of({
            ...base,
            readDirectoryEntries: (dir) =>
              Effect.sync(() => {
                if (dir.startsWith(path.join(root, Shell.DIRECTORY))) reads++
              }).pipe(Effect.andThen(base.readDirectoryEntries(dir))),
          }),
        ),
      )
      const global = Global.layerWith({ data: root })
      const baseFs = AppNodeBuilder.build(FSUtil.node, [Global.node.replace(global)])
      const fs = yield* FSUtil.Service.pipe(Effect.provide(baseFs))
      const project = path.join(root, Shell.DIRECTORY, "project")
      const old = path.join(project, "sh_0123456789abABCDEFGHIJKLMN.out")
      yield* fs.ensureDir(project)
      yield* fs.writeFileString(old, "old")
      const expired = new Date(Date.now() - 8 * 24 * 60 * 60 * 1_000)
      yield* fs.utimes(old, new Date(), expired)

      const layer = AppNodeBuilder.build(Shell.node, [
        Location.node.replace(tempLocationLayer),
        Global.node.replace(global),
        Config.node.replace(Config.testLayer()),
        Environment.node.replace(hostEnvironmentLayer),
        PersistentPty.node.replace(disabledPersistentPtyLayer),
        FSUtil.node.replace(Layer.provide(spyFs, baseFs)),
      ])

      yield* Effect.gen(function* () {
        yield* Shell.Service
        expect(reads).toBe(0)
        expect(yield* fs.exists(old)).toBe(true)

        yield* TestClock.adjust("1 minute")
        expect(reads).toBe(0)
        expect(yield* fs.exists(old)).toBe(true)

        yield* TestClock.adjust("1 minute")
        while (yield* fs.exists(old)) yield* TestClock.withLive(Effect.sleep("5 millis"))
        expect(reads).toBeGreaterThan(0)
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("bounds stats per sweep and rotates the cursor across projects without starvation", () =>
    withTempDir((tmp) => {
      let stats = 0
      const global = Global.layerWith({ data: tmp.path })
      const baseFs = AppNodeBuilder.build(FSUtil.node, [Global.node.replace(global)])
      const spyFs = Layer.effect(
        FSUtil.Service,
        Effect.map(FSUtil.Service, (base) =>
          FSUtil.Service.of({
            ...base,
            stat: (target) =>
              Effect.sync(() => {
                stats++
              }).pipe(Effect.andThen(base.stat(target))),
          }),
        ),
      )
      const layer = AppNodeBuilder.build(LayerNode.group([FSUtil.node, Global.node, PersistentPty.node]), [
        Global.node.replace(global),
        PersistentPty.node.replace(disabledPersistentPtyLayer),
        FSUtil.node.replace(Layer.provide(spyFs, baseFs)),
      ])
      return Effect.gen(function* () {
        const fs = yield* FSUtil.Service
        const first = path.join(tmp.path, Shell.DIRECTORY, "first")
        const second = path.join(tmp.path, Shell.DIRECTORY, "second")
        // Older creation IDs touched recently, ahead of newer creation IDs that are already expired.
        const touched1 = path.join(first, "sh_000000000001ABCDEFGHIJKLMN.out")
        const touched2 = path.join(second, "sh_000000000002ABCDEFGHIJKLMN.out")
        const expired3 = path.join(first, "sh_000000000003ABCDEFGHIJKLMN.out")
        const expired4 = path.join(second, "sh_000000000004ABCDEFGHIJKLMN.out")
        yield* fs.ensureDir(first)
        yield* fs.ensureDir(second)
        for (const file of [touched1, touched2, expired3, expired4]) yield* fs.writeFileString(file, "out")
        const expired = new Date(Date.now() - 8 * 24 * 60 * 60 * 1_000)
        yield* fs.utimes(expired3, new Date(), expired)
        yield* fs.utimes(expired4, new Date(), expired)
        stats = 0

        const cursor = yield* Shell.cleanup({ limit: 2 })
        expect(stats).toBe(2)
        expect(cursor).toBeDefined()
        expect(yield* fs.exists(expired3)).toBe(true)
        expect(yield* fs.exists(expired4)).toBe(true)

        const next = yield* Shell.cleanup({ limit: 2, after: cursor })
        expect(stats).toBe(4)
        expect(next).toBeDefined()
        expect(yield* fs.exists(touched1)).toBe(true)
        expect(yield* fs.exists(touched2)).toBe(true)
        expect(yield* fs.exists(expired3)).toBe(false)
        expect(yield* fs.exists(expired4)).toBe(false)
      }).pipe(Effect.provide(layer))
    }),
  )
})
