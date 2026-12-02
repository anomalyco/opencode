import { describe, expect } from "bun:test"
import { Flag } from "@opencode/core/flag"
import { Effect, Layer, Queue, Stream } from "effect"
import fs from "fs/promises"
import path from "path"
import { HiveMemoryPlugin } from "../../src/hive/memory/plugin"
import { git, initRepo } from "../fixture/git"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { host } from "../plugin/host"
import { eventually } from "./support"

const it = testEffect(Layer.empty)

const flags = { enabled: () => Effect.succeed(true) } as unknown as Flag.Interface

describe("HiveMemoryPlugin", () => {
  it.live("records touched folders on execute.after and writes the vault when the session finishes", () =>
    Effect.gen(function* () {
      const dir = yield* tmpdirScoped()
      yield* Effect.promise(async () => {
        await initRepo(dir.path)
        await fs.mkdir(path.join(dir.path, "src/tool"), { recursive: true })
        await Bun.write(path.join(dir.path, "src/tool/a.ts"), "export const a = 1\n")
        await git(dir.path, "add", "-A")
        await git(dir.path, "commit", "-m", "init")
      })
      const hooks: Record<string, (event: unknown) => Effect.Effect<void>> = {}
      const events = yield* Queue.unbounded<unknown>()
      // Anything that would add to the transcript is recorded; the plugin must only read the session.
      const mutations: string[] = []
      const record = (name: string) => () => {
        mutations.push(name)
        return Effect.die(`unexpected ${name}`)
      }
      const ctx = host({
        location: { ...host().location, directory: dir.path } as ReturnType<typeof host>["location"],
        tool: {
          transform: () => Effect.die("unused"),
          reload: () => Effect.die("unused"),
          list: () => Effect.die("unused"),
          hook: ((name: string, callback: (event: unknown) => Effect.Effect<void>) => {
            hooks[name] = callback
            return Effect.void
          }) as never,
        },
        event: { subscribe: () => Stream.fromQueue(events) as never },
        session: {
          get: (() => Effect.succeed({ agent: "hive/alpha/lead", parentID: undefined })) as never,
          context: (() => Effect.succeed([])) as never,
          prompt: record("prompt") as never,
          synthetic: record("synthetic") as never,
          update: record("update") as never,
          generate: record("generate") as never,
          compact: record("compact") as never,
        },
      })
      yield* HiveMemoryPlugin.make().effect(ctx).pipe(Effect.provideService(Flag.Service, flags))
      expect(Object.keys(hooks)).toEqual(["execute.after"])

      const sessionID = "ses_memory"
      const after = (tool: string, file: string, agent = "hive/alpha/lead") =>
        hooks["execute.after"]({ status: "completed", tool, agent, sessionID, input: { path: file } })
      yield* after("read", path.join(dir.path, "src/tool/a.ts"))
      yield* after("edit", "src/tool/a.ts")
      // A plain agent's calls are not memory.
      yield* after("read", "docs/other.md", "build")
      yield* Queue.offer(events, { type: "session.execution.succeeded", data: { sessionID } })

      const state = path.join(dir.path, ".hive", "STATE.md")
      const note = path.join(dir.path, ".hive", "modules", "src.tool.md")
      yield* eventually(Effect.promise(async () => ((await Bun.file(note).exists()) && (await Bun.file(state).exists()) ? true : undefined)))
      expect(yield* Effect.promise(() => Bun.file(note).text())).toContain("a.ts")
      expect(yield* Effect.promise(() => Bun.file(state).text())).toContain("[[src.tool]]")
      expect(yield* Effect.promise(() => Bun.file(path.join(dir.path, ".hive", "modules", "docs.md")).exists())).toBe(false)
      expect(mutations).toEqual([])
    }),
  )
})
