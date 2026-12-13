import path from "node:path"
import { describe, expect, test } from "bun:test"
import { Mcp } from "@opencode/core/mcp/index"
import type { McpClient } from "@opencode/core/mcp/client"
import { PermissionPolicy } from "@opencode/core/permission/policy"
import { McpSkillPlugin } from "@opencode/core/plugin/mcp-skill"
import { Session } from "@opencode/core/session"
import { Skill } from "@opencode/core/skill"
import { Tool } from "@opencode/core/tool"
import { McpResourceTools } from "@opencode/core/tool/plugin/mcp-resource"
import { Agent } from "@opencode/schema/agent"
import { Effect, Layer } from "effect"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { permissionLayer } from "../lib/permission"
import { executeTool, registerToolPlugin, toolIdentity } from "../lib/tool"
import { serve } from "./fixture/http"
import { remote, until, world, worldWith, type Place } from "./harness"

const it = testEffect(Layer.empty)
const deploy = Skill.ID.make("team:deploy")
const listed = (place: Place) => place.skills.list().pipe(Effect.map((list) => list.map((skill) => skill.id)))

describe("McpSkillPlugin.parseEntry", () => {
  const server = Mcp.ServerName.make("team")
  const entry = (resources: McpClient.Skill["resources"]): Mcp.Skill => ({
    server,
    entry: { uri: "skill://acme/pdf/SKILL.md", frontmatter: { name: "pdf", description: "PDFs" }, resources },
  })
  const file = (path: string) => ({ uri: `skill://acme/pdf/${path}`, digest: `sha256:${path}`, size: 1 })

  test("keeps SKILL.md's digest and the skill's other files by path", () => {
    const parsed = McpSkillPlugin.parseEntry(entry([file("SKILL.md"), file("references/FORMS.md")]))
    if (parsed._tag !== "Served") throw new Error("expected a served skill")
    expect(parsed.skill.manifest).toBe("sha256:SKILL.md")
    expect(Array.from(parsed.skill.files, ([path, digest]) => [String(path), digest])).toEqual([
      ["references/FORMS.md", "sha256:references/FORMS.md"],
    ])
  })

  test("leaves out files outside the skill's folder or with unsafe paths", () => {
    const parsed = McpSkillPlugin.parseEntry(
      entry([file("SKILL.md"), { uri: "skill://acme/other/x.md", digest: "sha256:x", size: 1 }, file("%2e%2e/secret")]),
    )
    expect(parsed._tag === "Served" && parsed.skill.files.size).toBe(0)
  })

  test("versions a skill by its server and every listed file", () => {
    const version = (skill: Mcp.Skill) => {
      const parsed = McpSkillPlugin.parseEntry(skill)
      if (parsed._tag !== "Served") throw new Error("expected a served skill")
      return parsed.skill.version
    }
    const listed = entry([file("SKILL.md"), file("references/FORMS.md")])
    expect(version(listed)).toMatch(/^sha256:[0-9a-f]{64}$/)
    expect(version(entry([file("references/FORMS.md"), file("SKILL.md")]))).toBe(version(listed))
    expect(version(entry([file("SKILL.md"), { ...file("references/FORMS.md"), digest: "sha256:changed" }]))).not.toBe(
      version(listed),
    )
    expect(version({ ...listed, server: Mcp.ServerName.make("other") })).not.toBe(version(listed))
  })

  test("rejects dynamic skills and skills that don't list SKILL.md", () => {
    expect(McpSkillPlugin.parseEntry(entry("dynamic"))).toMatchObject({ _tag: "Rejected", reason: "dynamic" })
    expect(McpSkillPlugin.parseEntry(entry([file("references/FORMS.md")]))).toMatchObject({
      _tag: "Rejected",
      reason: "no_manifest",
    })
  })
})

describe("MCP skills", () => {
  // A skill is `<server>:<name>`; same-named skills of one server get the trailing path segments that tell them apart,
  // and paths that never differ get a hash of their URI.
  for (const [name, folders, expected] of [
    ["keeps unique names", [{ path: "deploy" }, { path: "acme/billing/refunds" }], ["team:deploy", "team:refunds"]],
    [
      "tells same names apart by their parent folders",
      [{ path: "acme/billing/refunds" }, { path: "acme/support/refunds" }],
      ["team:billing.refunds", "team:support.refunds"],
    ],
    [
      "goes up as many folders as it takes",
      [{ path: "x/billing/eu/refunds" }, { path: "x/support/eu/refunds" }],
      ["team:billing.eu.refunds", "team:support.eu.refunds"],
    ],
    [
      "hashes paths that never differ",
      [{ path: "acme/refunds" }, { path: "acme/refunds", base: "other://" }],
      [/^team:acme\.refunds\.[0-9a-f]{8}$/, /^team:acme\.refunds\.[0-9a-f]{8}$/],
    ],
  ] as const)
    it.live(`names skills: ${name}`, () =>
      Effect.gen(function* () {
        const server = yield* serve({ era: "modern", skills: folders })
        const place = yield* (yield* world).open({ servers: { team: remote(server.url) } })
        const ids = yield* until("the skills", place.skills.list(), (list) => list.length === 2).pipe(
          Effect.map((list) => list.map((skill) => String(skill.id)).toSorted()),
        )
        expect(ids).toEqual(expected.map((id) => (typeof id === "string" ? id : expect.stringMatching(id))))
        expect(new Set(ids).size).toBe(2)
      }),
    )

  it.live("resolve a skill the server confirms by URI, allow it by default, and refuse files that changed", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern", skills: true })
      const place = yield* (yield* world).open({ servers: { team: remote(server.url) } })
      const deploy = Skill.ID.make("team:deploy")
      yield* until("the skill", place.skills.list(), (list) => list.some((skill) => skill.id === deploy))

      expect(yield* place.skills.resolve("team:skill://billing/disputes/SKILL.md")).toMatchObject({
        id: Skill.ID.make("team:billing.disputes"),
      })
      expect(yield* place.skills.content(Skill.ID.make("team:billing.disputes"))).toBe("# Disputes\n")
      expect((yield* place.skills.resolve("team:skill://billing/missing/SKILL.md").pipe(Effect.flip))._tag).toBe(
        "Skill.LoadError",
      )

      const approval = yield* place.skills.approval(deploy)
      expect(approval.resources).toEqual([deploy, expect.stringMatching(/^team:deploy@sha256:[0-9a-f]{64}$/)])
      const defaults = Agent.Info.default(Agent.ID.make("build")).permissions
      expect(PermissionPolicy.evaluateAll(PermissionPolicy.fromRules(defaults), "skill", approval.resources)).toBe(
        "allow",
      )
      const askVersioned = PermissionPolicy.fromRules(defaults, [
        { action: "skill", resource: "*@sha256:*", effect: "ask" },
      ])
      expect(PermissionPolicy.evaluateAll(askVersioned, "skill", approval.resources)).toBe("ask")
      const saved = PermissionPolicy.fromRules(
        approval.save.map((resource) => ({ action: "skill", resource, effect: "allow" as const })),
      )
      expect(
        PermissionPolicy.evaluateAll(PermissionPolicy.fallback(askVersioned, saved), "skill", approval.resources),
      ).toBe("allow")

      // Verified files are kept by digest, so loading again reads nothing.
      const reads = () => server.seen.methods.filter((method) => method === "resources/read").length
      expect(yield* place.skills.content(deploy)).toBe("# Deploy\n\nRun scripts/run.sh.\n")
      const before = reads()
      expect(yield* place.skills.content(deploy)).toBe("# Deploy\n\nRun scripts/run.sh.\n")
      expect(reads()).toBe(before)

      server.state.tampered = true
      const script = Skill.parseFilePath("scripts/run.sh")
      if (!script) return yield* Effect.die(new Error("scripts/run.sh is a safe skill file path"))
      const error = yield* place.skills.read(deploy, script).pipe(Effect.flip)
      expect(error._tag === "Skill.LoadError" && error.reason).toMatchObject({
        _tag: "Mismatch",
        file: "scripts/run.sh",
        check: "digest",
      })
    }),
  )

  it.live("stay listed while their server is down, and across a restart", () =>
    Effect.gen(function* () {
      const database = path.join((yield* tmpdirScoped()).path, "opencode.db")
      const down = { value: false }
      const server = yield* serve({ era: "legacy", skills: true })
      server.intercept((request) =>
        down.value && request.headers.get("mcp-session-id") === null ? new Response(null, { status: 501 }) : undefined,
      )
      const servers = { team: remote(server.url) }
      const first = yield* (yield* worldWith({ database })).open({ servers })
      yield* until("the skill", listed(first), (ids) => ids.includes(deploy))
      const skills = yield* first.mcp.skills()

      down.value = true
      yield* server.restart()
      yield* first.mcp.callTool({ server: "team", name: "echo" }).pipe(Effect.flip)
      expect((yield* first.status("team"))?.status).toBe("failed")
      expect(yield* first.mcp.skills()).toEqual(skills)
      expect(yield* listed(first)).toContain(deploy)
      yield* first.close

      const second = yield* (yield* worldWith({ database })).open({ servers })
      expect((yield* second.settled("team")).status).toBe("failed")
      expect(yield* second.mcp.skills()).toEqual(skills)
      yield* until("the saved skill", listed(second), (ids) => ids.includes(deploy))
    }),
  )

  it.live("are replaced by a changed list on reconnect", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "legacy", skills: true })
      const place = yield* (yield* world).open({ servers: { team: remote(server.url) } })
      yield* until("the skill", listed(place), (ids) => ids.includes(deploy))

      yield* place.mcp.connect("team")
      server.state.skills = [{ path: "release" }]
      yield* place.mcp.connect("team")
      const release = Skill.ID.make("team:release")
      yield* until("the new skill", listed(place), (ids) => ids.includes(release) && !ids.includes(deploy))
      expect((yield* place.mcp.skills()).map((skill) => skill.entry.frontmatter.name)).toEqual(["release"])
    }),
  )

  it.live("point read_mcp_resource at read for a skill's files", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern", skills: true })
      const permission = permissionLayer({ assert: () => Effect.void })
      const place = yield* (yield* world).open({ servers: { team: remote(server.url) }, permission })
      yield* until("the skill", listed(place), (ids) => ids.includes(deploy))
      yield* registerToolPlugin(McpResourceTools.Plugin).pipe(
        Effect.provideService(Tool.Service, place.tools),
        Effect.provideService(Mcp.Service, place.mcp),
        Effect.provideService(Skill.Service, place.skills),
        Effect.provide(permission),
      )
      const result = yield* executeTool(place.tools, {
        sessionID: Session.ID.make("ses_mcp_skill"),
        ...toolIdentity,
        call: {
          type: "tool-call",
          id: "call_read_mcp_resource",
          name: "execute",
          input: {
            code: 'return await tools.opencode.read_mcp_resource({ server: "team", uri: "skill://team:deploy/scripts/run.sh" })',
          },
        },
      })
      expect(result.output?.output).toContain(
        "skill://team:deploy/scripts/run.sh is a file of skill team:deploy, not an MCP resource. Read it with the read tool at that exact path.",
      )
    }),
  )
})
