import { PermissionPolicy } from "@opencode/core/permission/policy"
import type { Permission } from "@opencode/schema/permission"

function ruleset(count: number): Permission.Ruleset {
  return Array.from({ length: count }, (_, i) => ({
    action: `tool-${i}`,
    resource: "*",
    effect: "allow" as const,
  }))
}

function median(values: number[]) {
  const sorted = [...values].sort((a, b) => a - b)
  const mid = Math.floor(sorted.length / 2)
  return sorted.length % 2 === 0 ? (sorted[mid - 1]! + sorted[mid]!) / 2 : sorted[mid]!
}

// Models the permission policy's ordered isActionDenied / reachableEffects scan:
// each action tests every rule.action pattern in order, so a pattern is reused
// only after the rest of the ruleset. The 1000-pattern case is above the old
// 512-entry cap.
function sweep(policy: PermissionPolicy.Policy, actions: string[]) {
  let denied = 0
  for (const action of actions) {
    if (PermissionPolicy.isActionDenied(policy, action)) denied++
  }
  const first = actions[0]!
  PermissionPolicy.evaluate(policy, first, "/tmp/a")
  PermissionPolicy.evaluate(policy, first, "/tmp/b")
  PermissionPolicy.evaluate(policy, first, "/tmp/c")
  PermissionPolicy.evaluate(policy, first, "/tmp/d")
  return denied
}

function benchCase(label: string, patternCount: number, actionCount: number, iterations: number) {
  const policy = PermissionPolicy.fromRules(ruleset(patternCount))
  const actions = Array.from({ length: actionCount }, (_, i) => `tool-${i % patternCount}`)
  sweep(policy, actions)
  const times: number[] = []
  for (let i = 0; i < iterations; i++) {
    const start = performance.now()
    sweep(policy, actions)
    times.push(performance.now() - start)
  }
  const med = median(times)
  const list = times.map((value) => value.toFixed(2)).join(", ")
  console.log(`${label}: median ${med.toFixed(2)} ms over ${iterations} warmed sweeps (${patternCount} distinct patterns, ${actionCount} actions); times: ${list}`)
}

const iterations = 7
const actionCount = 1100
benchCase("250 distinct patterns", 250, actionCount, iterations)
benchCase("1000 distinct patterns", 1000, actionCount, iterations)
