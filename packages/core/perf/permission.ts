// Permission policy evaluation with many configured rules and MCP-sized tool catalogs.
// The snapshot cases mirror what Tool.snapshot does for every model request: one whole-action
// reachability check per advertised tool, then resource evaluation during tool execution.
// The policies vary the share of exact-action and wildcard-action rules so the index gain is visible at each mix.
// strobe's script host loads this module once per block and calls its exports (perf/permission.bench.ts).
// Run directly to print the same measurements: `bun packages/core/perf/permission.ts`.
import type { Permission } from "@opencode/schema/permission"
import { PermissionPolicy } from "../src/permission/policy"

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
const effects = ["allow", "ask", "deny"] as const

function generalRules(actionFor: (index: number) => string): Permission.Rule[] {
  return Array.from({ length: 600 }, (_, i) => ({
    action: actionFor(i),
    resource: resourceRules[i % resourceRules.length]! + (i % 5 === 0 ? String(i) : ""),
    effect: effects[i % 3]!,
  }))
}

function mcpRules(actionFor: (index: number) => string): Permission.Rule[] {
  return Array.from({ length: 300 }, (_, i) => ({
    action: actionFor(i),
    resource: i % 3 === 0 ? "*" : `/project/mcp/${i}/*`,
    effect: i % 5 === 0 ? "deny" : "allow",
  }))
}

function pathRules(actionFor: (index: number) => string): Permission.Rule[] {
  return Array.from({ length: 100 }, (_, i) => ({
    action: actionFor(i),
    resource: `packages/module_${i}/**`,
    effect: i % 2 === 0 ? "allow" : "deny",
  }))
}

const mixedPolicy = PermissionPolicy.fromRules([
  ...generalRules((i) => actions[i % actions.length]! + (i % 7 === 0 ? "*" : "")),
  ...mcpRules((i) => (i % 4 === 0 ? "mcp_*" : `mcp_server_${i % 25}_tool_${i}`)),
  ...pathRules((i) => actions[i % 3]!),
])

const exactPolicy = PermissionPolicy.fromRules([
  ...generalRules((i) => actions[i % actions.length]! + (i % 12 === 0 ? "*" : "")),
  ...mcpRules((i) => `mcp_server_${i % 25}_tool_${i}`),
  ...pathRules((i) => actions[i % 3]!),
])

const wildcardPolicy = PermissionPolicy.fromRules([
  ...generalRules((i) => {
    const action = actions[i % actions.length]!
    if (i % 6 === 0) return action
    return action + (i % 2 === 0 ? "*" : "?")
  }),
  ...mcpRules((i) => (i % 2 === 0 ? "mcp_*" : `mcp_server_${i % 25}_*`)),
  ...pathRules((i) => actions[i % 3]! + (i % 2 === 0 ? "*" : "?")),
])

const tools = Array.from({ length: 3000 }, (_, i) => `mcp_server_${i % 25}_tool_${i}`)
const resources = Array.from({ length: 100 }, (_, i) => `packages/module_${i % 10}/src/file_${i}.ts`)

function snapshot(policy: PermissionPolicy.Policy) {
  let denied = 0
  for (const action of tools) if (PermissionPolicy.isActionDenied(policy, action)) denied++
  return denied
}

/** Whole-action reachability checks for 3,000 tools against 1,000 mixed rules, as Tool.snapshot filters them. */
export function snapshotPolicy() {
  return snapshot(mixedPolicy)
}

/** Same snapshot check when about 5% of the 1,000 rules use wildcard actions. */
export function snapshotPolicyExact() {
  return snapshot(exactPolicy)
}

/** Same snapshot check when about 85% of the 1,000 rules use wildcard actions. */
export function snapshotPolicyWildcard() {
  return snapshot(wildcardPolicy)
}

/** Resource evaluation for 100 paths against 1,000 mixed rules. */
export function evaluatePolicy() {
  let failed = 0
  for (let i = 0; i < 10; i++) if (PermissionPolicy.evaluateAll(mixedPolicy, "edit", resources) === "deny") failed++
  return failed
}

/** Single-resource last-match-wins evaluation for 100 paths against 1,000 mixed rules. */
export function evaluateRules() {
  let total = 0
  for (const resource of resources) total += PermissionPolicy.evaluate(mixedPolicy, "edit", resource).effect.length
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
  time("snapshot policy - exact-heavy (3,000 tools x 1,000 rules, 5% wildcard)", snapshotPolicyExact)
  time("snapshot policy - mixed (3,000 tools x 1,000 rules, 16% wildcard)", snapshotPolicy)
  time("snapshot policy - wildcard-heavy (3,000 tools x 1,000 rules, 85% wildcard)", snapshotPolicyWildcard)
  time("evaluateAll - mixed (100 paths x 1,000 rules)", evaluatePolicy)
  time("evaluate - mixed (100 paths x 1,000 rules)", evaluateRules)
}
