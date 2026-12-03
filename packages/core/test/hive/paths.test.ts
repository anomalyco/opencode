import { describe, expect, test } from "bun:test"
import path from "path"
import { HivePaths } from "@opencode/core/hive/paths"

describe("HivePaths", () => {
  test("dirs lay out hive state under the config root and compiled agents under agent/hive", () => {
    const config = path.join("/cfg", "opencode")
    const dirs = HivePaths.dirs(config)
    expect(dirs.root).toBe(path.join(config, "hive"))
    expect(dirs.swarms).toBe(path.join(config, "hive", "swarms"))
    expect(dirs.stacks).toBe(path.join(config, "hive", "stacks"))
    expect(dirs.state).toBe(path.join(config, "hive", "state.json"))
    expect(dirs.settings).toBe(path.join(config, "hive", "settings.json"))
    expect(dirs.agents).toBe(path.join(config, "agent", "hive"))
  })

  test("agentID and parseAgentID round-trip", () => {
    const id = HivePaths.agentID("hivemind", "scout")
    expect(id).toBe("hive/hivemind/scout")
    expect(HivePaths.parseAgentID(id)).toEqual({ swarm: "hivemind", agent: "scout" })
  })

  test("parseAgentID rejects ids that are not hive agents", () => {
    expect(HivePaths.parseAgentID("hive/hivemind")).toBeUndefined()
    expect(HivePaths.parseAgentID("hive/a/b/c")).toBeUndefined()
    expect(HivePaths.parseAgentID("other/hivemind/scout")).toBeUndefined()
  })

  test("isAcp reads the provider prefix of a route", () => {
    expect(HivePaths.acpPrefix).toBe("acp-")
    expect(HivePaths.isAcp("acp-claude/claude-opus#max")).toBe(true)
    expect(HivePaths.isAcp("anthropic/claude-opus")).toBe(false)
  })

  test("emptyState has no swarm, stack or pins", () => {
    expect(HivePaths.emptyState).toEqual({ routeKind: {}, pins: {} })
  })
})
