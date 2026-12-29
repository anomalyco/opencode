// Permission policy evaluation with many configured rules and MCP-sized tool catalogs.
// The first two cases mirror what Tool.snapshot does for every model request: one whole-action
// reachability check per advertised tool, then resource evaluation during tool execution.
// strobe's script host loads this module once per block and calls its exports (perf/permission.bench.ts).
// Run directly to print the same measurements: `bun packages/core/perf/permission.ts`.
import type { Permission } from "@opencode/schema/permission"
import { PermissionPolicy } from "../src/permission/policy"

const rules: Permission.Rule[] = []
const resourceRules = [
  "src/**",
  "test/**",
  "*.md",
  ".env*",
  "docs/*.md",
  "packages/*/src/**",
  "*",
  "src/*",
  "scripts/*.ts",
  "!secret",
]
for (let i = 0; i < 600; i++) {
  const actions = [
    "read",
    "edit",
    "shell",
    "webfetch",
    "external_directory",
    "grep",
    "glob",
    "skill",
    "subagent",
    "task",
  ]
  rules.push({
    action: actions[i % actions.length] + (i % 7 === 0 ? "*" : ""),
    resource: resourceRules[i % resourceRules.length] + (i % 5 === 0 ? String(i) : ""),
    effect: (["allow", "ask", "deny"] as const)[i % 3],
  })
}
for (let i = 0; i < 300; i++) {
  rules.push({
    action: i % 4 === 0 ? "mcp_*" : `mcp_server_${i % 25}_tool_${i}`,
    resource: i % 3 === 0 ? "*" : `/project/mcp/${i}/*`,
    effect: i % 5 === 0 ? "deny" : "allow",
  })
}
for (let i = 0; i < 100; i++) {
  rules.push({
    action: ["read", "edit", "shell"][i % 3]!,
    resource: `packages/module_${i}/**`,
    effect: i % 2 === 0 ? "allow" : "deny",
  })
}

const policy = PermissionPolicy.fromRules(rules)
const actions = Array.from({ length: 3000 }, (_, i) => `mcp_server_${i % 25}_tool_${i}`)
const resources = Array.from({ length: 100 }, (_, i) => `packages/module_${i % 10}/src/file_${i}.ts`)

/** Whole-action reachability checks for 3,000 tools against 1,000 rules, as Tool.snapshot filters them. */
export function snapshotPolicy() {
  let denied = 0
  for (const action of actions) if (PermissionPolicy.isActionDenied(policy, action)) denied++
  return denied
}

/** Resource evaluation for 100 paths against 1,000 rules. */
export function evaluatePolicy() {
  let failed = 0
  for (let i = 0; i < 10; i++) if (PermissionPolicy.evaluateAll(policy, "edit", resources) === "deny") failed++
  return failed
}

/** Single-resource last-match-wins evaluation for 100 paths against 1,000 rules. */
export function evaluateRules() {
  let total = 0
  for (const resource of resources) total += PermissionPolicy.evaluate(policy, "edit", resource).effect.length
  return total
}

if (import.meta.main) {
  const time = (name: string, fn: () => unknown) => {
    fn()
    const runs = 3
    const start = performance.now()
    let result: unknown
    for (let i = 0; i < runs; i++) result = fn()
    console.log(`${name}: ${((performance.now() - start) / runs).toFixed(2)} ms`, result)
  }
  time("snapshot policy (3,000 tools x 1,000 rules)", snapshotPolicy)
  time("evaluateAll (100 paths x 1,000 rules)", evaluatePolicy)
  time("evaluate (100 paths x 1,000 rules)", evaluateRules)
}
