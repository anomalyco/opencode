import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Deferred, Duration, Effect, Fiber, Layer, Schedule, Stream } from "effect"
import { TestClock } from "effect/testing"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { FileWatch } from "@opencode/core/filesystem/file-watch"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { FileSystem } from "@opencode/schema/filesystem"
import { AbsolutePath } from "@opencode/core/schema"
import { FSUtil } from "@opencode/util/fs-util"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"

const services = AppNodeBuilder.build(LayerNode.group([FSUtil.node, Bus.node]))
const it = testEffect(Layer.provideMerge(FileWatch.layer(), Watcher.testLayer).pipe(Layer.provideMerge(services)))
const native = testEffect(
  FileWatch.layer().pipe(
    Layer.provideMerge(Watcher.layer().pipe(Layer.provide(Watcher.nativeLayer))),
    Layer.provideMerge(services),
  ),
)
const describeNative = process.env.CI ? describe.skip : describe

const location = { directory: AbsolutePath.make("/project") }
const file = (name: string) => ({ location, file: path.join(location.directory, name) })
const children = (name: string) => ({ location, file: path.join(location.directory, name), type: "children" }) as const

const subscriptions = Effect.gen(function* () {
  const test = yield* Watcher.Test
  return (yield* test.subscriptions()).length
})

describe("FileWatch", () => {
  it.effect("invalidates a browsed directory once per coalesce window", () =>
    Effect.gen(function* () {
      const fs = yield* FSUtil.Service
      yield* Effect.gen(function* () {
        const fileWatch = yield* FileWatch.Service
        const test = yield* Watcher.Test
        const bus = yield* Bus.Service
        const events: Array<{ file: string; event: string }> = []
        yield* bus.subscribe(FileSystem.Event.Changed).pipe(
          Stream.runForEach((event) => Effect.sync(() => void events.push(event.data))),
          Effect.forkScoped({ startImmediately: true }),
        )
        const input = children("src")
        yield* fileWatch.watch(input)
        yield* fileWatch.watch(input)
        expect(yield* test.subscriptions()).toEqual([{ path: input.file, type: "children" }])

        yield* test.emit({ path: path.join(input.file, "new.txt"), type: "create" })
        yield* TestClock.adjust(0)
        expect(events).toEqual([{ file: input.file, event: "change" }])

        yield* test.emit({ path: path.join(input.file, "renamed.txt"), type: "create" })
        yield* test.emit({ path: path.join(input.file, "new.txt"), type: "delete" })
        yield* TestClock.adjust(Duration.toMillis(FileWatch.CHILDREN_COALESCE) - 1)
        expect(events).toHaveLength(1)
        yield* TestClock.adjust(1)
        expect(events).toEqual(Array.from({ length: 2 }, () => ({ file: input.file, event: "change" })))
        yield* TestClock.adjust(FileWatch.CHILDREN_COALESCE)
        expect(events).toHaveLength(2)
      }).pipe(
        // Existence is an input here; synchronous checks keep the clock assertions independent of real disk I/O.
        Effect.provide(
          FileWatch.layer().pipe(
            Layer.provide(Layer.succeed(FSUtil.Service, { ...fs, existsSafe: () => Effect.succeed(true) })),
          ),
        ),
      )
    }),
  )

  it.effect("shares one watch per file and resubscribes after unwatch", () =>
    Effect.gen(function* () {
      const fileWatch = yield* FileWatch.Service
      yield* fileWatch.watch(file("a.ts"))
      yield* fileWatch.watch(file("a.ts"))
      expect(yield* subscriptions).toBe(1)
      yield* fileWatch.unwatch(file("a.ts"))
      yield* fileWatch.watch(file("a.ts"))
      expect(yield* subscriptions).toBe(2)
    }),
  )

  it.effect("expires a watch after 24 hours unless it is watched again", () =>
    Effect.gen(function* () {
      const fileWatch = yield* FileWatch.Service
      yield* fileWatch.watch(file("a.ts"))
      yield* fileWatch.watch(file("b.ts"))
      yield* TestClock.adjust(Duration.hours(23))
      yield* fileWatch.watch(file("a.ts"))
      yield* TestClock.adjust(Duration.hours(2))
      expect(yield* subscriptions).toBe(2)
      yield* fileWatch.watch(file("a.ts"))
      expect(yield* subscriptions).toBe(2)
      yield* fileWatch.watch(file("b.ts"))
      expect(yield* subscriptions).toBe(3)
    }),
  )

  it.effect("evicts the watch closest to expiring when a location is full", () =>
    Effect.gen(function* () {
      const fileWatch = yield* FileWatch.Service
      yield* fileWatch.watch(file("oldest.ts"))
      yield* TestClock.adjust(Duration.minutes(1))
      yield* Effect.forEach(
        Array.from({ length: FileWatch.MAX_PER_LOCATION - 1 }, (_, index) => file(`${index}.ts`)),
        (input) => fileWatch.watch(input),
        { discard: true },
      )
      yield* fileWatch.watch({ location: { directory: AbsolutePath.make("/other") }, file: "/other/a.ts" })
      expect(yield* subscriptions).toBe(FileWatch.MAX_PER_LOCATION + 1)
      yield* fileWatch.watch(file("newest.ts"))
      yield* fileWatch.watch(file("0.ts"))
      expect(yield* subscriptions).toBe(FileWatch.MAX_PER_LOCATION + 2)
      yield* fileWatch.watch(file("oldest.ts"))
      expect(yield* subscriptions).toBe(FileWatch.MAX_PER_LOCATION + 3)
    }),
  )

  it.effect("expires a directory watch after one hour unless it is listed again", () =>
    Effect.gen(function* () {
      const fileWatch = yield* FileWatch.Service
      yield* fileWatch.watch(children("src"))
      yield* TestClock.adjust(Duration.minutes(59))
      yield* fileWatch.watch(children("src"))
      expect(yield* subscriptions).toBe(1)
      yield* TestClock.adjust(Duration.minutes(61))
      yield* fileWatch.watch(children("src"))
      expect(yield* subscriptions).toBe(2)
    }),
  )

  it.effect("directory watches never evict open-tab file watches", () =>
    Effect.gen(function* () {
      const fileWatch = yield* FileWatch.Service
      yield* fileWatch.watch(file("open.ts"))
      yield* Effect.forEach(
        Array.from({ length: FileWatch.MAX_CHILDREN_PER_LOCATION }, (_, index) => children(`dir-${index}`)),
        (input) => fileWatch.watch(input),
        { discard: true },
      )
      expect(yield* subscriptions).toBe(FileWatch.MAX_CHILDREN_PER_LOCATION + 1)
      // One listing past the directory budget evicts the soonest directory watch, so the added watch replaces it.
      yield* fileWatch.watch(children("another"))
      expect(yield* subscriptions).toBe(FileWatch.MAX_CHILDREN_PER_LOCATION + 2)
      // The open tab's watch survived: watching it again resets instead of resubscribing.
      yield* fileWatch.watch(file("open.ts"))
      expect(yield* subscriptions).toBe(FileWatch.MAX_CHILDREN_PER_LOCATION + 2)
      // The evicted watch was the oldest listing, not the file watch.
      yield* fileWatch.watch(children("dir-0"))
      expect(yield* subscriptions).toBe(FileWatch.MAX_CHILDREN_PER_LOCATION + 3)
    }),
  )

  it.effect("publishes filesystem.changed on the watch's location", () =>
    Effect.gen(function* () {
      const fileWatch = yield* FileWatch.Service
      const test = yield* Watcher.Test
      const bus = yield* Bus.Service
      const tmp = yield* tmpdirScoped()
      const target = path.join(tmp.path, "a.ts")
      yield* Effect.promise(() => fs.writeFile(target, "a"))
      const input = { location: { directory: AbsolutePath.make(tmp.path) }, file: target }
      const first = yield* Deferred.make<void>()
      const events = yield* bus.subscribe(FileSystem.Event.Changed).pipe(
        Stream.tap(() => Deferred.succeed(first, undefined)),
        Stream.take(2),
        Stream.runCollect,
        Effect.forkScoped({ startImmediately: true }),
      )
      yield* fileWatch.watch(input)
      yield* test.emit({ path: target, type: "update" })
      // The watch checks whether the file exists when it handles an update, so remove it only once the first is published.
      yield* Deferred.await(first)
      yield* Effect.promise(() => fs.rm(target))
      yield* test.emit({ path: target, type: "update" })
      const received = yield* Fiber.join(events)
      expect(received.map((event) => ({ directory: event.location?.directory, ...event.data }))).toEqual([
        { directory: AbsolutePath.make(tmp.path), file: target, event: "change" },
        { directory: AbsolutePath.make(tmp.path), file: target, event: "unlink" },
      ])
    }),
  )
})

describe("FileWatch dead watches", () => {
  const counts = { subscribes: 0 }
  // A native watch that cannot start, like one on a directory that no longer exists.
  const failing = testEffect(
    FileWatch.layer().pipe(
      Layer.provide(
        Watcher.layer().pipe(
          Layer.provide(
            Layer.succeed(
              Watcher.Native,
              Watcher.Native.of({ subscribe: () => Effect.sync(() => void counts.subscribes++) }),
            ),
          ),
        ),
      ),
      Layer.provide(services),
    ),
  )
  failing.effect("starts a new watch when the previous one ended", () =>
    Effect.gen(function* () {
      const fileWatch = yield* FileWatch.Service
      yield* fileWatch.watch(file("a.ts"))
      yield* Effect.repeat(Effect.yieldNow, { times: 10 })
      yield* fileWatch.watch(file("a.ts"))
      expect(counts.subscribes).toBe(2)
    }),
  )

  const failures = { subscribes: 0 }
  const broken = testEffect(
    FileWatch.layer().pipe(
      Layer.provide(
        Layer.succeed(
          Watcher.Service,
          Watcher.Service.of({
            subscribe: () => Effect.sync(() => (failures.subscribes++, Stream.die(new Error("watch failed")))),
          }),
        ),
      ),
      Layer.provide(services),
    ),
  )
  broken.effect("starts a new watch when the previous one failed", () =>
    Effect.gen(function* () {
      const fileWatch = yield* FileWatch.Service
      yield* fileWatch.watch(file("a.ts"))
      yield* Effect.repeat(Effect.yieldNow, { times: 10 })
      yield* fileWatch.watch(file("a.ts"))
      expect(failures.subscribes).toBe(2)
    }),
  )
})

describe("FileWatch disabled", () => {
  const disabled = testEffect(
    FileWatch.layer({ enabled: false }).pipe(Layer.provide(Watcher.testLayer), Layer.provide(services)),
  )
  disabled.effect("fails watch requests", () =>
    Effect.gen(function* () {
      const fileWatch = yield* FileWatch.Service
      const error = yield* fileWatch.watch(file("a.ts")).pipe(Effect.flip)
      expect(error).toBeInstanceOf(FileWatch.DisabledError)
    }),
  )
})

describeNative("FileWatch native", () => {
  native.live("reports in-place edits and atomic temp + rename saves", () =>
    Effect.gen(function* () {
      const fileWatch = yield* FileWatch.Service
      const bus = yield* Bus.Service
      const tmp = yield* tmpdirScoped()
      const target = path.join(tmp.path, "a.ts")
      yield* Effect.promise(() => fs.writeFile(target, "start"))
      yield* fileWatch.watch({ location: { directory: AbsolutePath.make(tmp.path) }, file: target })

      const changed = (write: () => Promise<void>) =>
        Effect.gen(function* () {
          const seen = yield* Deferred.make<void>()
          const listener = yield* bus.subscribe(FileSystem.Event.Changed).pipe(
            Stream.filter((event) => event.data.file === target && event.data.event === "change"),
            Stream.runForEach(() => Deferred.succeed(seen, undefined)),
            Effect.forkScoped({ startImmediately: true }),
          )
          // Native watches arm asynchronously, so repeat the write until one is seen.
          const writes = yield* Effect.promise(write).pipe(
            Effect.repeat(Schedule.spaced("20 millis")),
            Effect.forkScoped({ startImmediately: true }),
          )
          yield* Deferred.await(seen).pipe(
            Effect.timeoutOrElse({ duration: "5 seconds", orElse: () => Effect.fail(new Error("no change event")) }),
            Effect.ensuring(Fiber.interrupt(writes)),
            Effect.ensuring(Fiber.interrupt(listener)),
          )
        })

      yield* changed(() => fs.writeFile(target, `inplace-${Math.random()}`))
      yield* changed(async () => {
        const temp = path.join(tmp.path, `.a.ts.${Math.random().toString(36).slice(2)}.tmp`)
        await fs.writeFile(temp, `atomic-${Math.random()}`)
        await fs.rename(temp, target)
      })
    }),
  )
})
