import { describe, expect, test } from "bun:test"
import { HiveBuiltin } from "@opencode/core/hive/builtin"
import { HiveCompile } from "@opencode/core/hive/compile"
import { ConfigAgent } from "@opencode/schema/config/agent"
import { ConfigMarkdown } from "@opencode/core/config/markdown"
import { Result, SchemaParser } from "effect"

describe("HiveBuiltin", () => {
  test("hivemind validates as a builtin swarm", async () => {
    const swarms = HiveBuiltin.swarms
    const hivemind = swarms.find((swarm) => swarm.name === "hivemind")
    expect(hivemind).toBeDefined()
    expect(hivemind?.builtin).toBe(true)
    expect(hivemind?.maxParallel).toBe(6)
    expect(hivemind?.orchestrators.map((orchestrator) => orchestrator.name)).toEqual(["brainstorm", "main"])
    expect(
      hivemind?.orchestrators.filter((orchestrator) => orchestrator.default).map((orchestrator) => orchestrator.name),
    ).toEqual(["brainstorm"])
    expect(hivemind?.agents.map((agent) => agent.name)).toEqual([
      "scout",
      "researcher",
      "builder",
      "verifier",
      "auditor",
      "surgeon",
      "oracle",
    ])
  })

  test("every hivemind agent compiles to frontmatter that decodes as an agent", async () => {
    const swarms = HiveBuiltin.swarms
    const files = HiveCompile.compile(swarms[0])
    const decode = SchemaParser.decodeUnknownResult(ConfigAgent.Info)
    const agentFiles = files.filter((file) => file.path.endsWith(".md") && !file.path.endsWith("AGENTS.md"))
    expect(agentFiles).toHaveLength(9)
    for (const file of agentFiles) {
      const markdown = ConfigMarkdown.parse(file.content)
      expect(Result.isSuccess(decode({ ...markdown.data, system: markdown.content.trim() }))).toBe(true)
    }
  })
})
