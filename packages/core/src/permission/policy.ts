export * as PermissionPolicy from "./policy.js"

import { Machine } from "@opencode/schema/machine"
import type { Permission } from "@opencode/schema/permission"
import type { Session } from "@opencode/schema/session"
import { Workspace } from "@opencode/schema/workspace"
import { Schema } from "effect"
import { CrossSession } from "../session/cross-session.js"
import { Wildcard } from "../util/wildcard.js"

/** Actions whose resources are file paths. */
export const pathActions = ["external_directory", "read", "edit"] as const

export interface EvaluateOptions {
  /** Whether unprefixed and `local:` file paths in the current Location ignore case by default. */
  readonly caseInsensitive?: boolean
  /** Whether file paths on a paired machine ignore case by default, when known from its worker's hello. */
  readonly machineCaseInsensitive?: (machine: string) => boolean | undefined
}

/** macOS and Windows volumes ignore case by default, so `.OPENCODE/x` opens `.opencode/x`; rules for file paths must match it too. */
export function ignoresCase(action: string, resource?: string, options?: EvaluateOptions) {
  if (!pathActions.some((item) => item === action)) return process.platform === "win32"
  if (resource !== undefined) {
    // Windows paths ignore case on any host: local server paths (`C:/…`, `//server/…`, `\\server\…`),
    // machine/local-prefixed paths (`win:C:/…`, `win:\\server\…`, `win://server/…`, `local:C:/…`), and `wrk_…:C:/…`.
    if (WINDOWS_REST.test(resource)) return true
    const colon = resource.indexOf(":")
    if (colon > 1) {
      const prefix = resource.slice(0, colon)
      const rest = resource.slice(colon + 1)
      if ((prefix === "local" || isMachineName(prefix) || isWorkspaceID(prefix)) && WINDOWS_REST.test(rest)) return true
      // POSIX workspace sandboxes (`wrk_…:/…`, after `WINDOWS_REST` handled `wrk_…:C:/…`) are case-sensitive on every host.
      if (isWorkspaceID(prefix)) return false
      if (isMachineName(prefix) && MACHINE_REST.test(rest))
        return (
          options?.machineCaseInsensitive?.(prefix) ??
          options?.caseInsensitive ??
          (process.platform === "darwin" || process.platform === "win32")
        )
    }
  }
  if (options?.caseInsensitive !== undefined) return options.caseInsensitive
  return process.platform === "darwin" || process.platform === "win32"
}

const isMachineName = Schema.is(Machine.Name)
const isWorkspaceID = Schema.is(Workspace.ID)
const WINDOWS_REST = /^(?:[A-Za-z]:[\\/]|\/\/|\\\\)/
const MACHINE_REST = /^(?:\/(?!\/)|~|[A-Za-z]:[\\/]|\\|\*$)/

/**
 * True when `pattern` matches every possible string under `Wildcard.match`:
 * one or more `*`, optionally followed by trailing ` *` (which compiles to `( .*)?`).
 */
export function isUniversalPattern(pattern: string): boolean {
  return /^\*+(?: \*)?$/.test(pattern)
}

/**
 * Actions only an allow rule naming them grants, such as one saved by "Allow always". A blanket allow, like
 * `"permission": "allow"`, asks for them instead; a deny or ask by any pattern still applies.
 */
export const explicitActions = ["artifact_publish"]

function matchesAction(rule: Permission.Rule, action: string) {
  if (rule.effect === "allow" && rule.action !== action && explicitActions.includes(action)) return false
  return Wildcard.match(action, rule.action)
}

/**
 * Composable permission policy with distinct composition semantics:
 * - `override`: ordered last-match-wins layers (defaults -> agent -> session)
 * - `intersection`: the stricter decision from the destination and its caller
 * - `fallback`: ask-settling layers (e.g. saved approvals), never overrides `deny` or `allow`
 */
export type Policy =
  | { readonly _tag: "rules"; readonly rules: Permission.Ruleset }
  | { readonly _tag: "override"; readonly base: Policy; readonly next: Permission.Ruleset }
  | { readonly _tag: "intersection"; readonly base: Policy; readonly ceiling: Policy }
  | { readonly _tag: "fallback"; readonly base: Policy; readonly secondary: Policy }

export const empty: Policy = { _tag: "rules", rules: [] }

function isEmpty(policy: Policy): boolean {
  return policy._tag === "rules" && policy.rules.length === 0
}

export function fromRules(...rulesets: Permission.Ruleset[]): Policy {
  return { _tag: "rules", rules: rulesets.flat() }
}

export function forSession(session: Pick<Session.Info, "metadata" | "permissions">, agent: Permission.Ruleset): Policy {
  return (CrossSession.read(session.metadata)?.permissions ?? []).reduce<Policy>(
    (base, rules) => ({ _tag: "intersection", base, ceiling: fromRules(rules) }),
    fromRules(agent, session.permissions ?? []),
  )
}

function stricter(a: Permission.Effect, b: Permission.Effect) {
  if (a === "deny" || b === "deny") return "deny"
  if (a === "ask" || b === "ask") return "ask"
  return "allow"
}

/** Last-match-wins layer on top of `base`. */
export function override(base: Policy, ...rulesets: Permission.Ruleset[]): Policy {
  const next = rulesets.flat()
  if (next.length === 0) return base
  if (base._tag === "rules") return { _tag: "rules", rules: [...base.rules, ...next] }
  return { _tag: "override", base, next }
}

/** Settles `ask` results using `secondary`; `deny` and `allow` from `base` are preserved unchanged. */
export function fallback(base: Policy, secondary: Policy): Policy {
  if (isEmpty(base)) return secondary
  if (isEmpty(secondary)) return base
  return { _tag: "fallback", base, secondary }
}

function matchLast(
  rules: Permission.Ruleset,
  action: string,
  resource: string,
  options?: EvaluateOptions,
): Permission.Rule | undefined {
  const ignoreCase = ignoresCase(action, resource, options)
  return rules.findLast((rule) => matchesAction(rule, action) && Wildcard.match(resource, rule.resource, ignoreCase))
}

function evaluateRule(
  policy: Policy,
  action: string,
  resource: string,
  options?: EvaluateOptions,
): Permission.Rule | undefined {
  switch (policy._tag) {
    case "rules":
      return matchLast(policy.rules, action, resource, options)
    case "override":
      return matchLast(policy.next, action, resource, options) ?? evaluateRule(policy.base, action, resource, options)
    case "intersection": {
      const base = evaluate(policy.base, action, resource, options)
      const ceiling = evaluate(policy.ceiling, action, resource, options)
      return stricter(base.effect, ceiling.effect) === base.effect ? base : ceiling
    }
    case "fallback": {
      const primary = evaluateRule(policy.base, action, resource, options)
      if (primary !== undefined && primary.effect !== "ask") return primary
      return evaluateRule(policy.secondary, action, resource, options) ?? primary
    }
  }
}

export function evaluate(policy: Policy, action: string, resource: string, options?: EvaluateOptions): Permission.Rule {
  return evaluateRule(policy, action, resource, options) ?? { action, resource: "*", effect: "ask" }
}

/** Combines resource evaluations under the effect lattice (`deny > ask > allow`). */
export function evaluateAll(
  policy: Policy,
  action: string,
  resources: ReadonlyArray<string>,
  options?: EvaluateOptions,
): Permission.Effect {
  const effects = resources.map((resource) => evaluate(policy, action, resource, options).effect)
  if (effects.includes("deny")) return "deny"
  if (effects.includes("ask")) return "ask"
  return "allow"
}

function foldReachable(
  initial: ReadonlySet<Permission.Effect>,
  rules: Permission.Ruleset,
  action: string,
): Set<Permission.Effect> {
  const reachable = new Set<Permission.Effect>(initial)
  for (const rule of rules) {
    if (!matchesAction(rule, action)) continue
    if (isUniversalPattern(rule.resource)) {
      reachable.clear()
      reachable.add(rule.effect)
      continue
    }
    reachable.add(rule.effect)
  }
  return reachable
}

/**
 * Sound over-approximation of effects `evaluate(policy, action, r)` can return for any resource `r`.
 * Every concrete `evaluate` outcome is guaranteed to be a member of the returned set.
 */
export function reachableEffects(policy: Policy, action: string): ReadonlySet<Permission.Effect> {
  switch (policy._tag) {
    case "rules":
      return foldReachable(new Set<Permission.Effect>(["ask"]), policy.rules, action)
    case "override":
      return foldReachable(reachableEffects(policy.base, action), policy.next, action)
    case "intersection": {
      const ceiling = [...reachableEffects(policy.ceiling, action)]
      return new Set([...reachableEffects(policy.base, action)].flatMap((a) => ceiling.map((b) => stricter(a, b))))
    }
    case "fallback": {
      const base = reachableEffects(policy.base, action)
      if (!base.has("ask")) return base
      const result = new Set<Permission.Effect>(base)
      result.delete("ask")
      for (const effect of reachableEffects(policy.secondary, action)) result.add(effect)
      return result
    }
  }
}

/**
 * Sound whole-action denial check: true only when every resource for `action` is guaranteed `deny`.
 * Narrow denies never undo a blanket deny and never wholly deny an otherwise reachable action.
 */
export function isActionDenied(policy: Policy, action: string): boolean {
  const effects = reachableEffects(policy, action)
  return effects.size === 1 && effects.has("deny")
}

/** Sound check for whether any resource of `action` can evaluate to `deny`. */
export function hasDeny(policy: Policy, action: string): boolean {
  return reachableEffects(policy, action).has("deny")
}

/**
 * Diagnostic list of rules matching `action` for error reporting (`BlockedError.rules`).
 * For `fallback`, lower-precedence `secondary` rules appear before `base` (and are omitted when `base` cannot ask);
 * note that a general `fallback` cannot be losslessly flattened into a last-match-wins ruleset.
 */
export function relevant(policy: Policy, action: string): Permission.Ruleset {
  switch (policy._tag) {
    case "rules":
      return policy.rules.filter((rule) => matchesAction(rule, action))
    case "override":
      return [...relevant(policy.base, action), ...policy.next.filter((rule) => matchesAction(rule, action))]
    case "intersection":
      return [...relevant(policy.base, action), ...relevant(policy.ceiling, action)]
    case "fallback": {
      const base = relevant(policy.base, action)
      if (!reachableEffects(policy.base, action).has("ask")) return base
      return [...relevant(policy.secondary, action), ...base]
    }
  }
}

function liveScoped(initial: Permission.Ruleset, rules: Permission.Ruleset, action: string): Permission.Ruleset {
  return rules.reduce<Permission.Rule[]>(
    (acc, rule) => {
      if (!matchesAction(rule, action)) return acc
      if (isUniversalPattern(rule.resource)) return []
      acc.push(rule)
      return acc
    },
    [...initial],
  )
}

/**
 * Live non-universal rules matching `action` that have not been superseded by a later universal rule.
 * Used to preserve scoped `ask`/`deny` constraints without resurrecting overridden rules.
 */
export function scopedRules(policy: Policy, action: string): Permission.Ruleset {
  switch (policy._tag) {
    case "rules":
      return liveScoped([], policy.rules, action)
    case "override":
      return liveScoped(scopedRules(policy.base, action), policy.next, action)
    case "intersection":
      // A flat unattended ruleset cannot represent intersecting exceptions. Carry only the restrictions.
      return [...scopedRules(policy.base, action), ...scopedRules(policy.ceiling, action)].filter(
        (rule) => rule.effect !== "allow",
      )
    case "fallback": {
      const base = scopedRules(policy.base, action)
      if (!reachableEffects(policy.base, action).has("ask")) return base
      return [...scopedRules(policy.secondary, action), ...base]
    }
  }
}
