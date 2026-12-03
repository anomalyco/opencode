import { describe, expect } from "bun:test"
import { Flag } from "@opencode/core/flag"
import { Effect, Layer, Queue, Stream } from "effect"
import fs from "fs/promises"
import path from "path"
import { HiveMemoryPlugin } from "../../src/hive/memory/plugin"
import { HiveTouch } from "../../src/hive/touch"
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

  const setup = Effect.fnUntraced(function* (options: Parameters<typeof HiveMemoryPlugin.make>[0], generated?: string) {
    const dir = yield* tmpdirScoped()
    yield* Effect.promise(async () => {
      await initRepo(dir.path)
      await fs.mkdir(path.join(dir.path, "src/acp"), { recursive: true })
      await fs.mkdir(path.join(dir.path, ".opencode"), { recursive: true })
      await Bun.write(path.join(dir.path, "src/acp/b.ts"), "export const b = 1\n")
      await Bun.write(path.join(dir.path, ".opencode/SPEC.md"), "# Add b\n\n## 4. Verification\n- [x] done\n")
      await git(dir.path, "add", "-A")
      await git(dir.path, "commit", "-m", "init")
    })
    const events = yield* Queue.unbounded<unknown>()
    const calls = { get: 0 }
    const ctx = host({
      location: { ...host().location, directory: dir.path } as ReturnType<typeof host>["location"],
      tool: {
        transform: () => Effect.die("unused"),
        reload: () => Effect.die("unused"),
        list: () => Effect.die("unused"),
        hook: (() => Effect.void) as never,
      },
      event: { subscribe: () => Stream.fromQueue(events) as never },
      session: {
        get: (() => Effect.sync(() => (calls.get++, { agent: "hive/alpha/lead", parentID: undefined }))) as never,
        context: (() => Effect.succeed([])) as never,
      },
      experimental: {
        generate: {
          text: (() =>
            generated === undefined ? Effect.die("no model") : Effect.succeed({ text: generated })) as never,
        },
      } as never,
    })
    yield* HiveMemoryPlugin.make(options).effect(ctx).pipe(Effect.provideService(Flag.Service, flags))
    const idle = Queue.offer(events, { type: "session.execution.succeeded", data: { sessionID: "ses_memory" } })
    return { dir: dir.path, calls, idle, vault: path.join(dir.path, ".hive") }
  })

  it.live("records files an ACP harness touched, for hive-agent sessions", () =>
    Effect.gen(function* () {
      const h = yield* setup({})
      HiveTouch.record("ses_memory", [path.join(h.dir, "src/acp/b.ts")])
      yield* h.idle
      const note = path.join(h.vault, "modules", "src.acp.md")
      yield* eventually(Effect.promise(async () => ((await Bun.file(note).exists()) ? true : undefined)))
      expect(yield* Effect.promise(() => Bun.file(note).text())).toContain("b.ts")
    }),
  )

  it.live("stops listening for touches when the plugin scope closes", () =>
    Effect.gen(function* () {
      const calls = yield* Effect.scoped(
        Effect.gen(function* () {
          const h = yield* setup({})
          HiveTouch.record("ses_open", ["/x/a.ts"])
          yield* eventually(Effect.sync(() => (h.calls.get > 0 ? h.calls : undefined)))
          return h.calls
        }),
      )
      const before = calls.get
      HiveTouch.record("ses_closed", ["/x/a.ts"])
      yield* Effect.promise(() => Bun.sleep(30))
      expect(calls.get).toBe(before)
    }),
  )

  it.live("skips the OpenSpec archive and says so when the $ tier has no route", () =>
    Effect.gen(function* () {
      const notices: string[] = []
      const runs: string[] = []
      const h = yield* setup({
        model: () => Effect.succeed(undefined),
        notice: (_variant, message) => Effect.sync(() => void notices.push(message)),
        runner: async (args) => {
          runs.push(args[0])
          return { code: 0, stdout: "", stderr: "" }
        },
      })
      yield* h.idle
      yield* eventually(Effect.sync(() => (notices.length > 0 ? true : undefined)))
      expect(notices[0]).toContain("no $ tier route")
      expect(runs).toEqual([])
      // Nothing was recorded as archived.
      expect(yield* Effect.promise(() => Bun.file(path.join(h.vault, "HISTORY.md")).text())).not.toContain("Archived")
    }),
  )

  it.live("announces a failed archive and one that fell back to --skip-specs", () =>
    Effect.gen(function* () {
      const failed: string[] = []
      yield* setup({
        model: () => Effect.succeed({ providerID: "alt", id: "rescue" } as never),
        notice: (_variant, message) => Effect.sync(() => void failed.push(message)),
      }).pipe(Effect.flatMap((h) => h.idle))
      yield* eventually(Effect.sync(() => (failed.length > 0 ? true : undefined)))
      expect(failed[0]).toContain("OpenSpec archive failed")

      const skipped: string[] = []
      const change = JSON.stringify({ id: "add-b", proposal: "## Why", design: "", tasks: "- [x] 1.1 b", specs: [] })
      const h = yield* setup(
        {
          model: () => Effect.succeed({ providerID: "alt", id: "rescue" } as never),
          notice: (_variant, message) => Effect.sync(() => void skipped.push(message)),
          runner: async (args) =>
            args[0] === "validate"
              ? { code: 1, stdout: "invalid", stderr: "" }
              : { code: 0, stdout: JSON.stringify({ archive: { path: "x" } }), stderr: "" },
        },
        change,
      )
      yield* h.idle
      yield* eventually(Effect.sync(() => (skipped.length > 0 ? true : undefined)))
      expect(skipped[0]).toContain("without applying spec changes")
    }),
  )
})
