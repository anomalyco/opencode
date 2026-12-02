import { describe, expect, test } from "bun:test"
import { Hive } from "@opencode/schema/hive"
import { HivePermissions } from "@opencode/core/hive/permissions"
import { PermissionPolicy } from "@opencode/core/permission/policy"

const effectOf = (
  rules: ReadonlyArray<{ action: string; resource: string; effect: "allow" | "ask" | "deny" }>,
  action: string,
  resource: string,
) => PermissionPolicy.evaluate(PermissionPolicy.fromRules([...rules]), action, resource).effect

const auditor: Hive.Permissions = { read: "allow", edit: "deny", bash: { "git *": "allow" }, webfetch: "deny" }
const scout: Hive.Permissions = { read: "allow", edit: "deny", bash: "deny", webfetch: "allow" }

describe("HivePermissions.toRuleset", () => {
  test("a single bash access becomes one shell rule for every command", () => {
    const rules = HivePermissions.toRuleset(scout)
    expect(rules.filter((rule) => rule.action === "shell")).toEqual([
      { action: "shell", resource: "*", effect: "deny" },
    ])
  })

  test("a bash command map denies everything first, then allows each pattern", () => {
    const shell = HivePermissions.toRuleset(auditor).filter((rule) => rule.action === "shell")
    expect(shell).toEqual([
      { action: "shell", resource: "*", effect: "deny" },
      { action: "shell", resource: "git *", effect: "allow" },
    ])
  })

  test("edit covers edit, write and patch; webfetch covers webfetch and websearch", () => {
    const actions = HivePermissions.toRuleset(scout).map((rule) => rule.action)
    expect(actions).toEqual(
      expect.arrayContaining(["read", "edit", "write", "patch", "shell", "webfetch", "websearch"]),
    )
  })

  test("auditor may run git but not rm", () => {
    const rules = HivePermissions.toRuleset(auditor)
    expect(effectOf(rules, "shell", "git status")).toBe("allow")
    expect(effectOf(rules, "shell", "rm x")).toBe("deny")
  })

  test("scout cannot edit", () => {
    const rules = HivePermissions.toRuleset(scout)
    expect(effectOf(rules, "edit", "src/index.ts")).toBe("deny")
    expect(effectOf(rules, "write", "src/index.ts")).toBe("deny")
    expect(effectOf(rules, "read", "src/index.ts")).toBe("allow")
  })
})

describe("HivePermissions isolation", () => {
  test("an orchestrator dispatches only its own swarm's agents", () => {
    const rules = HivePermissions.orchestratorRules("hivemind")
    expect(effectOf(rules, "subagent", "hive/hivemind/scout")).toBe("allow")
    expect(effectOf(rules, "subagent", "hive/other/scout")).toBe("deny")
    expect(effectOf(rules, "subagent", "explore")).toBe("deny")
  })

  test("a subagent cannot dispatch anything", () => {
    expect(effectOf(HivePermissions.subagentRules, "subagent", "hive/hivemind/scout")).toBe("deny")
    expect(effectOf(HivePermissions.subagentRules, "subagent", "explore")).toBe("deny")
  })

  test("outsiders cannot dispatch hive agents", () => {
    expect(effectOf(HivePermissions.outsiderRules, "subagent", "hive/hivemind/scout")).toBe("deny")
  })

  test("isolation rules override generic permissions when appended after them", () => {
    const rules = [...HivePermissions.toRuleset(auditor), ...HivePermissions.subagentRules]
    expect(effectOf(rules, "subagent", "hive/hivemind/scout")).toBe("deny")
    expect(effectOf(rules, "shell", "git status")).toBe("allow")
  })
})
