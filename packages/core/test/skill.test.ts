import { describe, expect, test } from "bun:test"
import { Deferred, Effect, Fiber, Layer, Stream } from "effect"
import { Agent } from "@opencode/core/agent"
import { PermissionPolicy } from "@opencode/core/permission/policy"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Document, Event } from "@opencode/schema/config"
import { AbsolutePath } from "@opencode/core/schema"
import { Skill } from "@opencode/core/skill"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { waitUntil } from "./lib/eventually"
import { testEffect } from "./lib/effect"
import { readInitial } from "./lib/instructions"
import { registerIntegrationPolicy, setOrganizationPolicy } from "./fixture/policy"

const configLayer = Config.testLayer()
const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Skill.node, SkillInstructions.node, Agent.node, Bus.node, FSUtil.node]), [
    Config.node.replace(configLayer),
  ]).pipe(Layer.provideMerge(configLayer)),
)

const info = (id: string, description: string) =>
  Skill.Info.make({
    id: Skill.ID.make(id),
    name: Skill.Name.make(id),
    description,
    path: AbsolutePath.make(`/skills/${id}/SKILL.md`),
    content: `# ${id}`,
  })

const file = (value: string) => {
  const parsed = Skill.parseFilePath(value)
  if (!parsed) throw new Error(`unsafe test path: ${value}`)
  return parsed
}

describe("Skill.parseAddress", () => {
  test("parses skill:// paths into an ID, a file and the canonical URI", () => {
    const address = Skill.parseAddress("skill://docs:pdf/references/FORMS.md")
    expect(address?.id).toBe(Skill.ID.make("docs:pdf"))
    expect(String(address?.file)).toBe("references/FORMS.md")
    expect(address?.uri).toBe("skill://docs:pdf/references/FORMS.md")
    expect(Skill.parseAddress("skill://docs:pdf/references/")?.uri).toBe("skill://docs:pdf/references")
    expect(Skill.parseAddress("skill://docs:pdf/")?.uri).toBe("skill://docs:pdf")
    const folder = Skill.parseAddress("skill://docs:pdf")
    expect(folder?.file).toBeUndefined()
    expect(folder?.uri).toBe("skill://docs:pdf")
  })

  test("refuses anything that isn't a safe skill:// path", () => {
    for (const value of [
      "/skills/pdf/SKILL.md",
      "skill://",
      "skill://../x",
      "skill://pdf/../secret",
      "skill://pdf/a\\b",
    ])
      expect(Skill.parseAddress(value)).toBeUndefined()
  })
})

describe("Skill.toModelOutput", () => {
  test("tells the model how to read and run the files of a skill that isn't on disk", () => {
    const virtual = Skill.toModelOutput(
      Skill.Info.make({ ...info("review", "Review"), path: AbsolutePath.make(Skill.uri("review", "SKILL.md")) }),
      [],
    )
    expect(virtual).toContain("Open them with the read tool using the full path, e.g. skill://review/<file>.")
    expect(virtual).toContain("write its exact contents to a new file made with mktemp")
    expect(Skill.toModelOutput(info("review", "Review"), [])).not.toContain("mktemp")
  })
})

describe("Skill.parseFilePath", () => {
  test("accepts paths inside a skill's folder and nothing else", () => {
    expect(String(Skill.parseFilePath("references/FORMS.md"))).toBe("references/FORMS.md")
    for (const value of [
      "",
      ".",
      "../secret",
      "a/../../b",
      "%2e%2e/x",
      "a#b",
      "a?b",
      "/etc/passwd",
      "C:\\x",
      "https://x/y",
      "a\\b",
    ])
      expect(Skill.parseFilePath(value)).toBeUndefined()
  })
})

describe("Skill", () => {
  it.live("hides and refuses denied skills while organization policy overrides local allows", () =>
    Effect.gen(function* () {
      const skills = yield* Skill.Service
      const config = yield* Config.Test
      const bus = yield* Bus.Service
      yield* skills.transform((editor) => {
        editor.add(info("team:review", "Review"))
        editor.add(info("deploy", "Deploy"))
      })
      yield* config.setEntries([
        new Document({
          type: "document",
          info: {
            policies: [{ action: "skill.use", resource: "*", effect: "allow" }],
          },
        }),
      ])
      yield* setOrganizationPolicy([
        { action: "skill.use", resource: "*", effect: "deny" },
        { action: "skill.use", resource: "team:review", effect: "allow" },
      ])
      yield* registerIntegrationPolicy({ skill: skills, events: bus.subscribe() })
      expect(yield* skills.list()).toEqual([info("team:review", "Review")])
      expect(yield* skills.get(Skill.ID.make("deploy"))).toBeUndefined()
      expect(yield* skills.get(Skill.ID.make("team:review"))).toEqual(info("team:review", "Review"))
      const instructions = yield* SkillInstructions.Service
      const guidance = yield* instructions.load(PermissionPolicy.empty).pipe(Effect.flatMap(readInitial))
      expect(guidance.text).toContain("<id>team:review</id>")
      expect(guidance.text).not.toContain("deploy")

      yield* setOrganizationPolicy([{ action: "skill.use", resource: "team:review", effect: "deny" }])
      yield* bus.publish(Event.Updated, {})
      yield* waitUntil(skills.get(Skill.ID.make("team:review")).pipe(Effect.map((skill) => skill === undefined)))
      expect(yield* skills.get(Skill.ID.make("team:review"))).toBeUndefined()
      expect(yield* skills.list()).toEqual([info("deploy", "Deploy")])
      yield* setOrganizationPolicy(undefined)
      yield* bus.publish(Event.Updated, {})
      yield* waitUntil(skills.list().pipe(Effect.map((skills) => skills.length === 2)))
      expect(yield* skills.list()).toHaveLength(2)
    }),
  )

  it.live("applies configuration precedence to skills without changing their registered values", () =>
    Effect.gen(function* () {
      const skills = yield* Skill.Service
      const config = yield* Config.Test
      yield* skills.transform((editor) => editor.add(info("review", "Review")))
      yield* config.setEntries([
        new Document({
          type: "document",
          info: { policies: [{ action: "skill.use", resource: "*", effect: "deny" }] },
        }),
        new Document({
          type: "document",
          info: {
            policies: [{ action: "skill.use", resource: "review", effect: "allow" }],
          },
        }),
      ])
      const bus = yield* Bus.Service
      yield* registerIntegrationPolicy({ skill: skills, events: bus.subscribe() })
      expect(yield* skills.list()).toEqual([])
      expect(yield* skills.get(Skill.ID.make("review"))).toBeUndefined()
      yield* config.setEntries([])
      yield* bus.publish(Event.Updated, {})
      yield* waitUntil(skills.get(Skill.ID.make("review")).pipe(Effect.map((skill) => skill !== undefined)))
      expect(yield* skills.get(Skill.ID.make("review"))).toEqual(info("review", "Review"))
    }),
  )

  it.live("publishes catalog updates when organization policy changes", () =>
    Effect.gen(function* () {
      const skills = yield* Skill.Service
      const bus = yield* Bus.Service
      yield* skills.transform((editor) => editor.add(info("review", "Review")))
      yield* registerIntegrationPolicy({ skill: skills, events: bus.subscribe() })
      const updated = yield* Deferred.make<Skill.Info[]>()
      yield* bus.subscribe(Skill.Event.Updated).pipe(
        Stream.runForEach(() => skills.list().pipe(Effect.flatMap((values) => Deferred.succeed(updated, values)))),
        Effect.forkScoped({ startImmediately: true }),
      )
      yield* setOrganizationPolicy([{ action: "skill.use", resource: "review", effect: "deny" }])
      yield* bus.publish(Event.Updated, {})
      expect(yield* Deferred.await(updated).pipe(Effect.timeout("1 second"))).toEqual([])
    }),
  )

  it.effect("reads the current editor entry by ID", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      yield* skill.transform((editor) => editor.add(info("review", "Initial")))
      yield* skill.transform((editor) => {
        expect(editor.get("review")).toBe(editor.list()[0])
        expect(editor.get("missing")).toBeUndefined()
        editor.update("review", (value) => {
          value.description = "Updated"
        })
        expect(editor.get("review")?.description).toBe("Updated")
        editor.remove("review")
        expect(editor.get("review")).toBeUndefined()
      })

      expect(yield* skill.list()).toEqual([])
    }),
  )

  it.effect("registers values with last-write-wins precedence", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      yield* skill.transform((editor) => {
        editor.add(info("review", "First"))
        editor.add(info("deploy", "Deploy"))
        editor.add(info("review", "Second"))
        expect(editor.list().map((item) => item.id)).toEqual([Skill.ID.make("review"), Skill.ID.make("deploy")])
      })

      expect(yield* skill.list()).toEqual([info("review", "Second"), info("deploy", "Deploy")])
      expect(yield* skill.get(Skill.ID.make("review"))).toEqual(info("review", "Second"))
      expect(yield* skill.get(Skill.ID.make("missing"))).toBeUndefined()
    }),
  )

  it.effect("updates and removes registered values", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      yield* skill.transform((editor) => {
        editor.add(info("review", "Initial"))
        editor.update("review", (value) => {
          value.description = "Updated"
          value.id = Skill.ID.make("ignored")
        })
        editor.update("missing", () => {
          throw new Error("unreachable")
        })
        editor.add(info("deploy", "Deploy"))
        editor.remove("deploy")
      })

      expect(yield* skill.list()).toEqual([info("review", "Updated")])
    }),
  )

  it.effect("restores earlier values when an updating transform is disposed", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      const original = info("review", "Initial")
      yield* skill.transform((editor) => editor.add(original))
      const updated = yield* skill.transform((editor) =>
        editor.update("review", (value) => {
          value.description = "Updated"
        }),
      )

      expect((yield* skill.list())[0]?.description).toBe("Updated")
      yield* updated.dispose
      expect((yield* skill.list())[0]?.description).toBe("Initial")
      expect(original.description).toBe("Initial")
    }),
  )

  it.live("publishes updates after committed values are visible", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      const bus = yield* Bus.Service
      const updated = yield* Deferred.make<Skill.Info[]>()
      const fiber = yield* bus.subscribe(Skill.Event.Updated).pipe(
        Stream.runForEach(() => skill.list().pipe(Effect.flatMap((values) => Deferred.succeed(updated, values)))),
        Effect.forkScoped,
      )
      yield* Effect.yieldNow

      yield* skill.transform((editor) => editor.add(info("review", "Visible")))
      expect(yield* Deferred.await(updated).pipe(Effect.timeout("1 second"))).toEqual([info("review", "Visible")])
      yield* Fiber.interrupt(fiber)
    }),
  )

  it.effect("lists a lazy skill with empty content and loads only what is asked for", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      const loaded: string[] = []
      const load = <A>(name: string, value: A) => Effect.sync(() => (loaded.push(name), value))
      yield* skill.transform((editor) =>
        editor.add(
          { ...info("remote", "Remote"), content: load("SKILL.md", "# remote") },
          { "references/a.md": load("references/a.md", "A"), "references/b.md": "B" },
        ),
      )
      const id = Skill.ID.make("remote")

      expect((yield* skill.list()).map((item) => item.content)).toEqual([""])
      expect((yield* skill.files(id))?.map(String)).toEqual(["references/a.md", "references/b.md"])
      expect(loaded).toEqual([])
      expect(yield* skill.content(id)).toBe("# remote")
      expect(new TextDecoder().decode(yield* skill.read(id, file("references/a.md")))).toBe("A")
      expect(loaded).toEqual(["SKILL.md", "references/a.md"])
    }),
  )

  it.effect("drops file names that aren't safe paths when a skill is added", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      yield* skill.transform((editor) =>
        editor.add(
          { ...info("bundle", "Bundle"), path: AbsolutePath.make(Skill.uri("bundle", "SKILL.md")) },
          { "references/a.md": "A", "../secret": "no", "/etc/passwd": "no", "a?b": "no" },
        ),
      )
      expect((yield* skill.files(Skill.ID.make("bundle")))?.map(String)).toEqual(["references/a.md"])
    }),
  )

  it.effect("uses content a plugin sets on a lazy skill instead of loading it", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      yield* skill.transform((editor) => {
        editor.add({ ...info("remote", "Remote"), content: Effect.die("loaded") })
        editor.update("remote", (draft) => {
          draft.content = "# Set by a plugin"
        })
      })
      expect(yield* skill.content(Skill.ID.make("remote"))).toBe("# Set by a plugin")
    }),
  )

  it.effect("filters values by agent permissions", () =>
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      yield* agents.transform((editor) =>
        editor.update(Agent.ID.make("reviewer"), (agent) => {
          agent.permissions.push({ action: "skill", resource: "deploy", effect: "deny" })
        }),
      )
      const agent = yield* agents.get(Agent.ID.make("reviewer"))
      expect(Skill.available([info("deploy", "Deploy")], PermissionPolicy.fromRules(agent!.permissions))).toEqual([])
    }),
  )

  it.effect(
    "stores virtual skill files, notifies when they change, and prepares skill:// output without disk scans",
    () =>
      Effect.gen(function* () {
        const skill = yield* Skill.Service
        const bus = yield* Bus.Service
        const virtual = Skill.Info.make({
          ...info("review", "Review"),
          path: AbsolutePath.make(Skill.uri("review", "SKILL.md")),
        })
        let extra: Record<string, string> = { "SKILL.md": "ignored", "references/b.md": "B", "references/a.md": "A" }
        yield* skill.transform((editor) => {
          editor.add(virtual, extra)
          editor.update("review", (draft) => {
            draft.description = "Updated"
          })
        })

        const files = yield* skill.files(Skill.ID.make("review"))
        expect(files?.map(String)).toEqual(["references/a.md", "references/b.md"])
        expect(new TextDecoder().decode(yield* skill.read(Skill.ID.make("review"), file("references/a.md")))).toBe("A")
        expect((yield* skill.read(Skill.ID.make("review"), file("missing.md")).pipe(Effect.flip))._tag).toBe(
          "Skill.FileNotFoundError",
        )
        const fs = yield* FSUtil.Service
        const prepared = yield* Skill.prepare(
          { ...fs, scan: () => Effect.die(new Error("unexpected disk scan")) },
          virtual,
          files,
        )
        expect(prepared).toEqual({
          directory: "skill://review",
          output: Skill.toModelOutput(virtual, ["skill://review/references/a.md", "skill://review/references/b.md"]),
        })

        let updates = 0
        yield* bus.listen((event) =>
          Effect.sync(() => {
            if (event.type === Skill.Event.Updated.type) updates++
          }),
        )
        extra = { "references/a.md": "Changed" }
        yield* skill.reload()
        expect(updates).toBe(1)

        yield* skill.transform((editor) => editor.remove("review"))
        expect(yield* skill.files(Skill.ID.make("review"))).toBeUndefined()
      }),
  )
})
