import { describe, expect } from "bun:test"
import path from "path"
import { Effect } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { SessionScratchpad } from "@opencode/core/session/scratchpad"
import { SessionSchema } from "@opencode/core/session/schema"
import { Instructions } from "@opencode/core/instructions/index"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { withTempDir } from "./fixture/tmpdir"
import { it } from "./lib/effect"

const scratchLayer = (root: string) =>
  AppNodeBuilder.build(LayerNode.group([SessionScratchpad.node, FSUtil.node]), [
    Global.node.replace(Global.layerWith({ tmp: root })),
  ])

const withScratchpad = <A, E, R>(
  body: (service: SessionScratchpad.Interface, fs: FSUtil.Interface, root: string) => Effect.Effect<A, E, R>,
) =>
  withTempDir((tmp) =>
    Effect.gen(function* () {
      const service = yield* SessionScratchpad.Service
      const fs = yield* FSUtil.Service
      return yield* body(service, fs, tmp.path)
    }).pipe(Effect.provide(scratchLayer(tmp.path))),
  )

const id = SessionSchema.ID.create()

describe("SessionScratchpad", () => {
  it.live("creates a per-session scratch directory under the temporary root", () =>
    withScratchpad((service, _fs, root) =>
      Effect.gen(function* () {
        const directory = yield* service.ensure(id)
        expect(directory).toBe(path.join(root, SessionScratchpad.DIRECTORY, id))
        expect(directory).toBe(service.dir(id))
        // A second ensure is served from memory and does not fail.
        expect(yield* service.ensure(id)).toBe(directory)
      }),
    ),
  )

  it.live("names the scratch directory in the session instructions", () =>
    withScratchpad((service) =>
      Effect.gen(function* () {
        const directory = yield* service.ensure(id)
        if (directory === undefined) return
        const list = yield* service.load(id)
        expect(list.length).toBe(1)
        const [source] = list
        expect(source.key as string).toBe("core/scratchpad")
        const value = yield* source.read
        expect(value).toBe(directory)
        const text = source.initial(value as string)
        expect(text).toBeDefined()
        if (text === undefined) return
        expect(text).toContain(directory)
        expect(text).toContain("Scratch directory")
      }),
    ),
  )

  it.live("honors OPENCODE_SCRATCHPAD_DIR as the scratch root", () =>
    withTempDir((tmp) => {
      const custom = path.join(tmp.path, "custom")
      return Effect.acquireRelease(
        Effect.sync(() => {
          const previous = process.env[SessionScratchpad.ENV]
          process.env[SessionScratchpad.ENV] = custom
          return previous
        }),
        (previous) =>
          Effect.sync(() => {
            if (previous === undefined) delete process.env[SessionScratchpad.ENV]
            else process.env[SessionScratchpad.ENV] = previous
          }),
      ).pipe(
        Effect.andThen(
          Effect.gen(function* () {
            const service = yield* SessionScratchpad.Service
            const directory = yield* service.ensure(id)
            expect(directory).toBe(path.join(custom, id))
          }).pipe(Effect.provide(scratchLayer(tmp.path))),
        ),
      )
    }),
  )

  it.live("degrades to no instruction when the filesystem refuses", () =>
    withScratchpad((service, fs, root) =>
      Effect.gen(function* () {
        // Block the scratch root with a file so ensureDir fails for every session.
        yield* fs.writeFileString(path.join(root, SessionScratchpad.DIRECTORY), "not a directory")
        expect(yield* service.ensure(id)).toBe(undefined)
        const [source] = yield* service.load(id)
        const value = yield* source.read
        expect(value).toBe(Instructions.removed)
        // Removed renders nothing on first admission: the session runs without the line.
        expect(Instructions.renderInitial([source], {})).toEqual([])
      }),
    ),
  )
})