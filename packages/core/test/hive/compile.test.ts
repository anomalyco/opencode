import { describe, expect, test } from "bun:test"
import { Result, SchemaParser } from "effect"
import { Hive } from "@opencode/schema/hive"
import { ConfigAgent } from "@opencode/schema/config/agent"
import { ConfigMarkdown } from "@opencode/core/config/markdown"
import { HiveCompile } from "@opencode/core/hive/compile"
import { HiveBuiltin } from "@opencode/core/hive/builtin"

const permissions: Hive.Permissions = { read: "allow", edit: "deny", bash: "deny", webfetch: "deny" }
const agent = (name: string, overrides: Record<string, unknown> = {}) => ({
  name,
  tier: "$",
  role: `${name} role`,
  permissions,
  ...overrides,
})
const swarmInput = (overrides: Record<string, unknown> = {}) => ({
  name: "demo",
  maxParallel: 3,
  orchestrators: [agent("lead", { tier: "$$$", default: true, prompt: "  Lead prompt.  \n" })],
  agents: [
    agent("scout", { prompt: "Scout prompt." }),
    agent("builder", { tier: "$$", permissions: { ...permissions, edit: "allow" } }),
  ],
  ...overrides,
})

const swarmOf = (overrides: Record<string, unknown> = {}) => {
  const result = HiveCompile.validateSwarm(swarmInput(overrides), "demo.json")
  if (Result.isFailure(result)) throw result.failure
  return result.success
}

const messageOf = (result: Result.Result<unknown, Hive.InvalidFile>) =>
  Result.isFailure(result) ? result.failure.message : ""

const decodeAgentFrontmatter = (content: string) => {
  const markdown = ConfigMarkdown.parse(content)
  return Result.isSuccess(
    SchemaParser.decodeUnknownResult(ConfigAgent.Info)({ ...markdown.data, system: markdown.content.trim() }),
  )
}

describe("HiveCompile.validateSwarm", () => {
  test("accepts a valid swarm and marks it not builtin", () => {
    const result = HiveCompile.validateSwarm(swarmInput(), "demo.json")
    expect(Result.isSuccess(result)).toBe(true)
    if (Result.isSuccess(result)) {
      expect(result.success.builtin).toBe(false)
      expect(result.success.orchestrators.map((orchestrator) => orchestrator.name)).toEqual(["lead"])
    }
  })

  test("names the field when permissions are missing", () => {
    const result = HiveCompile.validateSwarm(
      swarmInput({ agents: [{ name: "scout", tier: "$", role: "r" }] }),
      "demo.json",
    )
    expect(Result.isFailure(result)).toBe(true)
    expect(messageOf(result)).toContain("agents[0].permissions")
  })

  test("rejects two default orchestrators", () => {
    const result = HiveCompile.validateSwarm(
      swarmInput({ orchestrators: [agent("lead", { default: true }), agent("other", { default: true })] }),
      "demo.json",
    )
    expect(messageOf(result)).toContain("orchestrators[1].default")
  })

  test("defaults to the first orchestrator when none is marked", () => {
    const result = HiveCompile.validateSwarm(
      swarmInput({ orchestrators: [agent("lead"), agent("other")] }),
      "demo.json",
    )
    expect(
      Result.isSuccess(result) && result.success.orchestrators.map((orchestrator) => orchestrator.default),
    ).toEqual([true, false])
  })

  test("rejects a name used twice across orchestrators and agents", () => {
    const result = HiveCompile.validateSwarm(swarmInput({ agents: [agent("lead")] }), "demo.json")
    expect(messageOf(result)).toContain("agents[0].name")
  })

  test("rejects unknown top-level and agent keys", () => {
    expect(messageOf(HiveCompile.validateSwarm(swarmInput({ steps: 3 }), "demo.json"))).toContain("steps")
    const readonly = swarmInput({ agents: [agent("scout", { readonly: true })] })
    expect(messageOf(HiveCompile.validateSwarm(readonly, "demo.json"))).toContain("agents[0].readonly")
  })

  test("rejects an unknown tier", () => {
    const result = HiveCompile.validateSwarm(swarmInput({ agents: [agent("scout", { tier: "$$$$$" })] }), "demo.json")
    expect(messageOf(result)).toContain("agents[0].tier")
  })

  test("normalizes the singular orchestrator shorthand to a one-entry default list", () => {
    const { orchestrators: _, ...rest } = swarmInput()
    const result = HiveCompile.validateSwarm({ ...rest, orchestrator: agent("lead") }, "demo.json")
    expect(
      Result.isSuccess(result) &&
        result.success.orchestrators.map((orchestrator) => [orchestrator.name, orchestrator.default]),
    ).toEqual([["lead", true]])
  })

  test("requires exactly one of orchestrator or orchestrators", () => {
    const { orchestrators, ...rest } = swarmInput()
    expect(messageOf(HiveCompile.validateSwarm(rest, "demo.json"))).toContain("orchestrators")
    expect(
      messageOf(HiveCompile.validateSwarm({ ...rest, orchestrator: agent("lead"), orchestrators }, "demo.json")),
    ).toContain("orchestrator")
    expect(messageOf(HiveCompile.validateSwarm(swarmInput({ orchestrators: [] }), "demo.json"))).toContain(
      "orchestrators",
    )
  })
})

describe("HiveCompile reserved names", () => {
  test("rejects agent names that collide with AGENTS.md", () => {
    expect(messageOf(HiveCompile.validateSwarm(swarmInput({ agents: [agent("agents")] }), "demo.json"))).toContain("reserved")
    expect(messageOf(HiveCompile.validateSwarm(swarmInput({ orchestrators: [agent("agents")] }), "demo.json"))).toContain("reserved")
  })
})

describe("HiveCompile.validateStack", () => {
  test("requires at least one tier", () => {
    const empty = HiveCompile.validateStack({ name: "mine", tiers: {} }, "mine.json")
    expect(messageOf(empty)).toContain("tiers")
    const one = HiveCompile.validateStack({ name: "mine", tiers: { $$: "anthropic/claude-sonnet" } }, "mine.json")
    expect(Result.isSuccess(one)).toBe(true)
  })
})

describe("HiveCompile.compile", () => {
  const builtin = async () => {
    const [hivemind] = HiveBuiltin.swarms
    return hivemind
  }

  test("writes one file per agent plus AGENTS.md, in a stable order", async () => {
    const files = HiveCompile.compile(await builtin())
    expect(files.map((file) => file.path)).toEqual([
      "hivemind/brainstorm.md",
      "hivemind/main.md",
      "hivemind/scout.md",
      "hivemind/researcher.md",
      "hivemind/builder.md",
      "hivemind/verifier.md",
      "hivemind/auditor.md",
      "hivemind/surgeon.md",
      "hivemind/oracle.md",
      "hivemind/AGENTS.md",
    ])
  })

  test("is deterministic and uses LF newlines with a trailing newline", async () => {
    const first = HiveCompile.compile(await builtin())
    const second = HiveCompile.compile(structuredClone(await builtin()))
    expect(second).toEqual(first)
    for (const file of first) {
      expect(file.content).not.toContain("\r")
      expect(file.content.endsWith("\n")).toBe(true)
    }
  })

  test("orchestrator body starts with the exact header lines", () => {
    const [lead] = HiveCompile.compile(swarmOf({ description: "Demo swarm" }))
    const body = lead.content.split("\n---\n")[1]
    expect(body.split("\n").slice(0, 6)).toEqual([
      "Role: lead role",
      "Swarm: demo — Demo swarm",
      "Run at most 3 subagents at once.",
      "Subagents: scout=hive/demo/scout, builder=hive/demo/builder",
      "Project memory index: .hive/STATE.md — read before exploring.",
      "",
    ])
    expect(body.endsWith("Lead prompt.\n")).toBe(true)
  })

  test("subagent header and frontmatter", () => {
    const files = HiveCompile.compile(swarmOf())
    const scout = files.find((file) => file.path === "demo/scout.md")?.content ?? ""
    expect(scout.startsWith('---\ndescription: "scout role"\nmode: subagent\npermissions:\n')).toBe(true)
    expect(scout).not.toContain("model:")
    expect(scout.split("\n---\n")[1].split("\n").slice(0, 3)).toEqual([
      "Role: scout role",
      "Project memory index: .hive/STATE.md — read before exploring.",
      "",
    ])
    expect(scout).toContain("Scout prompt.\n")
  })

  test("every agent file decodes with ConfigAgent.Info", async () => {
    const files = HiveCompile.compile(await builtin())
    const agentFiles = files.filter((file) => !file.path.endsWith("AGENTS.md"))
    expect(agentFiles.every((file) => decodeAgentFrontmatter(file.content))).toBe(true)
  })

  test("frontmatter carries the isolation rules: orchestrators own-swarm only, subagents none", async () => {
    const files = HiveCompile.compile(await builtin())
    const lead = ConfigMarkdown.parse(files[0].content)
    const scout = ConfigMarkdown.parse(files[2].content)
    expect(lead.data.permissions).toContainEqual({ action: "subagent", resource: "hive/hivemind/*", effect: "allow" })
    expect(scout.data.permissions).toContainEqual({ action: "subagent", resource: "*", effect: "deny" })
    expect(scout.data.permissions.at(-1)).toEqual({ action: "subagent", resource: "*", effect: "deny" })
  })

  test("AGENTS.md has an orchestrators table and an agents table", async () => {
    const index = HiveCompile.compile(await builtin()).find((file) => file.path === "hivemind/AGENTS.md")?.content ?? ""
    expect(index.startsWith("---\n")).toBe(true)
    expect(index).toContain("type: swarm")
    expect(index).toContain("## Orchestrators\n")
    expect(index).toContain("| Name | Tier | Default | Role |")
    expect(index).toContain("| brainstorm | $$$ | yes |")
    expect(index).toContain("## Agents\n")
    expect(index).toContain("| auditor | $$ |")
    expect(index).toContain("`git *`: allow")
  })
})
